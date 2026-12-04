//! `vds-sh-mcp connect` — подключение сервера к MCP-клиенту.
//!
//! Сценарий: проверки клиента до любых изменений → учётные данные (уже сохранённые или
//! скрытый ввод с проверкой входа) → профиль в `profiles.toml` (новый — только чтение,
//! настройки существующего не меняются) → регистрация `serve --profile <имя>` в клиенте.
//! В конфигурацию клиента попадает только команда запуска: ни флагов доступа, ни учётных
//! данных. Уровень доступа меняется только в `vds-sh-mcp ui`.
//!
//! Claude Code регистрируется через его CLI (`claude mcp add`), Codex — записью
//! `[mcp_servers.<имя>]` в `config.toml`. Имя сервера: `vds-sh` для профиля `default`,
//! `vds-sh-<профиль>` для остальных.

use std::ffi::OsString;
use std::io::IsTerminal as _;
use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::Args;
use mcp_kit::registrations::ConfigPaths;
use vds_sh_api::credentials::{CredentialStore, KeyringStore};
use vds_sh_api::spec::BILLMGR_BASE_URL;

use crate::cli::auth::{BillmgrChecker, SignInCheck, check_and_store, prompt_credentials};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{
    CLIENT_CONFIG_ENV, ClientKind, EXE_STEM, Scope, ServerSpec, codex, default_server_name,
};
use crate::profiles::{DEFAULT_PROFILE, ProfileRepo, validate_profile_name};
use crate::ui::{TerminalUi, Ui};

#[derive(Debug, Clone, Args)]
#[command(after_help = "\
The client config gets only the command `vds-sh-mcp serve --profile <profile>`: no access \
flags and no credentials. If the profile has no stored credentials, the cabinet login and \
password are asked in the terminal (the password with hidden input), checked against the \
cabinet and stored only in the system keychain.

A new profile is read-only; an existing profile keeps its settings. Change the access and the \
other settings later in `vds-sh-mcp ui`.

An existing entry of this server with the same name is updated in place; an entry of another \
server is never replaced. Claude Code can only replace the whole entry, so connect first reads \
it: if it already has this command, it stays as it is; if it sets environment variables, \
connect changes nothing and says what to do.

Codex supports only the user scope (config in $CODEX_HOME/config.toml).")]
pub struct ConnectArgs {
    /// MCP client to register the server in.
    #[arg(value_enum)]
    pub client: ClientKind,
    /// Profile with the credentials and the settings [default: default].
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    /// Where to register the server in the client. Codex supports only `user`.
    #[arg(long, value_enum, default_value_t = Scope::User)]
    pub scope: Scope,
    /// Store new credentials without checking the sign-in against the cabinet.
    #[arg(long)]
    pub skip_check: bool,
}

pub async fn run(args: ConnectArgs) -> anyhow::Result<()> {
    let exe = mcp_kit::exe::registration_path()
        .with_context(|| format!("cannot determine the path of {EXE_STEM}"))?;
    let codex_home = match args.client {
        ClientKind::Codex => resolve_codex_home(std::env::var_os(CLIENT_CONFIG_ENV))?,
        ClientKind::ClaudeCode => PathBuf::new(),
    };
    let checker = (!args.skip_check).then(|| BillmgrChecker {
        base_url: BILLMGR_BASE_URL.to_owned(),
    });
    let repo = ProfileRepo::open_default();
    let mut env = ConnectEnv {
        store: &KeyringStore,
        repo: &repo,
        checker: checker.as_ref(),
        runner: &mut SystemRunner,
        ui: &mut TerminalUi,
        interactive: std::io::stdin().is_terminal(),
        exe,
        paths: ConfigPaths::discover(std::env::current_dir().ok().as_deref()),
        codex_home,
    };
    connect(&mut env, &args).await
}

/// Каталог конфигурации Codex: переопределение переменной окружения (тесты), иначе каталог
/// из настроек самого Codex.
fn resolve_codex_home(override_dir: Option<OsString>) -> anyhow::Result<PathBuf> {
    match override_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => codex::default_codex_home(),
    }
}

/// Зависимости `connect`; в тестах подменяются хранилищем в памяти и временными каталогами.
pub struct ConnectEnv<'a, C> {
    pub store: &'a dyn CredentialStore,
    pub repo: &'a ProfileRepo,
    /// Проверка входа; `None` — без проверки (`--skip-check`).
    pub checker: Option<&'a C>,
    pub runner: &'a mut dyn CommandRunner,
    pub ui: &'a mut dyn Ui,
    /// Можно ли спросить учётные данные в терминале.
    pub interactive: bool,
    pub exe: PathBuf,
    /// Файлы, в которых ищется готовая запись Claude Code.
    pub paths: ConfigPaths,
    pub codex_home: PathBuf,
}

pub async fn connect<C: SignInCheck>(
    env: &mut ConnectEnv<'_, C>,
    args: &ConnectArgs,
) -> anyhow::Result<()> {
    let profile = args.profile.as_str();
    validate_profile_name(profile)?;
    let client = args.client;
    let name = default_server_name(profile);
    let spec = ServerSpec::new(&name, &env.exe, profile)?;

    // Проверки клиента — до ввода учётных данных, чтобы не спрашивать их зря.
    let up_to_date = match client {
        ClientKind::ClaudeCode => claude::is_up_to_date(&env.paths, args.scope, &spec)?,
        ClientKind::Codex => {
            codex::ensure_scope(args.scope)?;
            false
        }
    };
    if client == ClientKind::ClaudeCode && !up_to_date {
        claude::ensure_available(env.runner)?;
    }

    if env.store.load(profile)?.is_some() {
        env.ui.say(&format!(
            "Using the credentials already stored for profile `{profile}`. To replace them run \
             `{EXE_STEM} auth login --profile {profile}`."
        ));
    } else if env.interactive {
        let credentials = prompt_credentials(env.ui, profile)?;
        check_and_store(env.ui, env.store, env.checker, profile, &credentials).await?;
    } else {
        bail!(
            "no credentials are stored for profile `{profile}` and there is no terminal to ask \
             for them: run `{EXE_STEM} auth login --profile {profile}` in a terminal first"
        );
    }

    let mut settings = env.repo.settings(profile)?;
    settings.client = Some(client.name().to_owned());
    env.repo.upsert(profile, settings)?;
    env.ui.say(&format!(
        "Profile `{profile}` saved to {}.",
        env.repo.path().display()
    ));

    match client {
        ClientKind::ClaudeCode if up_to_date => {
            env.ui.say("Claude Code config is already up to date.");
        }
        ClientKind::ClaudeCode => claude::register(env.runner, args.scope, &spec)?,
        ClientKind::Codex => codex::register(&env.codex_home, &spec)?,
    }
    env.ui.say(&format!(
        "Registered `{name}` in {}: it runs `{}`. Restart the client to pick it up.",
        client.display_name(),
        spec.display()
    ));
    env.ui.say(&format!(
        "Change the access and the other settings of the profile in `{EXE_STEM} ui`."
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use vds_sh_api::credentials::{InMemoryStore, VdsCredentials};

    use super::*;
    use crate::cli::auth::testing::FakeChecker;
    use crate::clients::claude::testing::FakeRunner;
    use crate::clients::{DEFAULT_SERVER_NAME, TEST_EXE};
    use crate::profiles::Profile;
    use crate::ui::testing::ScriptedUi;

    const PASSWORD: &str = "test-password-LEAKCHECK-9";

    struct Fixture {
        dir: tempfile::TempDir,
        store: InMemoryStore,
        repo: ProfileRepo,
        checker: FakeChecker,
        runner: FakeRunner,
        ui: ScriptedUi,
        interactive: bool,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            Self {
                store: InMemoryStore::new(),
                repo: ProfileRepo::in_dir(dir.path().join("config")),
                checker: FakeChecker {
                    password: PASSWORD.into(),
                },
                runner: FakeRunner::default(),
                ui: ScriptedUi::default(),
                interactive: true,
                dir,
            }
        }

        fn codex_home(&self) -> PathBuf {
            self.dir.path().join("codex-home")
        }

        fn with_credentials(self, profile: &str) -> Self {
            self.store
                .save(profile, &VdsCredentials::new("user@example.com", PASSWORD))
                .unwrap();
            self
        }

        async fn connect(&mut self, args: &ConnectArgs) -> anyhow::Result<()> {
            let codex_home = self.codex_home();
            let mut env = ConnectEnv {
                store: &self.store,
                repo: &self.repo,
                checker: (!args.skip_check).then_some(&self.checker),
                runner: &mut self.runner,
                ui: &mut self.ui,
                interactive: self.interactive,
                exe: PathBuf::from(TEST_EXE),
                paths: ConfigPaths {
                    claude_json: Some(self.dir.path().join(".claude.json")),
                    project_mcp_json: Some(self.dir.path().join(".mcp.json")),
                    codex_config: None,
                },
                codex_home,
            };
            connect(&mut env, args).await
        }
    }

    fn args(client: ClientKind) -> ConnectArgs {
        ConnectArgs {
            client,
            profile: DEFAULT_PROFILE.to_owned(),
            scope: Scope::User,
            skip_check: false,
        }
    }

    #[tokio::test]
    async fn codex_registration_writes_serve_profile_only() {
        let mut fixture = Fixture::new().with_credentials(DEFAULT_PROFILE);
        fixture.connect(&args(ClientKind::Codex)).await.unwrap();
        let config = fs::read_to_string(codex::config_path(&fixture.codex_home())).unwrap();
        assert!(config.contains("[mcp_servers.vds-sh]"), "{config}");
        assert!(
            config.contains("args = [\"serve\", \"--profile\", \"default\"]"),
            "{config}"
        );
        assert!(!config.contains("allow"), "{config}");
        assert!(!config.contains("toolsets"), "{config}");
        let profile = fixture.repo.settings(DEFAULT_PROFILE).unwrap();
        assert_eq!(profile.client.as_deref(), Some("codex"));
        assert!(profile.access.is_read_only());
    }

    #[tokio::test]
    async fn codex_reregistration_updates_without_duplicates() {
        let mut fixture = Fixture::new()
            .with_credentials(DEFAULT_PROFILE)
            .with_credentials("ci");
        fixture.connect(&args(ClientKind::Codex)).await.unwrap();
        let path = codex::config_path(&fixture.codex_home());
        let first = fs::read_to_string(&path).unwrap();
        let mut ci = args(ClientKind::Codex);
        ci.profile = "ci".to_owned();
        fixture.connect(&ci).await.unwrap();
        let second = fs::read_to_string(&path).unwrap();
        assert!(second.contains("[mcp_servers.vds-sh-ci]"), "{second}");
        assert_eq!(second.matches("[mcp_servers.vds-sh]").count(), 1);
        assert!(second.contains(&first));
        fixture.connect(&ci).await.unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), second);
    }

    #[tokio::test]
    async fn asks_checks_and_stores_new_credentials() {
        let mut fixture = Fixture::new();
        fixture.ui.answers.push_back("user@example.com".into());
        fixture.ui.passwords.push_back(PASSWORD.into());
        let mut args = args(ClientKind::ClaudeCode);
        args.profile = "work".to_owned();
        fixture.connect(&args).await.unwrap();
        assert!(fixture.store.load("work").unwrap().is_some());
        assert_eq!(fixture.runner.calls.len(), 2, "{:?}", fixture.runner.calls);
        assert_eq!(fixture.runner.calls[0], ["--version".to_owned()]);
        assert_eq!(
            fixture.runner.calls[1],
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
            .map(str::to_owned)
        );
        assert!(!fixture.ui.text().contains(PASSWORD));
    }

    #[tokio::test]
    async fn rejected_credentials_change_nothing() {
        let mut fixture = Fixture::new();
        fixture.ui.answers.push_back("user@example.com".into());
        fixture.ui.passwords.push_back("wrong".into());
        let err = fixture.connect(&args(ClientKind::Codex)).await.unwrap_err();
        assert!(format!("{err:#}").contains("nothing was stored"), "{err:#}");
        assert!(fixture.store.load(DEFAULT_PROFILE).unwrap().is_none());
        assert!(!fixture.repo.path().exists());
        assert!(!codex::config_path(&fixture.codex_home()).exists());
    }

    #[tokio::test]
    async fn without_a_terminal_credentials_are_required() {
        let mut fixture = Fixture::new();
        fixture.interactive = false;
        let err = fixture.connect(&args(ClientKind::Codex)).await.unwrap_err();
        assert!(err.to_string().contains("auth login"), "{err}");
    }

    #[tokio::test]
    async fn existing_profile_keeps_its_settings() {
        let mut fixture = Fixture::new().with_credentials(DEFAULT_PROFILE);
        let profile = Profile {
            access: mcp_kit::ProfileAccess::new(mcp_kit::AccessLevel::Write, Vec::new()),
            toolsets: vec!["billing".into()],
            ..Profile::default()
        };
        fixture.repo.upsert(DEFAULT_PROFILE, profile).unwrap();
        fixture.connect(&args(ClientKind::Codex)).await.unwrap();
        let saved = fixture.repo.settings(DEFAULT_PROFILE).unwrap();
        assert_eq!(saved.access.level, mcp_kit::AccessLevel::Write);
        assert_eq!(saved.toolsets, ["billing"]);
    }

    #[tokio::test]
    async fn invalid_profile_fails_before_any_change() {
        let mut fixture = Fixture::new();
        let mut bad = args(ClientKind::Codex);
        bad.profile = "../evil".to_owned();
        let err = fixture.connect(&bad).await.unwrap_err();
        assert!(err.to_string().contains("invalid profile"), "{err}");
        assert!(!codex::config_path(&fixture.codex_home()).exists());
        assert_eq!(DEFAULT_SERVER_NAME, "vds-sh");
        assert!(Path::new(TEST_EXE).is_absolute());
    }

    #[test]
    fn codex_home_resolution_prefers_the_override() {
        assert_eq!(
            resolve_codex_home(Some("/tmp/client-config".into())).unwrap(),
            PathBuf::from("/tmp/client-config")
        );
        if let Ok(default) = codex::default_codex_home() {
            assert_eq!(resolve_codex_home(None).unwrap(), default);
            assert_eq!(resolve_codex_home(Some("".into())).unwrap(), default);
        }
    }
}
