//! `vds-sh-mcp serve` — MCP-сервер по stdio.
//!
//! stdout занят протоколом MCP, всё остальное (логи, ошибки запуска) — только в stderr.
//! Параметр один — профиль. Учётные данные берутся из системного хранилища по профилю,
//! остальное — настройки профиля, которые меняет `vds-sh-mcp ui`. Права на macOS действуют,
//! только если их одобрил владелец ([`mcp_kit::approval`]). Сборка сервера ([`Setup`]) общая
//! со `call` и `ui`, проверка настроек ([`check_config`]) — с `ui`.
//!
//! Учётные данные при старте не проверяются: вход происходит при первом вызове инструмента.
//! Вызов без учётных данных возвращает `isError` с подсказкой про `vds-sh-mcp auth login`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use clap::Args;
use mcp_kit::approval::{self, ApprovalState, ApprovalStore};
use mcp_kit::settings::{Limits, ProfileConfig};
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use tracing_subscriber::EnvFilter;
use vds_sh_api::client::BillmgrClient;
use vds_sh_api::credentials::{CredentialStore, KeyringStore};
use vds_sh_api::spec::{AccessLevel, BILLMGR_BASE_URL, VM_BASE_URL};
use vds_sh_api::vm::VmClient;
use vds_sh_mcp_core::jq::FILTER_INPUT_LIMIT;
use vds_sh_mcp_core::{FilePolicy, JqRunner, ServerOptions, ToolClients, ToolRegistry, VdsServer};

use crate::cli::jq_worker;
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, Profile, ProfileRepo};

/// Переменная с фильтром логов; действует, если он не задан в настройках.
pub const LOG_ENV: &str = "VDS_SH_MCP_LOG";
/// Фильтр логов, если его не задают ни настройки, ни [`LOG_ENV`], ни `RUST_LOG`.
pub const DEFAULT_LOG_LEVEL: &str = "warn";

#[derive(Debug, Args)]
#[command(after_help = "\
The server takes the cabinet login and password of the profile from the system keychain \
(store them with `vds-sh-mcp auth login` or `vds-sh-mcp connect`) and the settings of the \
profile from profiles.toml. The settings are changed only in `vds-sh-mcp ui` and take effect \
after the MCP client restarts; `vds-sh-mcp auth status` shows them.

Access: a new profile is read-only. The access level and the extra directories for local files \
are protected: on macOS they take effect only after the owner approved them on this Mac (`ui` \
asks for Touch ID or the macOS password). Without the approval the server runs read-only and \
says so in stderr. Tools above the access level are not registered; `api_request` refuses \
requests above it.

Toolsets: without a choice in the profile all toolsets are enabled (see `vds-sh-mcp toolsets`).

Credentials: fields that look like credentials (passwords, session ids, cookies) are replaced \
with \"[redacted]\" in every tool response.

Local files: `save_to` must point inside the server's working directory (unless it is the \
filesystem root or the home directory), the system temp directory, or an extra directory of \
the profile.

Logs go to stderr (stdout carries the MCP protocol). The filter comes from the settings, \
otherwise from VDS_SH_MCP_LOG, otherwise from RUST_LOG, otherwise it is `warn`.")]
pub struct ServeArgs {
    /// Profile with the credentials and the settings of the server [default: default].
    #[arg(long)]
    pub profile: Option<String>,
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    let profile = args.profile.as_deref().unwrap_or(DEFAULT_PROFILE);
    let setup = Setup::start(profile)?;
    tracing::info!(
        profile,
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        roots = %setup.files.describe_roots(),
        "запуск MCP-сервера vds.sh"
    );
    let running = setup
        .server()?
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

/// Фильтр логов: из настроек, иначе [`LOG_ENV`], иначе `RUST_LOG`, иначе
/// [`DEFAULT_LOG_LEVEL`].
fn log_filter(level: Option<&str>) -> anyhow::Result<EnvFilter> {
    match level {
        Some(level) => {
            EnvFilter::try_new(level).map_err(|err| anyhow!("invalid `log_level` `{level}`: {err}"))
        }
        None => Ok(EnvFilter::try_from_env(LOG_ENV)
            .or_else(|_| EnvFilter::try_from_default_env())
            .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_LEVEL))),
    }
}

/// Логи — только в stderr: stdout занят протоколом MCP. `level` — фильтр из настроек.
pub fn init_logging(level: Option<&str>) -> anyhow::Result<()> {
    // Повторная инициализация (тесты) не ошибка: остаётся первый подписчик.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(log_filter(level)?)
        .try_init();
    Ok(())
}

/// Проверяет настройки профиля так же, как запуск сервера: без учётных данных, сети и
/// одобрения. Возвращает настройки ядра (без jq и профиля).
pub fn check_config(config: &ProfileConfig) -> anyhow::Result<ServerOptions> {
    config.validate().map_err(|err| anyhow!(err))?;
    if !config.tools_file.is_empty() {
        bail!(
            "custom tools files are not supported by {EXE_STEM}: remove them; use `api_request` \
             for panel functions without a tool"
        );
    }
    if config.dynamic_toolsets {
        bail!(
            "toolsets on demand are not supported by {EXE_STEM}: it has few tools, choose the \
             toolsets instead"
        );
    }
    log_filter(config.limits.log_level.as_deref())?;
    let access = config.access.canonicalized()?;
    FilePolicy::new(&access.allow_path).map_err(|err| anyhow!(err))?;
    let options = ServerOptions {
        max_access: api_level(config.access.level),
        toolsets: (!config.toolsets.is_empty()).then(|| config.toolsets.clone()),
        max_response_bytes: config.limits.response_bytes(),
        ..ServerOptions::default()
    };
    ToolRegistry::new(&options).map_err(|err| anyhow!(err))?;
    Ok(options)
}

/// Всё, из чего собирается сервер профиля: настройки ядра, политика файлов, адреса панелей,
/// пределы и хранилище учётных данных. Общая сборка для `serve`, `call` и `ui`.
pub struct Setup {
    pub profile: String,
    pub options: ServerOptions,
    pub files: FilePolicy,
    pub billmgr_url: String,
    pub vm_url: String,
    pub limits: Limits,
    pub store: Arc<dyn CredentialStore>,
    /// Предупреждения для stderr: права профиля урезаны до одобренных (macOS).
    pub warnings: Vec<String>,
}

impl Setup {
    /// Начало `serve` и `call`: настройки профиля, логи по ним, сборка сервера и
    /// предупреждения в stderr.
    pub fn start(profile: &str) -> anyhow::Result<Self> {
        let repo = ProfileRepo::open_default();
        let settings = repo.settings(profile)?;
        init_logging(settings.log_level.as_deref()).with_context(|| settings_error(profile))?;
        let approvals = approval::platform_store(EXE_STEM);
        let setup = Self::load(
            profile,
            &settings,
            Arc::new(KeyringStore),
            approvals.as_deref(),
        )?;
        for warning in &setup.warnings {
            eprintln!("{EXE_STEM}: {warning}");
        }
        Ok(setup)
    }

    /// Собирает сервер профиля `profile` с настройками `settings`: одобренные права — из
    /// `approvals` (`None` — платформа без одобрения), учётные данные — из `store` (читаются
    /// при первом вызове инструмента).
    pub fn load(
        profile: &str,
        settings: &Profile,
        store: Arc<dyn CredentialStore>,
        approvals: Option<&dyn ApprovalStore>,
    ) -> anyhow::Result<Self> {
        let invalid = || settings_error(profile);
        let mut config = settings.config();
        let verified =
            approval::verify(approvals, profile, &config.access).with_context(invalid)?;
        let warnings = verified.warning(EXE_STEM, profile).into_iter().collect();
        // Дальше действуют только одобренные права.
        config.access = verified.effective;
        let files = FilePolicy::with_defaults(&config.access.allow_path)
            .map_err(|err| anyhow!(err))
            .with_context(invalid)?;
        let mut options = check_config(&config).with_context(invalid)?;
        options.profile = profile.to_owned();
        // Фильтры `jq` запускает та же версия бинарника, что и сервер.
        options.jq = jq_runner(std::env::current_exe().ok().as_deref());
        Ok(Self {
            profile: profile.to_owned(),
            options,
            files,
            billmgr_url: BILLMGR_BASE_URL.to_owned(),
            vm_url: VM_BASE_URL.to_owned(),
            limits: config.limits,
            store,
            warnings,
        })
    }

    /// Сервер MCP с этими настройками.
    pub fn server(self) -> anyhow::Result<VdsServer> {
        let timeout = Duration::from_secs(self.limits.timeout_secs());
        // Ответ панели читается до предела фильтра: `jq` нужен JSON целиком, а предел ответа
        // агенту действует на результат (`max_response_bytes`).
        let billmgr = BillmgrClient::with_timeout(
            self.billmgr_url.parse().context("billing panel URL")?,
            self.store,
            self.profile,
            FILTER_INPUT_LIMIT,
            timeout,
        )?;
        let vm = VmClient::with_timeout(
            self.vm_url.parse().context("VM panel URL")?,
            FILTER_INPUT_LIMIT,
            timeout,
        )?;
        let clients = ToolClients::new(Arc::new(billmgr), Arc::new(vm));
        VdsServer::new(clients, self.options, self.files).map_err(|err| anyhow!(err))
    }
}

/// Фильтры `jq` — в дочернем процессе `vds-sh-mcp jq-worker`; без пути к бинарнику — в
/// потоке этого процесса.
pub fn jq_runner(exe: Option<&Path>) -> JqRunner {
    match exe {
        Some(exe) => JqRunner::subprocess(exe, [jq_worker::SUBCOMMAND]),
        None => JqRunner::in_process(),
    }
}

/// Что делать, если сервер не запускается из-за настроек профиля.
fn settings_error(profile: &str) -> String {
    format!(
        "the server cannot start with the settings of profile `{profile}`; check them in \
         `{EXE_STEM} ui`"
    )
}

/// Уровень доступа ядра по уровню из `mcp-kit`.
pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

/// Состояние одобрения прав для `auth status`.
pub fn approval_text(state: &ApprovalState) -> String {
    match state {
        ApprovalState::NotRequired => "not used on this platform".to_owned(),
        ApprovalState::ReadOnly => "not needed (read-only)".to_owned(),
        ApprovalState::Approved => "approved on this Mac".to_owned(),
        ApprovalState::Missing => "not approved on this Mac: running read-only".to_owned(),
        ApprovalState::Exceeds { approved } => {
            format!("only `{}` is approved on this Mac", approved.summary())
        }
        ApprovalState::Unavailable(reason) => format!("cannot read the keychain: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use mcp_kit::ProfileAccess;
    use vds_sh_api::credentials::InMemoryStore;

    use super::*;

    #[test]
    fn check_config_rejects_what_the_server_does_not_support() {
        let ok = Profile::default().config();
        assert_eq!(check_config(&ok).unwrap().max_access, AccessLevel::Read);

        let mut config = ok.clone();
        config.toolsets = vec!["nope".into()];
        assert!(
            check_config(&config)
                .unwrap_err()
                .to_string()
                .contains("nope")
        );

        let mut config = ok.clone();
        config.tools_file = vec![std::env::temp_dir().join("tools.toml")];
        let err = check_config(&config).unwrap_err().to_string();
        assert!(err.contains("custom tools"), "{err}");

        let mut config = ok.clone();
        config.dynamic_toolsets = true;
        assert!(check_config(&config).is_err());

        let mut config = ok;
        config.limits.log_level = Some("[[[".into());
        assert!(check_config(&config).is_err());
    }

    #[test]
    fn load_applies_only_approved_access() {
        let settings = Profile {
            access: ProfileAccess::new(mcp_kit::AccessLevel::Destructive, Vec::new()),
            toolsets: vec!["billing".into()],
            ..Profile::default()
        };
        // Без хранилища одобрений (Linux, Windows) права действуют как записаны.
        let setup = Setup::load("work", &settings, Arc::new(InMemoryStore::new()), None).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Destructive);
        assert_eq!(setup.options.toolsets, Some(vec!["billing".to_owned()]));
        assert_eq!(setup.options.profile, "work");
        assert!(setup.warnings.is_empty());
        let server = setup.server().unwrap();
        assert!(server.registry().get("delete_server").is_none());
        assert!(server.registry().get("create_payment").is_some());
    }
}
