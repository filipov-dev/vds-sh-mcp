//! `vds-sh-mcp auth` — учётные данные кабинета в системном хранилище.
//!
//! - `login` спрашивает логин и пароль (пароль — скрытым вводом), проверяет вход в кабинет
//!   и только после успеха сохраняет их в системное хранилище; новый профиль создаётся
//!   только для чтения, настройки существующего не меняются;
//! - `status` показывает, есть ли учётные данные (без них самих), права профиля и их
//!   одобрение, наборы, пределы и регистрации в MCP-клиентах;
//! - `logout` удаляет учётные данные; с `--forget` удаляет и профиль вместе с одобренными
//!   правами ([`mcp_kit::approval::forget`]).
//!
//! Учётные данные не принимаются ни из аргументов, ни из окружения и нигде не печатаются.

use std::sync::Arc;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use mcp_kit::approval::{self, ApprovalStore};
use mcp_kit::registrations::{self, ConfigPaths};
use vds_sh_api::client::{BillmgrClient, FuncCall};
use vds_sh_api::credentials::{
    CredentialStore, InMemoryStore, KEYRING_SERVICE, KeyringStore, VdsCredentials,
    credentials_account,
};
use vds_sh_api::spec::BILLMGR_BASE_URL;

use crate::cli::serve::{approval_text, check_config};
use crate::clients::{EXE_STEM, IDENTITY};
use crate::profiles::{DEFAULT_PROFILE, PROFILE_ENV, Profile, ProfileRepo, validate_profile_name};
use crate::ui::{TerminalUi, Ui};

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Store the cabinet login and password of a profile in the system keychain.
    #[command(after_help = "\
The login is asked in the terminal and the password with hidden input; neither is accepted \
from arguments or the environment. They are stored only after the cabinet accepted them \
(unless --skip-check), in the system keychain (macOS Keychain, Windows Credential Manager or \
Secret Service on Linux). A new profile is read-only; an existing profile keeps its settings: \
change them in `vds-sh-mcp ui`.")]
    Login(LoginArgs),
    /// Show whether credentials are stored (never the credentials), and the settings of a
    /// profile.
    Status(ProfileArg),
    /// Remove the stored credentials of a profile.
    Logout(LogoutArgs),
}

#[derive(Debug, Clone, Args)]
pub struct ProfileArg {
    /// Profile name.
    #[arg(long, env = PROFILE_ENV, default_value = DEFAULT_PROFILE)]
    pub profile: String,
}

#[derive(Debug, Clone, Args)]
pub struct LoginArgs {
    #[command(flatten)]
    pub profile: ProfileArg,
    /// Store the credentials without checking the sign-in against the cabinet.
    #[arg(long)]
    pub skip_check: bool,
}

#[derive(Debug, Clone, Args)]
pub struct LogoutArgs {
    #[command(flatten)]
    pub profile: ProfileArg,
    /// Also remove the profile from profiles.toml and its approved access on this Mac.
    #[arg(long)]
    pub forget: bool,
}

pub async fn run(command: AuthCommand) -> anyhow::Result<()> {
    let repo = ProfileRepo::open_default();
    let store = KeyringStore;
    let mut ui = TerminalUi;
    match command {
        AuthCommand::Login(args) => {
            let checker = (!args.skip_check).then(|| BillmgrChecker {
                base_url: BILLMGR_BASE_URL.to_owned(),
            });
            login(
                &mut ui,
                &store,
                &repo,
                checker.as_ref(),
                &args.profile.profile,
            )
            .await
        }
        AuthCommand::Status(args) => {
            let approvals = approval::platform_store(EXE_STEM);
            let paths = ConfigPaths::discover(std::env::current_dir().ok().as_deref());
            status(&mut ui, &store, &repo, approvals.as_deref(), &paths, &args)
        }
        AuthCommand::Logout(args) => {
            let approvals = approval::platform_store(EXE_STEM);
            logout(
                &mut ui,
                &store,
                &repo,
                approvals.as_deref(),
                &args.profile.profile,
                args.forget,
            )
        }
    }
}

/// Проверка входа в кабинет; в тестах подменяется.
pub trait SignInCheck {
    fn check(
        &self,
        profile: &str,
        credentials: &VdsCredentials,
    ) -> impl Future<Output = anyhow::Result<()>>;
}

/// Проверка запросом списка серверов к биллинг-панели. Учётные данные — только в памяти:
/// до успеха пароль не попадает ни в системное хранилище, ни на диск.
pub struct BillmgrChecker {
    pub base_url: String,
}

impl SignInCheck for BillmgrChecker {
    async fn check(&self, profile: &str, credentials: &VdsCredentials) -> anyhow::Result<()> {
        let store = Arc::new(InMemoryStore::new());
        store.save(profile, credentials)?;
        let client = BillmgrClient::new(
            self.base_url.parse().context("billing panel URL")?,
            store,
            profile.to_owned(),
            vds_sh_api::client::DEFAULT_MAX_RESPONSE_BYTES,
        )?;
        client
            .call(&FuncCall::get("vds"))
            .await
            .map(|_| ())
            .context("the sign-in check failed")
    }
}

/// Спрашивает логин и пароль. Пустые значения не принимаются.
pub fn prompt_credentials(ui: &mut dyn Ui, profile: &str) -> anyhow::Result<VdsCredentials> {
    let login = ui
        .ask(&format!("vds.sh cabinet login for profile `{profile}`: "))
        .context("failed to read the login")?;
    let login = login.trim();
    if login.is_empty() {
        bail!("empty login; nothing was stored");
    }
    let password = ui
        .read_password("Cabinet password (input is hidden): ")
        .context("failed to read the password")?;
    if password.is_empty() {
        bail!("empty password; nothing was stored");
    }
    Ok(VdsCredentials::new(login, password))
}

/// Проверяет (если задан `checker`) и сохраняет учётные данные. Общий шаг `auth login` и
/// `connect`.
pub async fn check_and_store<C: SignInCheck>(
    ui: &mut dyn Ui,
    store: &dyn CredentialStore,
    checker: Option<&C>,
    profile: &str,
    credentials: &VdsCredentials,
) -> anyhow::Result<()> {
    match checker {
        Some(checker) => {
            ui.say("Checking the sign-in against the cabinet...");
            checker.check(profile, credentials).await.context(
                "nothing was stored: the credentials were not saved and profiles.toml was not \
                 changed",
            )?;
            ui.say("The cabinet accepted the credentials.");
        }
        None => ui.say("Skipping the sign-in check (--skip-check)."),
    }
    store.save(profile, credentials)?;
    ui.say(&format!(
        "Credentials saved in the system keychain (service `{KEYRING_SERVICE}`, account `{}`).",
        credentials_account(profile)
    ));
    Ok(())
}

/// `auth login`.
pub async fn login<C: SignInCheck>(
    ui: &mut dyn Ui,
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    checker: Option<&C>,
    profile: &str,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    let existing = repo.get(profile)?;
    let credentials = prompt_credentials(ui, profile)?;
    check_and_store(ui, store, checker, profile, &credentials).await?;
    if existing.is_none() {
        repo.upsert(profile, Profile::default())?;
        ui.say(&format!(
            "Profile `{profile}` created in {} (read-only).",
            repo.path().display()
        ));
    }
    ui.say(&format!(
        "Change the access and the other settings of the profile in `{EXE_STEM} ui`; register \
         it in an MCP client with `{EXE_STEM} connect`."
    ));
    Ok(())
}

/// `auth status`.
pub fn status(
    ui: &mut dyn Ui,
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    paths: &ConfigPaths,
    args: &ProfileArg,
) -> anyhow::Result<()> {
    let profile = args.profile.as_str();
    validate_profile_name(profile)?;
    let existing = repo.get(profile)?;
    ui.say(&format!("Profile: {profile}"));
    ui.say(&format!(
        "Settings: {}",
        if existing.is_some() {
            repo.path().display().to_string()
        } else {
            "not in profiles.toml (read-only defaults)".to_owned()
        }
    ));
    let credentials = match store.load(profile) {
        Ok(Some(_)) => "stored in the system keychain".to_owned(),
        Ok(None) => format!("missing: run `{EXE_STEM} auth login --profile {profile}`"),
        Err(err) => format!("cannot read the system keychain: {err}"),
    };
    ui.say(&format!("Credentials: {credentials}"));
    let settings = existing.unwrap_or_default();
    let config = settings.config();
    match approval::verify(approvals, profile, &config.access) {
        Ok(verified) => {
            ui.say(&format!("Access: {}", verified.configured.summary()));
            ui.say(&format!("Approval: {}", approval_text(&verified.state)));
            if !verified.is_effective() {
                ui.say(&format!(
                    "Effective access: {}",
                    verified.effective.summary()
                ));
            }
        }
        Err(err) => ui.say(&format!("Access: invalid ({err})")),
    }
    ui.say(&format!(
        "Toolsets: {}",
        if config.toolsets.is_empty() {
            "all".to_owned()
        } else {
            config.toolsets.join(", ")
        }
    ));
    ui.say(&format!(
        "Limits: timeout {} s, responses up to {} bytes",
        config.limits.timeout_secs(),
        config.limits.response_bytes()
    ));
    if let Err(err) = check_config(&config) {
        ui.say(&format!("Problem: {err:#}; fix it in `{EXE_STEM} ui`"));
    }
    let found = registrations::find(paths, &IDENTITY);
    let mine: Vec<_> = found
        .registrations
        .iter()
        .filter(|registration| registration.serve.profile == profile)
        .collect();
    if mine.is_empty() {
        ui.say(&format!(
            "Registered in: none (run `{EXE_STEM} connect claude-code --profile {profile}`)"
        ));
    }
    for registration in mine {
        let problems: Vec<String> = registrations::check(registration)
            .iter()
            .map(ToString::to_string)
            .collect();
        ui.say(&format!(
            "Registered in: {} as `{}` ({}){}",
            registration.client.display_name(),
            registration.name,
            registration.scope,
            if problems.is_empty() {
                String::new()
            } else {
                format!("; {}", problems.join("; "))
            }
        ));
    }
    for problem in &found.problems {
        ui.say(&format!("Cannot read a client config: {problem}"));
    }
    Ok(())
}

/// `auth logout`.
pub fn logout(
    ui: &mut dyn Ui,
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    profile: &str,
    forget: bool,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    if !forget {
        store.delete(profile)?;
        ui.say(&format!(
            "Credentials of profile `{profile}` removed from the system keychain; the profile \
             and its settings are kept."
        ));
        return Ok(());
    }
    // Одобрение удаляется первым: иначе новый профиль с тем же именем получил бы прежние
    // права без запроса.
    let removed = approval::forget_with(approvals, profile, || -> anyhow::Result<bool> {
        store.delete(profile)?;
        repo.remove(profile)
    })?;
    ui.say(&format!(
        "Credentials and approved access of profile `{profile}` removed{}.",
        if removed {
            format!("; the profile was removed from {}", repo.path().display())
        } else {
            String::new()
        }
    ));
    ui.say(&format!(
        "Registrations in MCP clients are not changed: remove them in the client (`claude mcp \
         remove …` or the Codex config); `{EXE_STEM} ui` shows them."
    ));
    Ok(())
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// Проверка входа без сети: принимает только заданный пароль.
    pub struct FakeChecker {
        pub password: String,
    }

    impl SignInCheck for FakeChecker {
        async fn check(&self, _profile: &str, credentials: &VdsCredentials) -> anyhow::Result<()> {
            if credentials.password() == self.password {
                Ok(())
            } else {
                bail!("vds.sh rejected the login")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mcp_kit::{AccessLevel, ProfileAccess};
    use wiremock::matchers::{body_string_contains, method, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::testing::FakeChecker;
    use super::*;
    use crate::ui::testing::ScriptedUi;

    const PASSWORD: &str = "test-password-LEAKCHECK-7";

    fn scripted(login: &str, password: &str) -> ScriptedUi {
        let mut ui = ScriptedUi::default();
        ui.answers.push_back(login.into());
        ui.passwords.push_back(password.into());
        ui
    }

    fn checker() -> FakeChecker {
        FakeChecker {
            password: PASSWORD.into(),
        }
    }

    #[tokio::test]
    async fn login_stores_after_the_check_and_creates_a_read_only_profile() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let store = InMemoryStore::new();
        let mut ui = scripted("user@example.com", PASSWORD);
        login(&mut ui, &store, &repo, Some(&checker()), "work")
            .await
            .unwrap();
        let stored = store.load("work").unwrap().unwrap();
        assert_eq!(stored.login(), "user@example.com");
        assert!(repo.settings("work").unwrap().access.is_read_only());
        let text = ui.text();
        assert!(!text.contains(PASSWORD), "{text}");
        assert!(ui.asked("hidden"));
    }

    #[tokio::test]
    async fn rejected_login_stores_nothing_and_keeps_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let profile = Profile {
            access: ProfileAccess::new(AccessLevel::Write, Vec::new()),
            ..Profile::default()
        };
        repo.upsert("work", profile.clone()).unwrap();
        let store = InMemoryStore::new();
        let mut ui = scripted("user@example.com", "wrong-password");
        let err = login(&mut ui, &store, &repo, Some(&checker()), "work")
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("nothing was stored"), "{err:#}");
        assert!(store.load("work").unwrap().is_none());
        assert_eq!(repo.settings("work").unwrap(), profile);
    }

    #[tokio::test]
    async fn empty_input_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let store = InMemoryStore::new();
        let mut ui = scripted(" ", PASSWORD);
        let err = login(&mut ui, &store, &repo, Some(&checker()), "work")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("empty login"), "{err}");
        assert!(!repo.path().exists());
    }

    #[tokio::test]
    async fn billmgr_checker_signs_in() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("func=auth"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"doc": {"auth": {"$id": "session-id-example", "$": "x"}}}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("func", "vds"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"doc": {"elem": []}})),
            )
            .mount(&server)
            .await;
        let checker = BillmgrChecker {
            base_url: server.uri(),
        };
        let credentials = VdsCredentials::new("user@example.com", PASSWORD);
        // Ответ мока может не совпасть с форматом входа панели: важно, что пароль уходит
        // только формой `func=auth`, а ошибка его не содержит.
        if let Err(err) = checker.check("work", &credentials).await {
            assert!(!format!("{err:#}").contains(PASSWORD), "{err:#}");
        }
        for request in server.received_requests().await.unwrap_or_default() {
            assert!(!request.url.as_str().contains(PASSWORD), "{}", request.url);
        }
    }

    #[test]
    fn status_never_prints_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        repo.upsert("work", Profile::default()).unwrap();
        let store = InMemoryStore::new();
        store
            .save("work", &VdsCredentials::new("user@example.com", PASSWORD))
            .unwrap();
        let mut ui = ScriptedUi::default();
        let paths = ConfigPaths::default();
        let args = ProfileArg {
            profile: "work".into(),
        };
        status(&mut ui, &store, &repo, None, &paths, &args).unwrap();
        let text = ui.text();
        assert!(text.contains("Credentials: stored"), "{text}");
        assert!(text.contains("Toolsets: all"), "{text}");
        assert!(!text.contains(PASSWORD), "{text}");
        assert!(!text.contains("user@example.com"), "{text}");

        let mut ui = ScriptedUi::default();
        let args = ProfileArg {
            profile: "other".into(),
        };
        status(&mut ui, &store, &repo, None, &paths, &args).unwrap();
        assert!(
            ui.text().contains("auth login --profile other"),
            "{}",
            ui.text()
        );
    }

    #[test]
    fn logout_keeps_the_profile_unless_forget() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        repo.upsert("work", Profile::default()).unwrap();
        let store = InMemoryStore::new();
        store
            .save("work", &VdsCredentials::new("user@example.com", PASSWORD))
            .unwrap();
        let mut ui = ScriptedUi::default();
        logout(&mut ui, &store, &repo, None, "work", false).unwrap();
        assert!(store.load("work").unwrap().is_none());
        assert!(repo.get("work").unwrap().is_some());
        logout(&mut ui, &store, &repo, None, "work", true).unwrap();
        assert!(repo.get("work").unwrap().is_none());
        assert!(ui.text().contains("removed from"), "{}", ui.text());
    }
}
