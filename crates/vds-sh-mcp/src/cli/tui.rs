//! `vds-sh-mcp ui` — TUI профилей ([`mcp_kit::tui`]): профили и их настройки, права и
//! одобрение на macOS, регистрации в Claude Code и Codex, проверка входа в кабинет и
//! инструменты с вызовом.
//!
//! Настройки сервера меняются только здесь. В этом модуле — сервисная часть
//! ([`VdsAdapter`]): чтение и запись `profiles.toml`, проверка настроек как при запуске
//! ([`check_config`]), состояние учётных данных (без них самих), проверка входа запросом к
//! кабинету, сборка сервера и повторная регистрация. Сервер собирается так же, как `serve`
//! ([`Setup`]): действуют только одобренные права.
//!
//! Учётные данные и новые профили TUI mcp-kit не вводит: для этого `vds-sh-mcp auth login`
//! и `vds-sh-mcp connect`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::Session;
use mcp_kit::registrations::{self, Registration, ServerIdentity};
use mcp_kit::removed;
use mcp_kit::settings::{ProfileConfig, SettingsSpec, ToolsetChoice};
use mcp_kit::tui::{self, Field, ProfileView, ServiceAdapter};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use serde_json::{Value, json};
use vds_sh_api::credentials::{CredentialStore, KeyringStore};
use vds_sh_api::spec::{operations, toolsets};

use crate::cli::serve::{Setup, check_config};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{CLIENT_CONFIG_ENV, EXE_STEM, IDENTITY, Scope, ServerSpec, codex};
use crate::profiles::{Profile, ProfileRepo};

const UI_HELP: &str = "\
Tabs of the selected profile:
  1 Profile   whether the cabinet credentials are stored (never the credentials), the access
              and whether it is approved
  2 Settings  access, directories for local files (`save_to`), toolsets, request timeout,
              response limit and logs of the server
  3 Clients   where the server is registered in Claude Code and Codex, and what is wrong there
  4 Account   whether the cabinet accepts the credentials and how many servers it shows
  5 Tools     the tools the profile gives the agent, with a call

Settings: the right arrow moves to the rows, Enter or Space changes a row, x removes or resets \
it, r, w and d set the access level, a adds a directory, * turns on all toolsets and 0 the \
default ones, u undoes the changes, s saves them. The settings take effect after the MCP client \
restarts. On macOS, saving more access than was approved (the level or the directories) asks \
for Touch ID or the macOS password; access that is not approved does not take effect. Custom \
tools files are not supported by vds-sh-mcp.

Clients: f registers the selected entry again as `vds-sh-mcp serve --profile <profile>`.

New profiles and credentials: `vds-sh-mcp auth login --profile <name>` or `vds-sh-mcp connect`. \
Remove a profile with `vds-sh-mcp auth logout --forget --profile <name>`.";

#[derive(Debug, Clone, Args)]
#[command(after_help = UI_HELP)]
pub struct UiArgs {}

pub async fn run(_args: UiArgs) -> anyhow::Result<()> {
    let adapter = VdsAdapter {
        repo: ProfileRepo::open_default(),
        store: Arc::new(KeyringStore),
        exe: mcp_kit::exe::registration_path()
            .map_err(|err| anyhow!("cannot determine the path of {EXE_STEM}: {err}"))?,
        codex_home: match std::env::var_os(CLIENT_CONFIG_ENV).filter(|dir| !dir.is_empty()) {
            Some(dir) => Some(PathBuf::from(dir)),
            None => codex::default_codex_home().ok(),
        },
    };
    tui::run(&adapter).await.map_err(|err| anyhow!(err))
}

/// Сервисная часть TUI для vds.sh.
pub struct VdsAdapter {
    pub repo: ProfileRepo,
    pub store: Arc<dyn CredentialStore>,
    /// Путь к бинарнику для повторной регистрации.
    pub exe: PathBuf,
    /// `$CODEX_HOME`; `None` — не определить (тогда Codex не регистрируется заново).
    pub codex_home: Option<PathBuf>,
}

impl VdsAdapter {
    fn settings_of(&self, profile: &str) -> Result<Profile, String> {
        self.repo
            .settings(profile)
            .map_err(|err| format!("{err:#}"))
    }

    /// Сервер профиля, как у `serve`.
    fn setup(&self, profile: &str) -> Result<Setup, String> {
        let settings = self.settings_of(profile)?;
        let approvals = approval::platform_store(EXE_STEM);
        Setup::load(profile, &settings, self.store.clone(), approvals.as_deref())
            .map_err(|err| format!("{err:#}"))
    }

    async fn session(&self, profile: &str) -> Result<Session, String> {
        let server = self
            .setup(profile)?
            .server()
            .map_err(|err| format!("{err:#}"))?;
        Session::start(server).await.map_err(|err| err.to_string())
    }

    fn profile_fields(&self, name: &str, settings: &Profile) -> Vec<Field> {
        let credentials = match self.store.load(name) {
            Ok(Some(_)) => "stored in the system keychain".to_owned(),
            Ok(None) => format!("missing: run `{EXE_STEM} auth login --profile {name}`"),
            Err(err) => format!("cannot read the keychain: {err}"),
        };
        vec![
            Field::new("Credentials", credentials),
            Field::new(
                "Connected to",
                settings.client.clone().unwrap_or_else(|| "-".into()),
            ),
        ]
    }
}

impl ServiceAdapter for VdsAdapter {
    fn bin(&self) -> &str {
        EXE_STEM
    }

    fn service_name(&self) -> &str {
        "vds.sh"
    }

    fn identity(&self) -> ServerIdentity<'_> {
        IDENTITY
    }

    fn load_profiles(&self) -> Result<Vec<ProfileView>, String> {
        let profiles = self.repo.list().map_err(|err| format!("{err:#}"))?;
        Ok(profiles
            .iter()
            .map(|(name, settings)| ProfileView {
                name: name.clone(),
                config: settings.config(),
                fields: self.profile_fields(name, settings),
            })
            .collect())
    }

    fn settings(&self) -> SettingsSpec {
        SettingsSpec {
            toolsets: toolsets()
                .iter()
                .map(|toolset| {
                    let count = operations()
                        .iter()
                        .filter(|op| op.toolset == toolset.slug)
                        .count();
                    ToolsetChoice {
                        slug: toolset.slug.to_owned(),
                        description: format!("{} ({count} tools)", toolset.description),
                        // Без выбора включены все наборы.
                        default: true,
                    }
                })
                .collect(),
            dynamic_toolsets: false,
            grants: Vec::new(),
        }
    }

    fn check_config(&self, config: &ProfileConfig) -> Result<(), String> {
        check_config(config)
            .map(|_| ())
            .map_err(|err| format!("{err:#}"))
    }

    fn save_config(&self, profile: &str, config: &ProfileConfig) -> Result<(), String> {
        let mut settings = self.settings_of(profile)?;
        settings.set_config(config);
        self.repo
            .upsert(profile, settings)
            .map_err(|err| format!("{err:#}"))
    }

    async fn check_account(&self, profile: &str) -> Result<Vec<Field>, String> {
        let setup = self.setup(profile)?;
        let panel = Field::new("Billing panel", setup.billmgr_url.clone());
        let server = setup.server().map_err(|err| format!("{err:#}"))?;
        let session = Session::start(server)
            .await
            .map_err(|err| err.to_string())?;
        let arguments = object(json!({"jq": "[.doc.elem[]?] | length"}));
        let result = session.call("list_servers", arguments).await;
        session.close().await;
        let sign_in = match result {
            Ok(result) if result.is_error != Some(true) => {
                let count = first_json(&result_text(&result))
                    .and_then(|value| value.as_u64())
                    .map_or_else(|| "?".to_owned(), |count| count.to_string());
                Field::new(
                    "Sign-in",
                    format!("accepted: the cabinet shows {count} server(s)"),
                )
            }
            Ok(result) => Field::new("Sign-in", first_line(&result_text(&result))),
            Err(err) => Field::new("Sign-in", format!("failed: {err}")),
        };
        Ok(vec![panel, sign_in])
    }

    async fn tools(&self, profile: &str) -> Result<Vec<Tool>, String> {
        let session = self.session(profile).await?;
        let tools = session.tools().await.map_err(|err| err.to_string());
        session.close().await;
        tools
    }

    async fn call_tool(
        &self,
        profile: &str,
        tool: &str,
        arguments: JsonObject,
    ) -> Result<CallToolResult, String> {
        let session = self.session(profile).await?;
        let result = session
            .call(tool, arguments)
            .await
            .map_err(|err| err.to_string());
        session.close().await;
        result
    }

    fn reregister(&self, registration: &Registration) -> Result<String, String> {
        reregister(
            registration,
            &self.exe,
            self.codex_home.as_deref(),
            std::env::current_dir().ok().as_deref(),
            &mut SystemRunner,
        )
    }
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

fn result_text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .find_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Первое JSON-значение текста: после него может идти пояснение сервера.
fn first_json(text: &str) -> Option<Value> {
    serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .next()
        .and_then(Result::ok)
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("error")
        .chars()
        .take(200)
        .collect()
}

/// Регистрирует запись заново: `serve --profile <профиль>` и путь к текущему бинарнику; имя
/// и область остаются. Если так записать нельзя, ошибка говорит, что сделать руками.
fn reregister(
    registration: &Registration,
    exe: &Path,
    codex_home: Option<&Path>,
    cwd: Option<&Path>,
    runner: &mut dyn CommandRunner,
) -> Result<String, String> {
    let name = &registration.name;
    if !registration.is_stdio_serve() {
        return Err(format!(
            "`{name}` does not run `{EXE_STEM} serve` over stdio; change it by hand"
        ));
    }
    let spec = ServerSpec::new(name, exe, &registration.serve.profile)
        .map_err(|err| format!("{err:#}"))?;
    let removed = if registration.serve.removed.is_empty() {
        String::new()
    } else {
        format!(
            ". Removed options: {}. Check them on tab 2 (Settings): the profile may not have \
             these settings",
            removed::describe(&registration.serve.removed)
        )
    };
    let by_hand = |reason: &str| {
        format!(
            "`{name}` {reason}; change its command there by hand to `{}`{removed}",
            spec.display()
        )
    };
    match registration.client {
        registrations::Client::ClaudeCode => {
            let scope = match &registration.scope {
                registrations::Scope::User => Scope::User,
                registrations::Scope::Project(dir) if Some(dir.as_path()) == cwd => Scope::Project,
                other => return Err(by_hand(&format!("is registered for {other}"))),
            };
            // `claude mcp` заменяет запись целиком, а значения переменных программа не читает.
            if !registration.env_names.is_empty() {
                return Err(by_hand(&format!(
                    "has environment variables ({}) that a new registration would lose",
                    registration.env_names.join(", ")
                )));
            }
            claude::register(runner, scope, &spec)
        }
        registrations::Client::Codex => {
            let home = codex_home.ok_or("cannot determine $CODEX_HOME")?;
            codex::register(home, &spec)
        }
    }
    .map_err(|err| format!("{err:#}"))?;
    Ok(format!(
        "{} now runs `{}` as `{name}`; restart the client to pick it up{removed}",
        registration.client.display_name(),
        spec.display(),
    ))
}

#[cfg(test)]
mod tests {
    use mcp_kit::{AccessLevel, ProfileAccess};
    use vds_sh_api::credentials::{InMemoryStore, VdsCredentials};

    use super::*;
    use crate::clients::TEST_EXE;
    use crate::clients::claude::testing::FakeRunner;

    fn adapter(dir: &Path, store: Arc<InMemoryStore>) -> VdsAdapter {
        VdsAdapter {
            repo: ProfileRepo::in_dir(dir.join("config")),
            store,
            exe: PathBuf::from(TEST_EXE),
            codex_home: Some(dir.join("codex")),
        }
    }

    #[test]
    fn shows_profiles_without_credentials_and_saves_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(InMemoryStore::new());
        store
            .save(
                "work",
                &VdsCredentials::new("user@example.com", "test-password-UI"),
            )
            .unwrap();
        let adapter = adapter(dir.path(), store);
        adapter
            .repo
            .upsert(
                "work",
                Profile {
                    client: Some("codex".into()),
                    ..Profile::default()
                },
            )
            .unwrap();
        adapter.repo.upsert("empty", Profile::default()).unwrap();

        let profiles = adapter.load_profiles().unwrap();
        let names: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["empty", "work"]);
        let text: String = profiles
            .iter()
            .flat_map(|profile| &profile.fields)
            .map(|field| format!("{}: {}\n", field.label, field.value))
            .collect();
        assert!(!text.contains("test-password-UI"), "{text}");
        assert!(!text.contains("user@example.com"), "{text}");
        assert!(text.contains("auth login --profile empty"), "{text}");

        let mut config = profiles[1].config.clone();
        config.access = ProfileAccess::new(AccessLevel::Write, Vec::new());
        config.toolsets = vec!["servers".into()];
        adapter.check_config(&config).unwrap();
        adapter.save_config("work", &config).unwrap();
        let saved = adapter.repo.settings("work").unwrap();
        assert_eq!(saved.access.level, AccessLevel::Write);
        assert_eq!(saved.toolsets, ["servers"]);
        assert_eq!(saved.client.as_deref(), Some("codex"));

        let mut bad = config;
        bad.toolsets = vec!["nope".into()];
        assert!(adapter.check_config(&bad).is_err());
    }

    #[test]
    fn settings_list_every_toolset_without_grants() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = adapter(dir.path(), Arc::new(InMemoryStore::new()));
        let spec = adapter.settings();
        let slugs: Vec<&str> = spec.toolsets.iter().map(|t| t.slug.as_str()).collect();
        assert_eq!(slugs, ["servers", "billing", "orders"]);
        assert!(!spec.dynamic_toolsets);
        assert!(spec.grants.is_empty());
    }

    #[tokio::test]
    async fn tools_follow_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = adapter(dir.path(), Arc::new(InMemoryStore::new()));
        let tools = adapter.tools("default").await.unwrap();
        let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        assert!(names.contains(&"list_servers".to_owned()), "{names:?}");
        assert!(!names.contains(&"restart_vm".to_owned()), "{names:?}");
    }

    #[test]
    fn reregister_writes_serve_profile() {
        let dir = tempfile::tempdir().unwrap();
        let registration = Registration {
            client: registrations::Client::Codex,
            scope: registrations::Scope::User,
            name: "vds-sh".into(),
            command: PathBuf::from(TEST_EXE),
            args: vec!["serve".into(), "--allow-write".into()],
            env_names: Vec::new(),
            enabled: true,
            serve: registrations::ServeInvocation {
                subcommand: Some("serve".into()),
                profile: "default".into(),
                removed: vec!["--allow-write".into()],
                ..Default::default()
            },
        };
        let codex_home = dir.path().join("codex");
        let message = reregister(
            &registration,
            Path::new(TEST_EXE),
            Some(&codex_home),
            None,
            &mut FakeRunner::default(),
        )
        .unwrap();
        assert!(message.contains("--allow-write"), "{message}");
        let config = std::fs::read_to_string(codex::config_path(&codex_home)).unwrap();
        assert!(
            config.contains("args = [\"serve\", \"--profile\", \"default\"]"),
            "{config}"
        );
    }
}
