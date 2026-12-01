//! Codex: запись `[mcp_servers.<имя>]` в `$CODEX_HOME/config.toml`.
//!
//! Файл правится через `toml_edit`, чтобы сохранить комментарии, форматирование и чужие записи.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use super::{ServerSpec, is_own_command};

/// Переменная окружения Codex с каталогом его конфигурации.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";

/// Каталог конфигурации Codex: `$CODEX_HOME`, иначе `~/.codex`.
pub fn codex_home(env_value: Option<OsString>, home: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    if let Some(dir) = env_value.filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    home.map(|home| home.join(".codex"))
        .context("cannot determine the home directory; set CODEX_HOME")
}

/// Каталог конфигурации Codex текущего пользователя.
pub fn default_codex_home() -> anyhow::Result<PathBuf> {
    codex_home(std::env::var_os(CODEX_HOME_ENV), dirs::home_dir())
}

/// Путь к `config.toml` в каталоге Codex.
pub fn config_path(codex_home: &Path) -> PathBuf {
    codex_home.join("config.toml")
}

/// Прежняя запись с тем же именем.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousEntry {
    /// Имена ключей прежней записи. Значения не возвращаются и не показываются: в чужой или
    /// старой записи в `env` мог лежать токен.
    pub keys: Vec<String>,
    /// Запись запускала `vds-sh-mcp`.
    pub own: bool,
}

/// Записывает `command` и `args` сервера в документ. Остальные записи не меняются; если
/// `[mcp_servers.<имя>]` уже есть, таблица очищается и заполняется заново на том же месте
/// (с теми же комментариями над заголовком).
pub fn apply_entry(
    doc: &mut DocumentMut,
    spec: &ServerSpec,
) -> anyhow::Result<Option<PreviousEntry>> {
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = Table::new();
            // Без отдельного пустого заголовка `[mcp_servers]`.
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .context("`mcp_servers` in the Codex config is not a table; edit it manually")?;

    let mut args = Array::new();
    for arg in &spec.args {
        args.push(arg.as_str());
    }

    let previous = match servers.get_mut(&spec.name) {
        Some(Item::Table(table)) => {
            let previous = PreviousEntry {
                keys: table.iter().map(|(key, _)| key.to_owned()).collect(),
                own: table
                    .get("command")
                    .and_then(Item::as_str)
                    .is_some_and(is_own_command),
            };
            table.clear();
            table.insert("command", value(spec.command.as_str()));
            table.insert("args", value(args));
            Some(previous)
        }
        Some(other) => {
            let previous = PreviousEntry {
                keys: vec![format!("<{}>", other.type_name())],
                own: false,
            };
            *other = Item::Table(new_entry(spec, args));
            Some(previous)
        }
        None => {
            servers.insert(&spec.name, Item::Table(new_entry(spec, args)));
            None
        }
    };
    Ok(previous)
}

fn new_entry(spec: &ServerSpec, args: Array) -> Table {
    let mut table = Table::new();
    table.insert("command", value(spec.command.as_str()));
    table.insert("args", value(args));
    table
}

/// Регистрирует сервер в Codex: своя запись с тем же именем обновляется, чужая —
/// не трогается, вместо неё понятная ошибка.
pub fn register(codex_home: &Path, spec: &ServerSpec) -> anyhow::Result<()> {
    let name = spec.name.as_str();
    let path = config_path(codex_home);
    let original = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", path.display())),
    };
    let mut doc: DocumentMut = original
        .parse()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let previous = apply_entry(&mut doc, spec)?;

    // Чужая запись с этим именем не заменяется: значения старой записи не читаются
    // и не показываются, а менять их молча нельзя.
    if previous.as_ref().is_some_and(|previous| !previous.own) {
        bail!(
            "Codex config already has another MCP server named `{name}`; it was not changed. \
             Remove it from {} or rename this registration",
            path.display()
        );
    }

    let updated = doc.to_string();
    if updated == original {
        return Ok(());
    }
    if !codex_home.exists() {
        fs::create_dir_all(codex_home)
            .with_context(|| format!("failed to create {}", codex_home.display()))?;
    }
    // Запись по исходному пути (а не через rename), чтобы не сломать symlink на dotfiles.
    fs::write(&path, updated).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

/// Проверка области: Codex поддерживает только пользовательскую.
pub fn ensure_scope(scope: super::Scope) -> anyhow::Result<()> {
    if scope != super::Scope::User {
        bail!("Codex supports only `--scope user` (config in $CODEX_HOME/config.toml)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ServerSpec {
        ServerSpec {
            name: "vds-sh".into(),
            command: "/usr/local/bin/vds-sh-mcp".into(),
            args: vec!["serve".into(), "--profile".into(), "default".into()],
        }
    }

    /// Конфиг со старым сервером под другим именем и чужой записью `vds-sh`.
    const EXISTING: &str = r#"# Codex config
model = "gpt-5"  # inline comment

[mcp_servers.other_server]
url = "http://localhost:9903/mcp"
bearer_token_env_var = "LEGACY_TOKEN"

# another tool
[mcp_servers.vds-sh]
command = "/opt/other/bin/thing"
args = ["run"]

[profiles.fast]
model = "gpt-5-mini"
"#;

    #[test]
    fn codex_home_resolution() {
        assert_eq!(
            codex_home(Some("/tmp/codex".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/tmp/codex")
        );
        assert_eq!(
            codex_home(Some("".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/home/u").join(".codex")
        );
        assert!(codex_home(None, None).is_err());
    }

    #[test]
    fn codex_home_resolution_windows() {
        // В Windows `dirs::home_dir()` — `%USERPROFILE%`; `CODEX_HOME` берётся как есть.
        assert_eq!(
            codex_home(Some(r"D:\codex".into()), Some(r"C:\Users\u".into())).unwrap(),
            PathBuf::from(r"D:\codex")
        );
        assert_eq!(
            codex_home(None, Some(r"C:\Users\u".into())).unwrap(),
            PathBuf::from(r"C:\Users\u").join(".codex")
        );
    }

    #[test]
    fn windows_path_round_trips_through_toml() {
        let exe = r"C:\Users\u\AppData\Local\Programs\vds-sh-mcp\vds-sh-mcp.exe";
        let spec = ServerSpec {
            command: exe.into(),
            ..spec()
        };
        let mut doc = DocumentMut::new();
        apply_entry(&mut doc, &spec).unwrap();
        // Обратные косые черты в TOML экранируются или пишутся литеральной строкой:
        // после разбора путь тот же.
        let parsed: DocumentMut = doc.to_string().parse().unwrap();
        assert_eq!(
            parsed["mcp_servers"]["vds-sh"]["command"].as_str(),
            Some(exe)
        );

        // Прежняя запись с Windows-путём (любая форма строки TOML) — своя.
        for existing in [
            "[mcp_servers.vds-sh]\ncommand = 'C:\\Tools\\vds-sh-mcp.exe'\n",
            "[mcp_servers.vds-sh]\ncommand = \"C:\\\\Tools\\\\VDS-SH-MCP.EXE\"\n",
        ] {
            let mut doc: DocumentMut = existing.parse().unwrap();
            let previous = apply_entry(&mut doc, &spec).unwrap().unwrap();
            assert!(previous.own, "{existing}");
        }
    }

    #[test]
    fn adds_entry_to_empty_config() {
        let mut doc = DocumentMut::new();
        assert_eq!(apply_entry(&mut doc, &spec()).unwrap(), None);
        assert_eq!(
            doc.to_string(),
            "[mcp_servers.vds-sh]\ncommand = \"/usr/local/bin/vds-sh-mcp\"\nargs = [\"serve\", \"--profile\", \"default\"]\n"
        );
    }

    #[test]
    fn replaces_own_entry_and_preserves_everything_else() {
        let own = EXISTING.replace("/opt/other/bin/thing", "/usr/local/bin/vds-sh-mcp");
        let mut doc: DocumentMut = own.parse().unwrap();
        let previous = apply_entry(&mut doc, &spec()).unwrap().unwrap();
        assert_eq!(previous.keys, ["command", "args"]);
        assert!(previous.own);

        let text = doc.to_string();
        assert!(text.contains("[mcp_servers.other_server]"), "{text}");
        assert!(text.contains("[profiles.fast]"), "{text}");
        assert!(
            text.contains("command = \"/usr/local/bin/vds-sh-mcp\""),
            "{text}"
        );
        // Повторная запись не создаёт дублей.
        let mut doc: DocumentMut = text.parse().unwrap();
        apply_entry(&mut doc, &spec()).unwrap();
        assert_eq!(doc.to_string(), text);
    }

    #[test]
    fn register_writes_file_in_temp_codex_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex-home");
        register(&home, &spec()).unwrap();
        let text = fs::read_to_string(config_path(&home)).unwrap();
        assert!(text.contains("[mcp_servers.vds-sh]"), "{text}");
        assert!(
            text.contains("args = [\"serve\", \"--profile\", \"default\"]"),
            "{text}"
        );

        // Повторная регистрация ничего не меняет и не дублирует.
        register(&home, &spec()).unwrap();
        assert_eq!(fs::read_to_string(config_path(&home)).unwrap(), text);
    }

    #[test]
    fn register_keeps_foreign_entry() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(config_path(dir.path()), EXISTING).unwrap();
        let err = register(dir.path(), &spec()).unwrap_err();
        assert!(err.to_string().contains("another MCP server"), "{err}");
        assert!(err.to_string().contains("it was not changed"), "{err}");
        assert_eq!(
            fs::read_to_string(config_path(dir.path())).unwrap(),
            EXISTING
        );
    }

    #[test]
    fn rejects_non_table_mcp_servers() {
        let mut doc: DocumentMut = "mcp_servers = 1\n".parse().unwrap();
        assert!(apply_entry(&mut doc, &spec()).is_err());
    }

    #[test]
    fn scope_project_is_rejected_for_codex() {
        assert!(ensure_scope(super::super::Scope::User).is_ok());
        let err = ensure_scope(super::super::Scope::Project).unwrap_err();
        assert!(err.to_string().contains("--scope user"), "{err}");
    }
}
