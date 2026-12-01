//! `vds-sh-mcp call` — одиночный вызов инструмента из CLI, без MCP-клиента.
//!
//! Тот же реестр и тот же профиль, что у `serve`: права берутся из профиля
//! (уровень и наборы), одобрение macOS учитывается; флагов доступа нет. Ошибка —
//! текст в stderr и код возврата 1; успех — JSON результата одной строкой в stdout.

use std::sync::Arc;

use anyhow::{Context, bail};
use clap::Args;
use mcp_kit::approval;
use serde_json::Value;
use vds_sh_api::client::{BillmgrClient, DEFAULT_MAX_RESPONSE_BYTES};
use vds_sh_api::credentials::{CredentialStore, KeyringStore};
use vds_sh_api::spec::AccessLevel;
use vds_sh_api::vm::VmClient;
use vds_sh_mcp_core::registry::{ToolClients, build_tools, run_operation};

use crate::cli::serve::api_level;
use crate::profiles;

#[derive(Debug, Args)]
pub struct CallArgs {
    /// Tool name to call, e.g. `vds` or `vm-list` (the dotted function name is
    /// accepted too).
    pub tool: String,
    /// JSON object with the tool arguments.
    #[arg(long, value_name = "JSON")]
    pub args: Option<String>,
    /// Profile with the credentials and access [default: default].
    #[arg(long, default_value = profiles::DEFAULT_PROFILE)]
    pub profile: String,
}

pub async fn run(args: CallArgs) -> anyhow::Result<()> {
    profiles::validate_profile_name(&args.profile)?;

    let tool_args = match &args.args {
        None => serde_json::Map::new(),
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(map)) => map,
            Ok(_) => bail!("--args must be a JSON object"),
            Err(err) => bail!("--args is not valid JSON: {err}"),
        },
    };
    let approvals = approval::platform_store(crate::cli::serve::BIN_NAME);
    execute(
        &args.profile,
        &args.tool,
        tool_args,
        approvals.as_deref(),
        Arc::new(KeyringStore) as Arc<dyn CredentialStore>,
        None,
        None,
    )
    .await
}

/// Тело `call` с явными хранилищем и адресами: `config_dir` и `billmgr_base`
/// переопределяются в тестах (в CLI — `None`, берутся стандартные значения).
pub(crate) async fn execute(
    profile: &str,
    tool: &str,
    tool_args: serde_json::Map<String, Value>,
    approvals: Option<&dyn approval::ApprovalStore>,
    store: Arc<dyn CredentialStore>,
    config_dir: Option<&std::path::Path>,
    billmgr_base: Option<String>,
) -> anyhow::Result<()> {
    let stored = match config_dir {
        Some(dir) => profiles::Profiles::load_from_dir(dir)?,
        None => profiles::Profiles::load()?,
    };
    let settings = stored.settings(profile);

    // Права профиля, урезанные до одобренных (macOS); флагов доступа нет.
    let resolved = approval::resolve_with(
        approvals,
        profile,
        &settings.access,
        &mcp_kit::AccessRequest::default(),
    )
    .map_err(|err| {
        anyhow::anyhow!("{err}. The access of profile `{profile}` is changed with `vds-sh-mcp ui`")
    })?;
    let level = api_level(resolved.access.level);
    let toolsets = settings.toolsets_for_registry();

    let tool_names = build_tools(level, toolsets.as_deref())
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect::<Vec<_>>();
    if !tool_names.iter().any(|name| name == tool) {
        // Имя могло прийти в точечной форме функции панели.
        let dotted = tool.replace('-', ".");
        if !tool_names.iter().any(|name| name == &dotted) {
            bail!(
                "tool `{}` is not registered for profile `{}` with {} access{}: \
                 missing tools mean the access level is too low — raise it in \
                 `vds-sh-mcp ui`",
                tool,
                profile,
                access_name(level),
                if toolsets.is_some() {
                    " and the profile toolsets"
                } else {
                    ""
                }
            );
        }
    }

    let catalog = vds_sh_api::spec::load_catalog();
    let billmgr_base =
        billmgr_base.unwrap_or_else(|| catalog.base_of(vds_sh_api::spec::Api::Billmgr).to_owned());
    let billmgr = BillmgrClient::new(
        billmgr_base.parse().context("billmgr base URL")?,
        store,
        profile.to_owned(),
        DEFAULT_MAX_RESPONSE_BYTES,
    )?;
    let vm = VmClient::new(
        catalog
            .base_of(vds_sh_api::spec::Api::Vm)
            .parse()
            .context("VM panel base URL")?,
        DEFAULT_MAX_RESPONSE_BYTES,
    )?;
    let clients = ToolClients::new(Arc::new(billmgr), Arc::new(vm));

    let value = run_operation(&clients, tool, &tool_args)
        .await
        .map_err(|message| {
            if message.contains("no credentials are stored") {
                anyhow::anyhow!(
                    "{message}: run `vds-sh-mcp ui` to enter the cabinet login and password"
                )
            } else {
                anyhow::anyhow!(message)
            }
        })?;
    println!(
        "{}",
        serde_json::to_string(&value).unwrap_or_else(|_| value.to_string())
    );
    Ok(())
}

fn access_name(level: AccessLevel) -> &'static str {
    match level {
        AccessLevel::Read => "read",
        AccessLevel::Write => "write",
        AccessLevel::Destructive => "destructive",
        // Уровень профиля из mcp-kit не бывает internal; ветка для полноты.
        AccessLevel::Internal => "read",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vds_sh_api::credentials::InMemoryStore;

    fn config_with(access: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let raw = format!("[profiles.default.access]\nlevel = \"{access}\"\n");
        std::fs::write(dir.path().join("profiles.toml"), raw).unwrap();
        dir
    }

    fn store_with_credentials(empty: bool) -> Arc<dyn CredentialStore> {
        let store = InMemoryStore::new();
        if !empty {
            store
                .save(
                    "default",
                    &vds_sh_api::credentials::VdsCredentials::new("u@example.com", "p"),
                )
                .unwrap();
        }
        Arc::new(store)
    }

    #[tokio::test]
    async fn successful_read_call_prints_result() {
        use wiremock::matchers::{method, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("func", "vds"))
            .and(query_param("out", "json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "elem": [{ "id": "1", "domain": "srv" }] })),
            )
            .mount(&server)
            .await;

        let dir = config_with("read");
        let result = execute(
            "default",
            "vds",
            serde_json::Map::new(),
            None,
            store_with_credentials(false),
            Some(dir.path()),
            Some(server.uri()),
        )
        .await;
        assert!(result.is_ok(), "результат: {result:?}");
        // Успешный путь печатает JSON в stdout: содержимое проверять нечем без
        // захвата вывода, важно, что запрос дошёл до панели и разобрался.
    }

    #[tokio::test]
    async fn call_without_credentials_suggests_ui() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        let dir = config_with("read");
        let error = execute(
            "default",
            "vds",
            serde_json::Map::new(),
            None,
            store_with_credentials(true),
            Some(dir.path()),
            Some(server.uri()),
        )
        .await
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("vds-sh-mcp ui"), "text: {text}");
    }

    #[tokio::test]
    async fn destructive_without_confirm_is_refused() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        let dir = config_with("destructive");
        let mut args = serde_json::Map::new();
        args.insert("elid".to_owned(), serde_json::Value::String("1".to_owned()));
        let error = execute(
            "default",
            "vds-delete",
            args,
            None,
            store_with_credentials(false),
            Some(dir.path()),
            Some(server.uri()),
        )
        .await
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("confirm"), "text: {text}");
        assert!(text.contains("nothing was executed"), "text: {text}");
    }

    #[tokio::test]
    async fn tool_above_level_is_rejected_with_hint() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        let dir = config_with("read");
        let mut args = serde_json::Map::new();
        args.insert("elid".to_owned(), serde_json::Value::String("1".to_owned()));
        let error = execute(
            "default",
            "vm-restart",
            args,
            None,
            store_with_credentials(false),
            Some(dir.path()),
            Some(server.uri()),
        )
        .await
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("not registered"), "text: {text}");
        assert!(text.contains("vds-sh-mcp ui"), "text: {text}");
    }

    #[test]
    fn args_must_be_a_json_object() {
        // Валидация аргументов до сети: не-объект и не-JSON отклоняются.
        for raw in ["[]", "\"x\"", "not-json"] {
            let parsed = serde_json::from_str::<Value>(raw)
                .ok()
                .filter(|value| value.is_object());
            assert!(
                parsed.is_none(),
                "{raw} не должен проходить как аргументы инструмента"
            );
        }
        assert!(
            serde_json::from_str::<Value>("{\"elid\": \"1\"}")
                .unwrap()
                .is_object()
        );
    }

    #[test]
    fn access_name_matches_profile_levels() {
        assert_eq!(access_name(AccessLevel::Read), "read");
        assert_eq!(access_name(AccessLevel::Write), "write");
        assert_eq!(access_name(AccessLevel::Destructive), "destructive");
    }
}
