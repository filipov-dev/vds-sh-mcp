//! Регистрация MCP-сервера в клиентах (Claude Code, Codex).
//!
//! В конфигурацию клиента попадает только команда запуска `vds-sh-mcp serve
//! --profile <имя>` ([`mcp_kit::registrations::serve_args`]): ни флагов доступа, ни учётных
//! данных. Права — настройка профиля, меняются только в `vds-sh-mcp ui`. Путь к бинарнику —
//! [`mcp_kit::exe::registration_path`]: он переживает обновление.

pub mod claude;
pub mod codex;

use std::path::Path;

use anyhow::{Context, bail};
use clap::ValueEnum;
use mcp_kit::registrations::{ServerIdentity, serve_args};

use crate::profiles::DEFAULT_PROFILE;

/// Переменная окружения, переопределяющая каталог конфигурации клиента для тестов:
/// у Codex это каталог `config.toml` (вместо `$CODEX_HOME` или `~/.codex`).
pub const CLIENT_CONFIG_ENV: &str = "VDS_SH_MCP_CLIENT_CONFIG_DIR";

/// Абсолютный путь к бинарнику для тестов. В Windows путь без буквы диска не абсолютный,
/// поэтому `/usr/local/bin/...` там не годится.
#[cfg(test)]
pub(crate) const TEST_EXE: &str = if cfg!(windows) {
    r"C:\tools\vds-sh-mcp.exe"
} else {
    "/usr/local/bin/vds-sh-mcp"
};

/// Имя сервера в конфигурации MCP-клиентов по умолчанию.
pub const DEFAULT_SERVER_NAME: &str = "vds-sh";

/// Имя исполняемого файла `vds-sh-mcp` без расширения: по нему узнаём свои записи в
/// конфигурации клиентов.
pub const EXE_STEM: &str = "vds-sh-mcp";

/// Как найти свои записи в конфигурации клиентов (`connect`, `ui`, `auth status`). `serve`
/// профиль из окружения не читает (только `--profile`), поэтому имя переменной пустое.
pub const IDENTITY: ServerIdentity<'static> = ServerIdentity {
    exe_stem: EXE_STEM,
    default_profile: DEFAULT_PROFILE,
    profile_env: "",
};

/// Максимальная длина имени сервера.
const MAX_SERVER_NAME_LEN: usize = 64;

/// Поддерживаемые MCP-клиенты.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClientKind {
    /// Claude Code (`claude mcp add`).
    ClaudeCode,
    /// OpenAI Codex (`$CODEX_HOME/config.toml`).
    Codex,
}

impl ClientKind {
    /// Имя клиента в профиле (`client`).
    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// Область конфигурации клиента.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum Scope {
    /// Available in all projects of the current user.
    #[default]
    User,
    /// Shared with the project (Claude Code: `.mcp.json` in the current directory).
    Project,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

/// Имя сервера в конфигурации клиента по профилю: `vds-sh` для профиля `default`,
/// `vds-sh-<профиль>` для остальных — как сервер представляется в MCP-клиентах.
pub fn default_server_name(profile: &str) -> String {
    if profile == DEFAULT_PROFILE {
        DEFAULT_SERVER_NAME.to_owned()
    } else {
        format!("{DEFAULT_SERVER_NAME}-{profile}")
    }
}

/// Проверяет имя сервера в конфигурации клиента: оно становится ключом TOML Codex и
/// аргументом `claude mcp add`, поэтому допускаются только `[A-Za-z0-9_-]`, без `-` в начале.
pub fn validate_server_name(name: &str) -> anyhow::Result<()> {
    let valid_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if name.is_empty() || name.len() > MAX_SERVER_NAME_LEN || !valid_chars || name.starts_with('-')
    {
        bail!(
            "invalid server name `{name}`: use 1-{MAX_SERVER_NAME_LEN} characters from A-Z, a-z, 0-9, `_`, `-`, not starting with `-`"
        );
    }
    Ok(())
}

/// Команда запуска сервера, которую получает MCP-клиент. Токенов и флагов доступа в ней
/// нет: `serve` берёт учётные данные из системного хранилища, а права — из профиля.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    /// Имя сервера в конфигурации клиента.
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

impl ServerSpec {
    /// Команда `serve --profile <имя>`; `exe` — абсолютный путь к бинарнику. Путь
    /// не канонизируется: при установке через Homebrew symlink в `bin/` переживает
    /// обновление версии, а путь в `Cellar` — нет.
    pub fn new(name: &str, exe: &Path, profile: &str) -> anyhow::Result<Self> {
        validate_server_name(name)?;
        if !exe.is_absolute() {
            bail!("executable path `{}` is not absolute", exe.display());
        }
        let command = exe
            .to_str()
            .with_context(|| format!("executable path `{}` is not valid UTF-8", exe.display()))?
            .to_owned();
        Ok(Self {
            name: name.to_owned(),
            command,
            args: serve_args(profile),
        })
    }

    /// Команда целиком для показа пользователю.
    pub fn display(&self) -> String {
        shell_join(
            std::iter::once(self.command.as_str()).chain(self.args.iter().map(String::as_str)),
        )
    }
}

/// Запускает ли команда `command` бинарник `vds-sh-mcp` (по имени файла, с `.exe` или без).
pub fn is_own_command(command: &str) -> bool {
    // Разделители обеих систем: конфиг мог быть записан на другой ОС.
    let file = command.rsplit(['/', '\\']).next().unwrap_or(command);
    // Имя с `.exe` — путь Windows, где регистр в именах файлов не различается
    // (`VDS-SH-MCP.EXE` — тот же файл). Без `.exe` имя сравнивается точно.
    match file.len().checked_sub(".exe".len()) {
        Some(split)
            if file.is_char_boundary(split) && file[split..].eq_ignore_ascii_case(".exe") =>
        {
            file[..split].eq_ignore_ascii_case(EXE_STEM)
        }
        _ => file == EXE_STEM,
    }
}

/// Склеивает аргументы в строку для показа, экранируя их как в POSIX shell.
pub fn shell_join<'a>(args: impl IntoIterator<Item = &'a str>) -> String {
    args.into_iter()
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | ',' | ':' | '=' | '@' | '+')
        });
    if safe {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn server_spec_args() {
        let exe = PathBuf::from(TEST_EXE);
        let spec = ServerSpec::new("vds-sh", &exe, "default").unwrap();
        assert_eq!(spec.name, "vds-sh");
        assert_eq!(spec.command, TEST_EXE);
        // В регистрации только serve --profile: никаких флагов доступа и наборов.
        assert_eq!(spec.args, ["serve", "--profile", "default"]);

        let spec = ServerSpec::new("vds-sh-ci", &exe, "ci").unwrap();
        assert_eq!(spec.args, ["serve", "--profile", "ci"]);
    }

    #[test]
    fn default_server_name_follows_profile() {
        assert_eq!(default_server_name("default"), "vds-sh");
        assert_eq!(default_server_name("ci"), "vds-sh-ci");
    }

    #[test]
    fn server_spec_requires_absolute_path_and_valid_name() {
        assert!(ServerSpec::new("vds-sh", Path::new("vds-sh-mcp"), "x").is_err());
        let exe = PathBuf::from(TEST_EXE);
        for bad in ["", "-x", "a b", "a.b", "a/b", "трекер", &"x".repeat(65)] {
            assert!(ServerSpec::new(bad, &exe, "x").is_err(), "{bad}");
        }
        for good in ["vds-sh", "vds-sh_2", "my-vds"] {
            validate_server_name(good).unwrap();
        }
    }

    #[test]
    fn recognizes_own_command() {
        assert!(is_own_command("/opt/homebrew/bin/vds-sh-mcp"));
        assert!(is_own_command(r"C:\tools\vds-sh-mcp.exe"));
        assert!(is_own_command("vds-sh-mcp"));
        // Пути Windows: регистр не важен, разделители `\` и `/`, путь из `%LOCALAPPDATA%`.
        assert!(is_own_command(r"C:\Tools\VDS-SH-MCP.EXE"));
        assert!(is_own_command("vds-sh-mcp.exe"));
        assert!(!is_own_command(r"C:\tools\vds-sh-mcp-old.exe"));
        assert!(!is_own_command(r"C:\tools\vds-sh-mcp.exe.bak"));
        // Без `.exe` имя сравнивается точно: в Unix это другой файл.
        assert!(!is_own_command("/usr/local/bin/Vds-Sh-Mcp"));
        assert!(!is_own_command(".exe"));
        assert!(!is_own_command("/usr/bin/node"));
        assert!(!is_own_command("yandex_wiki_mcp"));
    }

    #[test]
    fn shell_join_quotes_unsafe_args() {
        assert_eq!(
            shell_join(["/My Apps/bin", "it's", "plain-arg"]),
            r"'/My Apps/bin' 'it'\''s' plain-arg"
        );
    }
}
