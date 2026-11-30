//! `vds-sh-mcp serve` — MCP-сервер по stdio.
//!
//! Модель прав соседних серверов: у `serve` нет флагов доступа вовсе. Права берутся
//! из профиля (`profiles.toml`) и урезаются до одобренных на macOS (mcp-kit); флагов,
//! расширяющих или сужающих доступ, нет — уровень меняется только в `vds-sh-mcp ui`.
//!
//! Учётные данные при старте не проверяются: вход происходит при первом вызове
//! инструмента. Вызов без учётных данных возвращает `isError` с подсказкой про
//! `vds-sh-mcp ui`. Клиентов два — billmgr и VM-панель; адреса обоих берутся из
//! снимка спецификации.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Context;
use clap::Args;
use mcp_kit::approval::{self, ApprovalState};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;
use vds_sh_api::client::{BillmgrClient, DEFAULT_MAX_RESPONSE_BYTES};
use vds_sh_api::credentials::{CredentialStore, KeyringStore};
use vds_sh_api::spec::{AccessLevel, Api};
use vds_sh_api::vm::VmClient;
use vds_sh_mcp_core::instructions::SERVER_INSTRUCTIONS;
use vds_sh_mcp_core::registry::{ToolClients, build_tools, run_operation};

use crate::profiles;

/// Имя бинарника: из него mcp-kit строит сервис хранилища одобрений (`*.access`).
pub(crate) const BIN_NAME: &str = "vds-sh-mcp";

/// Адрес биллинг-панели по умолчанию: используется в TUI для проверочного входа,
/// когда снимок ещё не загружен. Рабочие адреса сервер берёт из снимка.
pub(crate) const CABINET_BASE_URL: &str = "https://my.vds.sh";

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Profile with the credentials and access [default: default].
    #[arg(long, default_value = profiles::DEFAULT_PROFILE)]
    pub profile: String,
}

/// Адреса сущностей кабинета из снимка спецификации.
fn cabinet_bases() -> anyhow::Result<(String, String)> {
    let catalog = vds_sh_api::spec::load_catalog();
    Ok((
        catalog.base_of(Api::Billmgr).to_owned(),
        catalog.base_of(Api::Vm).to_owned(),
    ))
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    profiles::validate_profile_name(&args.profile)?;
    let stored = profiles::Profiles::load()?;
    let settings = stored.settings(&args.profile);

    // Права профиля, урезанные до одобренных (macOS). Запроса флагов нет: сервер
    // работает ровно с правами профиля.
    let approvals = approval::platform_store(BIN_NAME);
    let resolved = approval::resolve_with(
        approvals.as_deref(),
        &args.profile,
        &settings.access,
        &mcp_kit::AccessRequest::default(),
    )
    .map_err(|err| {
        anyhow::anyhow!(
            "{err}. The access of profile `{}` is changed with `vds-sh-mcp ui`",
            args.profile
        )
    })?;
    if !resolved.verified.is_effective()
        && !matches!(resolved.verified.state, ApprovalState::ReadOnly)
    {
        eprintln!(
            "vds-sh-mcp: the access of profile `{}` is not fully approved on this Mac: \
             running with the approved subset only; approve it in `vds-sh-mcp ui`",
            args.profile
        );
    }
    let level = api_level(resolved.access.level);
    let toolsets = settings.toolsets_for_registry();

    let (billmgr_base, vm_base) = cabinet_bases()?;
    let billmgr = BillmgrClient::new(
        billmgr_base.parse().context("billmgr base URL")?,
        Arc::new(KeyringStore) as Arc<dyn CredentialStore>,
        args.profile.clone(),
        DEFAULT_MAX_RESPONSE_BYTES,
    )?;
    let vm = VmClient::new(
        vm_base.parse().context("VM panel base URL")?,
        DEFAULT_MAX_RESPONSE_BYTES,
    )?;
    tracing::info!(
        profile = %args.profile,
        access = ?level,
        toolsets = ?toolsets,
        "starting the MCP server"
    );

    let server = VdsServer::new(
        ToolClients::new(Arc::new(billmgr), Arc::new(vm)),
        level,
        toolsets,
    );
    let running = server
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

/// Уровень ядра из уровня mcp-kit (в снимке есть ещё `internal`, в профиле — нет).
pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

/// MCP-сервер: инструменты из снимка с учётом прав, вызовы через клиентов кабинета.
pub struct VdsServer {
    clients: Arc<ToolClients>,
    /// Зарегистрированные инструменты: уровень и наборы применены при сборке.
    tools: Vec<Tool>,
    tool_names: HashSet<String>,
    /// Текст инструкций агенту из ядра.
    instructions: &'static str,
}

impl VdsServer {
    pub fn new(clients: ToolClients, level: AccessLevel, toolsets: Option<Vec<String>>) -> Self {
        let tools = build_tools(level, toolsets.as_deref());
        let tool_names = tools.iter().map(|tool| tool.name.to_string()).collect();
        Self {
            clients: Arc::new(clients),
            tools,
            tool_names,
            instructions: SERVER_INSTRUCTIONS,
        }
    }
}

impl ServerHandler for VdsServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new(BIN_NAME, env!("CARGO_PKG_VERSION")).with_title("vds.sh"),
            )
            .with_instructions(self.instructions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !self.tool_names.contains(request.name.as_ref()) {
            return Err(ErrorData::invalid_params(
                format!(
                    "unknown tool `{}`: it is not registered on this server",
                    request.name
                ),
                None,
            ));
        }
        let args = request.arguments.unwrap_or_default();
        let result = match run_operation(&self.clients, &request.name, &args).await {
            Ok(value) => CallToolResult::success(vec![ContentBlock::text(value_to_text(&value))]),
            Err(message) => {
                // Нет учётных данных — отдельная подсказка про TUI.
                if message.contains("no credentials are stored") {
                    CallToolResult::error(vec![ContentBlock::text(format!(
                        "{message}: run `vds-sh-mcp ui` to enter the cabinet login and password"
                    ))])
                } else {
                    CallToolResult::error(vec![ContentBlock::text(message)])
                }
            }
        };
        Ok(result.into())
    }

    fn get_tool(&self, _name: &str) -> Option<Tool> {
        // Аргументы проверяет `run_operation` с понятными агенту сообщениями;
        // проверку схемы на стороне rmcp не включаем.
        None
    }
}

/// JSON ответа одной строкой: агенту уходит компактный текст.
fn value_to_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_kit::AccessLevel as KitAccessLevel;
    use vds_sh_api::credentials::InMemoryStore;

    fn server_with(level: AccessLevel) -> VdsServer {
        let billmgr = BillmgrClient::new(
            "https://example.org".parse().unwrap(),
            Arc::new(InMemoryStore::new()) as Arc<dyn vds_sh_api::credentials::CredentialStore>,
            "default".to_owned(),
            DEFAULT_MAX_RESPONSE_BYTES,
        )
        .unwrap();
        let vm = VmClient::new(
            "https://example.org".parse().unwrap(),
            DEFAULT_MAX_RESPONSE_BYTES,
        )
        .unwrap();
        VdsServer::new(
            ToolClients::new(Arc::new(billmgr), Arc::new(vm)),
            level,
            None,
        )
    }

    #[tokio::test]
    async fn handshake_lists_read_tools() {
        let server = server_with(AccessLevel::Read);
        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();
        let tools = client.list_all_tools().await.unwrap();
        let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        assert!(names.contains(&"vds".to_owned()), "tools: {names:?}");
        assert!(names.contains(&"payment".to_owned()), "tools: {names:?}");
        assert!(names.contains(&"vm-list".to_owned()), "tools: {names:?}");
        assert!(
            !names.contains(&"vm-restart".to_owned()),
            "tools: {names:?}"
        );
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn call_without_credentials_suggests_ui() {
        let server = server_with(AccessLevel::Read);
        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();
        let result = client
            .call_tool(CallToolRequestParams::new("vds"))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = result.content[0].as_text().unwrap().text.clone();
        assert!(text.contains("vds-sh-mcp ui"), "text: {text}");
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn destructive_requires_confirm_at_level() {
        let server = server_with(api_level(KitAccessLevel::Destructive));
        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();
        let result = client
            .call_tool(
                CallToolRequestParams::new("vds-delete").with_arguments(
                    serde_json::json!({ "elid": "1" })
                        .as_object()
                        .cloned()
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = result.content[0].as_text().unwrap().text.clone();
        assert!(text.contains("confirm"), "text: {text}");
        assert!(text.contains("nothing was executed"), "text: {text}");
        drop(client);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn unknown_tool_is_protocol_error() {
        let server = server_with(AccessLevel::Read);
        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();
        let error = client
            .call_tool(CallToolRequestParams::new("no-such"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("unknown tool"), "error: {error}");
        drop(client);
        handle.await.unwrap();
    }
}
