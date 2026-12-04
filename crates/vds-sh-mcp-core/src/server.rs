//! Обработчик MCP-сервера `rmcp` без привязки к транспорту.
//!
//! Набор инструментов строится из таблицы операций, поэтому `ServerHandler` реализован
//! вручную, без макросов `#[tool]`. Транспорт подключает бинарник:
//! `VdsServer::new(...)?.serve(stdio())`.
//!
//! Вызов инструмента: `jq` и `save_to` забираются и проверяются до запроса (ошибка в них не
//! должна появиться после записи), затем собирается и выполняется вызов кабинета, ответ
//! проходит [`crate::response::render`]. Пароль профиля и cookie сессий вырезаются из
//! ответа и из текстов ошибок.

use std::path::PathBuf;
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;
use vds_sh_api::spec::{AccessLevel, find, find_legacy, toolsets};

use crate::ServerOptions;
use crate::api_request::{self, Target};
use crate::api_search;
use crate::clients::ToolClients;
use crate::error::ToolError;
use crate::files::FilePolicy;
use crate::jq::{JqFilter, take_jq};
use crate::redact::REDACTED;
use crate::registry::{BIN, SAVE_TO_ARG, ToolKind, ToolRegistry, access_name};
use crate::request::{PreparedCall, build_call};
use crate::response::{NextPage, Output, PAGE_PARAM, failure, render, success};

/// Имя сервера в `initialize`.
pub const SERVER_NAME: &str = "vds-sh-mcp";

/// MCP-сервер кабинета vds.sh. Дёшево клонируется.
#[derive(Debug, Clone)]
pub struct VdsServer {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    clients: ToolClients,
    options: ServerOptions,
    files: FilePolicy,
    registry: ToolRegistry,
    instructions: String,
}

impl VdsServer {
    /// Создаёт сервер. Ошибка — неизвестный набор инструментов в `options.toolsets`.
    pub fn new(
        clients: ToolClients,
        options: ServerOptions,
        files: FilePolicy,
    ) -> Result<Self, String> {
        let registry = ToolRegistry::new(&options)?;
        let instructions = server_instructions(&options, &registry, &files);
        Ok(Self {
            inner: Arc::new(Inner {
                clients,
                options,
                files,
                registry,
                instructions,
            }),
        })
    }

    pub fn registry(&self) -> &ToolRegistry {
        &self.inner.registry
    }

    pub fn instructions(&self) -> &str {
        &self.inner.instructions
    }

    /// Вызов инструмента без транспорта. Ошибки возвращаются как `isError: true`;
    /// `Err` — только для неизвестного инструмента (ошибка протокола).
    ///
    /// Прежние имена инструментов (`vm-restart`) и имена функций панели (`vm.restart`)
    /// принимаются, если инструмент с новым именем зарегистрирован: так продолжают работать
    /// сохранённые сценарии агентов.
    pub async fn call(&self, name: &str, args: JsonObject) -> Result<CallToolResult, ErrorData> {
        let registry = &self.inner.registry;
        let tool = registry.get(name).or_else(|| {
            find(name)
                .or_else(|| find_legacy(name))
                .and_then(|op| registry.get(op.tool_name))
        });
        let Some(tool) = tool else {
            return match registry.unavailable_reason(name) {
                Some(reason) => Ok(failure(&ToolError::new(reason))),
                None => Err(ErrorData::invalid_params(
                    format!("unknown tool `{name}`: it is not registered on this server"),
                    None,
                )),
            };
        };
        let result = match tool.kind {
            ToolKind::ApiSearch => api_search::search(&args, registry),
            ToolKind::Operation(_) | ToolKind::ApiRequest => {
                self.call_cabinet(tool.kind, args).await
            }
        };
        Ok(match result {
            Ok(text) => success(text),
            Err(err) => {
                tracing::debug!(tool = name, error = %err, "инструмент завершился ошибкой");
                failure(&err)
            }
        })
    }

    /// Инструмент, который обращается к кабинету: операция или `api_request`.
    async fn call_cabinet(
        &self,
        kind: ToolKind,
        mut args: JsonObject,
    ) -> Result<String, ToolError> {
        let inner = &self.inner;
        let jq = take_jq(&mut args)?;
        let save_to = self.take_save_to(&mut args, jq.as_ref())?;
        let mut hint = None;
        let raw = match kind {
            ToolKind::Operation(op) => match build_call(op, &args)? {
                PreparedCall::Billmgr(call) => inner.clients.billmgr_call(&call).await,
                PreparedCall::Vm {
                    elid,
                    method,
                    path,
                    query,
                    body,
                } => {
                    inner
                        .clients
                        .vm_call(&elid, method, &path, &query, body.as_ref())
                        .await
                }
            },
            ToolKind::ApiRequest => {
                let parsed = api_request::parse(&args, inner.options.max_access)?;
                hint = api_request::tool_hint(&parsed);
                match parsed.target {
                    // Функция уже в query: запрос уходит как есть.
                    Target::Billmgr { method, query } => {
                        inner.clients.billmgr_path("/billmgr", &query, method).await
                    }
                    Target::Vm {
                        elid,
                        method,
                        path,
                        query,
                        body,
                    } => {
                        inner
                            .clients
                            .vm_call(&elid, method, &path, &query, body.as_ref())
                            .await
                    }
                }
            }
            ToolKind::ApiSearch => {
                return Err(ToolError::new("`api_search` does not call the cabinet"));
            }
        };
        let secrets = inner.clients.secrets();
        let value = raw.map_err(|err| ToolError::new(secrets.scrubbed(&err)))?;
        let next_page = match kind {
            ToolKind::Operation(op) if op.param(PAGE_PARAM).is_some() => NextPage::Argument,
            ToolKind::Operation(op) => NextPage::ViaApiRequest { func: op.func },
            _ => NextPage::ApiRequestQuery,
        };
        let output = Output {
            jq,
            next_page,
            save_to,
            max_bytes: inner.options.max_response_bytes,
        };
        let mut text = render(value, &secrets, &output, &inner.options.jq)
            .await
            .map_err(|err| ToolError::new(secrets.scrubbed(err.message())))?;
        if let Some(hint) = hint {
            text.push_str("\n\n");
            text.push_str(&hint);
        }
        // Защита в глубину: известные значения не уходят агенту, даже если их отразил фильтр.
        Ok(secrets.scrubbed(&text))
    }

    /// Забирает и проверяет `save_to` до запроса: путь внутри разрешённых каталогов, файла
    /// ещё нет. С `jq` не сочетается.
    fn take_save_to(
        &self,
        args: &mut JsonObject,
        jq: Option<&JqFilter>,
    ) -> Result<Option<PathBuf>, ToolError> {
        let path = match args.remove(SAVE_TO_ARG) {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::String(path)) => path,
            Some(_) => {
                return Err(ToolError::new(
                    "argument `save_to` must be a string with a file path",
                ));
            }
        };
        if jq.is_some() {
            return Err(ToolError::new(
                "`jq` cannot be combined with `save_to`: save the whole response or filter it",
            ));
        }
        self.inner
            .files
            .check_write(&path)
            .map(Some)
            .map_err(|err| ToolError::new(format!("argument `save_to`: {err}")))
    }
}

impl ServerHandler for VdsServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")).with_title("vds.sh"),
            )
            .with_instructions(self.inner.instructions.clone())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.inner.registry.tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        self.call(&request.name, args).await.map(Into::into)
    }

    fn get_tool(&self, _name: &str) -> Option<Tool> {
        // Аргументы проверяют `build_call` и `api_request::parse` с понятными агенту
        // сообщениями; проверку схемы на стороне rmcp не включаем.
        None
    }
}

/// Инструкции сервера для агента (поле `instructions` в `initialize`).
pub fn server_instructions(
    options: &ServerOptions,
    registry: &ToolRegistry,
    files: &FilePolicy,
) -> String {
    let access = match options.max_access {
        AccessLevel::Read => format!(
            "This server is read-only: only tools that read data are available. Power \
             operations, top-ups and orders need `write` access, and deleting a server or \
             reinstalling its OS needs `destructive` access: only the user can allow it, in \
             `{BIN} ui`. If a task needs them, ask the user instead of looking for workarounds."
        ),
        AccessLevel::Write => format!(
            "This server can read data, restart and shut down machines, top up the balance and \
             order servers, but not delete servers or reinstall the OS: that needs \
             `destructive` access, which only the user can allow in `{BIN} ui`. Power actions \
             and payments take effect immediately: confirm them with the user when they were \
             not explicitly requested."
        ),
        AccessLevel::Destructive => "This server can read and change data, delete servers and \
             reinstall the OS. Deleting and reinstalling are irreversible and destroy data: \
             confirm with the user before calling them unless they explicitly asked for it."
            .to_owned(),
    };
    let enabled = registry.enabled_toolsets();
    let toolsets = if enabled.len() == toolsets().len() {
        String::new()
    } else {
        format!(
            " Only these toolsets are enabled: {}; tools of other toolsets are not registered.",
            enabled.join(", ")
        )
    };
    format!(
        "vds.sh MCP server ({level} access). The vds.sh cabinet has two parts, both covered by \
         this server: the billing panel (BILLmanager: servers as services, payments, orders) and \
         the VM panel it links to (power, rescue mode, OS reinstall, events, metrics). Every \
         tool calls one panel function and returns its JSON response. This server works with \
         one cabinet account: the profile `{profile}`.{toolsets}\n\
         \n\
         - Access: {access}\n\
         - Identifiers: billing tools take `elid`, the billing server id from `list_servers`. \
         VM panel tools take `elid` too (it opens the panel session, which is reopened \
         automatically when it expires) and `uuid`, the machine id from `list_vms`.\n\
         - Confirmation: `delete_server` and `reinstall_vm` require `confirm: true`; without \
         it nothing is executed. Ask the user before confirming.\n\
         - Pagination: billing lists are paged. When there are more pages, the response is \
         wrapped as `{{\"result\": <response>, \"pagination\": {{\"page\", \"page_size\", \"total\", \
         \"pages\", \"next_page\", \"pass_as\"}}}}`: call the same tool again with the \
         argument named by `pass_as` (`{PAGE_PARAM}`, or `query.{PAGE_PARAM}` for `api_request`) \
         set to `next_page`. A tool without that argument says in `how` to read the next page \
         with `api_request`.\n\
         - Filtering: operation tools and `api_request` accept an optional `jq` argument, a jq \
         filter (jaq dialect) applied to the JSON response, for example \
         `[.doc.elem[] | {{id: .id.\"$\", name: .name.\"$\"}}]`. Use it to keep large responses \
         small. Pagination stays outside the filter. Credentials are redacted before the \
         filter runs; the size limit ({max} bytes) applies to the filtered result. Several \
         outputs are returned as a JSON array, no output as `[]`. Filters cannot read the \
         environment, files or other inputs. A broken filter is reported before the request \
         is sent; a filter that fails at runtime (after the request succeeded) returns an \
         error that says so: do not repeat a request that changed data just to fix the filter.\n\
         - Large responses are rejected with an error; narrow the request, read it page by \
         page, select less with `jq`, or save it to a file with `save_to`.\n\
         - Local files: `save_to` writes the JSON response to a new local file instead of \
         returning it (absolute path, or relative to the server's working directory) inside \
         the allowed directories: {roots}. Existing files are never overwritten. Other paths \
         are rejected; the user can allow more directories for the profile in `{BIN} ui`.\n\
         - Finding operations: `api_search` searches all operations by words in English or \
         Russian, including tools not registered here, and tells what enables them. \
         `api_request` calls any function of the billing panel (`/billmgr` with `func` in \
         `query`) or any path of the VM panel (`/virtual_machines…` with `elid`) within the \
         server's access level; toolsets do not limit it. Prefer the dedicated tool when it is \
         registered: it validates the arguments.\n\
         - Renamed tools: tool names were changed to snake_case in version 0.3 (`vm-restart` \
         is now `restart_vm`, `vds` is `list_servers`); old names still work in calls, but \
         use the new ones.\n\
         - Credentials: the cabinet login and password are kept in the system keychain and \
         are never available to tools. Never ask the user to paste them into the \
         conversation. If the cabinet rejects the login or no credentials are stored, ask the \
         user to run `{BIN} auth login --profile {profile}`. Values that look like \
         credentials (root, VNC and panel passwords, session ids, cookies) are replaced with \
         \"{REDACTED}\" in every response, including errors, and a note says when that \
         happened; passwords of servers are shown to the user in the cabinet itself.",
        level = access_name(options.max_access),
        profile = options.profile,
        max = options.max_response_bytes,
        roots = files.describe_roots(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ToolRegistry;

    #[test]
    fn instructions_describe_access_and_toolsets() {
        let files = FilePolicy::new(&[]).unwrap();
        for level in [
            AccessLevel::Read,
            AccessLevel::Write,
            AccessLevel::Destructive,
        ] {
            let options = ServerOptions {
                max_access: level,
                ..ServerOptions::default()
            };
            let registry = ToolRegistry::new(&options).unwrap();
            let text = server_instructions(&options, &registry, &files);
            assert!(
                text.contains(&format!("({} access)", level.as_str())),
                "{text}"
            );
            assert!(text.contains("api_search"));
            assert!(text.contains("p_num"));
            assert!(text.contains("auth login --profile default"));
            assert!(!text.contains("Only these toolsets"));
        }
        let options = ServerOptions {
            toolsets: Some(vec!["billing".into()]),
            ..ServerOptions::default()
        };
        let registry = ToolRegistry::new(&options).unwrap();
        let text = server_instructions(&options, &registry, &files);
        assert!(
            text.contains("Only these toolsets are enabled: billing"),
            "{text}"
        );
    }
}
