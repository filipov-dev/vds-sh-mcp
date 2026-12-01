//! `vds-sh-mcp connect` — регистрация сервера в MCP-клиенте одной командой.
//!
//! В конфигурацию клиента записывается только команда `vds-sh-mcp serve --profile
//! <имя>`: учётные данные остаются в системном хранилище, а права — настройкой
//! профиля, поэтому флагов доступа у `connect` нет. Уровень доступа меняется
//! только в `vds-sh-mcp ui`.
//!
//! Claude Code регистрируется через его CLI (`claude mcp add`), Codex — записью
//! `[mcp_servers.<имя>]` в `config.toml`. Имя сервера: `vds-sh` для профиля
//! `default`, `vds-sh-<профиль>` для остальных.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::Args;

use crate::clients::claude::{CommandRunner, SystemRunner};
use crate::clients::{
    CLIENT_CONFIG_ENV, ClientKind, Scope, ServerSpec, claude, codex, default_server_name,
};
use crate::profiles::{self, DEFAULT_PROFILE};

#[derive(Debug, Clone, Args)]
#[command(after_help = "\
The client config gets only the command `vds-sh-mcp serve --profile <profile>`: no \
access flags and no credentials. Credentials live in the system keychain, and the \
access level is a setting of the profile: change it later with `vds-sh-mcp ui`.

An existing entry of this server with the same name is updated in place; an entry \
of another server is never replaced.

Codex supports only the user scope (config in $CODEX_HOME/config.toml).")]
pub struct ConnectArgs {
    /// MCP client to register the server in.
    #[arg(value_enum)]
    pub client: ClientKind,
    /// Profile with the credentials and access [default: default].
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    /// Where to register the server in the client. Codex supports only `user`.
    #[arg(long, value_enum, default_value_t = Scope::User)]
    pub scope: Scope,
}

pub fn run(args: ConnectArgs) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("cannot determine the path of vds-sh-mcp")?;
    // Каталог конфигурации Codex: переопределение тестов, иначе обычный каталог.
    let codex_home = match args.client {
        ClientKind::Codex => resolve_codex_home(std::env::var_os(CLIENT_CONFIG_ENV))?,
        ClientKind::ClaudeCode => PathBuf::new(),
    };
    connect(&exe, &codex_home, &mut SystemRunner, &args)
}

/// Каталог конфигурации Codex: переопределение переменной окружения (тесты),
/// иначе каталог из настроек самого Codex.
fn resolve_codex_home(override_dir: Option<OsString>) -> anyhow::Result<PathBuf> {
    match override_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => codex::default_codex_home(),
    }
}

/// Регистрация в выбранном клиенте; зависимости подставляются в тестах.
pub(crate) fn connect(
    exe: &Path,
    codex_home: &Path,
    runner: &mut dyn CommandRunner,
    args: &ConnectArgs,
) -> anyhow::Result<()> {
    profiles::validate_profile_name(&args.profile)?;
    let name = default_server_name(&args.profile);
    let spec = ServerSpec::new(&name, exe, &args.profile)?;

    match args.client {
        ClientKind::ClaudeCode => claude::ensure_available(runner)?,
        // Codex поддерживает только пользовательскую область.
        ClientKind::Codex => codex::ensure_scope(args.scope)?,
    }
    match args.client {
        ClientKind::ClaudeCode => claude::register(runner, args.scope, &spec)?,
        ClientKind::Codex => codex::register(codex_home, &spec)?,
    }
    println!(
        "Registered `{}` in {}: it runs `{}`. Restart the client to pick it up.",
        name,
        args.client.display_name(),
        spec.display()
    );
    println!("Change the access level with `vds-sh-mcp ui`.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::clients::claude::testing::FakeRunner;
    use crate::clients::{DEFAULT_SERVER_NAME, TEST_EXE};

    fn args(client: ClientKind) -> ConnectArgs {
        ConnectArgs {
            client,
            profile: DEFAULT_PROFILE.to_owned(),
            scope: Scope::User,
        }
    }

    #[test]
    fn codex_registration_writes_serve_profile_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        connect(
            Path::new(TEST_EXE),
            &home,
            &mut FakeRunner::default(),
            &args(ClientKind::Codex),
        )
        .unwrap();

        let config = fs::read_to_string(codex::config_path(&home)).unwrap();
        assert!(config.contains("[mcp_servers.vds-sh]"), "{config}");
        assert!(
            config.contains(&format!(
                "args = [\"serve\", \"--profile\", \"{DEFAULT_PROFILE}\"]"
            )),
            "{config}"
        );
        // Флагов доступа и наборов в регистрации нет.
        assert!(!config.contains("allow"), "{config}");
        assert!(!config.contains("toolsets"), "{config}");
    }

    #[test]
    fn codex_reregistration_updates_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        connect(
            Path::new(TEST_EXE),
            &home,
            &mut FakeRunner::default(),
            &args(ClientKind::Codex),
        )
        .unwrap();
        let first = fs::read_to_string(codex::config_path(&home)).unwrap();

        // Другой профиль: запись под новым именем, старая не тронута.
        let mut ci = args(ClientKind::Codex);
        ci.profile = "ci".to_owned();
        connect(Path::new(TEST_EXE), &home, &mut FakeRunner::default(), &ci).unwrap();
        let second = fs::read_to_string(codex::config_path(&home)).unwrap();
        assert!(second.contains("[mcp_servers.vds-sh-ci]"), "{second}");
        assert_eq!(
            second.matches("[mcp_servers.vds-sh]").count(),
            1,
            "{second}"
        );
        assert!(second.contains(&first));

        // Тот же профиль повторно: обновление без дублей.
        connect(Path::new(TEST_EXE), &home, &mut FakeRunner::default(), &ci).unwrap();
        let third = fs::read_to_string(codex::config_path(&home)).unwrap();
        assert_eq!(
            third.matches("[mcp_servers.vds-sh-ci]").count(),
            1,
            "{third}"
        );
        assert_eq!(third, second);
    }

    #[test]
    fn claude_registration_records_the_command() {
        let mut runner = FakeRunner::default();
        let mut args = args(ClientKind::ClaudeCode);
        args.profile = "work".to_owned();
        connect(
            Path::new(TEST_EXE),
            Path::new("/nowhere"),
            &mut runner,
            &args,
        )
        .unwrap();
        assert_eq!(runner.calls.len(), 2, "calls: {:?}", runner.calls);
        assert_eq!(runner.calls[0], ["--version".to_owned()]);
        assert_eq!(
            runner.calls[1],
            [
                "mcp",
                "add",
                "--scope",
                "user",
                "vds-sh-work",
                "--",
                TEST_EXE,
                "serve",
                "--profile",
                "work"
            ]
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
        );
    }

    #[test]
    fn invalid_profile_fails_before_any_change() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        let mut bad = args(ClientKind::Codex);
        bad.profile = "../evil".to_owned();
        let err =
            connect(Path::new(TEST_EXE), &home, &mut FakeRunner::default(), &bad).unwrap_err();
        assert!(err.to_string().contains("invalid profile"), "{err}");
        assert!(!codex::config_path(&home).exists());

        // Имя сервера из имени профиля с дефисом корректно.
        let mut ok = args(ClientKind::Codex);
        ok.profile = "ci-agent".to_owned();
        connect(Path::new(TEST_EXE), &home, &mut FakeRunner::default(), &ok).unwrap();
        let config = fs::read_to_string(codex::config_path(&home)).unwrap();
        assert!(config.contains("[mcp_servers.vds-sh-ci-agent]"), "{config}");
        assert_eq!(DEFAULT_SERVER_NAME, "vds-sh");
    }

    #[test]
    fn codex_home_resolution_prefers_the_override() {
        assert_eq!(
            resolve_codex_home(Some("/tmp/client-config".into())).unwrap(),
            PathBuf::from("/tmp/client-config")
        );
        // Пустое значение и отсутствие переменной — обычный каталог Codex.
        if let Ok(default) = codex::default_codex_home() {
            assert_eq!(resolve_codex_home(None).unwrap(), default);
            assert_eq!(resolve_codex_home(Some("".into())).unwrap(), default);
        }
    }
}
