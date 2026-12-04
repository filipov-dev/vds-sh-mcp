//! Реестр MCP-инструментов: какие инструменты регистрируются при заданных
//! [`ServerOptions`].
//!
//! Инструмент операции регистрируется, если её уровень не выше уровня профиля и её набор
//! включён. `api_search` и `api_request` регистрируются всегда: поиск только читает таблицу
//! операций, а `api_request` сам проверяет уровень каждого запроса ([`crate::routes`]).
//! Вызов незарегистрированного, но известного инструмента (выше уровня, вне наборов,
//! прежнее имя) объясняет агенту, что его включает ([`ToolRegistry::unavailable_reason`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Value, json};
use vds_sh_api::spec::{AccessLevel, Api, OperationDef, find, find_legacy, operations, toolsets};

use crate::ServerOptions;
use crate::api_request::{API_REQUEST_TOOL, api_request_tool};
use crate::api_search::api_search_tool;
use crate::jq::add_jq_argument;
use crate::request::CONFIRM_ARG;

/// Имя бинарника для подсказок агенту.
pub const BIN: &str = "vds-sh-mcp";

/// Аргумент «сохранить ответ в файл».
pub const SAVE_TO_ARG: &str = "save_to";

/// Что делает инструмент.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Operation(&'static OperationDef),
    ApiRequest,
    ApiSearch,
}

/// Зарегистрированный инструмент.
#[derive(Debug, Clone)]
pub struct RegisteredTool {
    pub tool: Tool,
    pub kind: ToolKind,
}

/// Инструменты сервера.
#[derive(Debug, Clone)]
pub struct ToolRegistry {
    tools: Vec<RegisteredTool>,
    max_access: AccessLevel,
    toolsets: BTreeSet<&'static str>,
}

/// Имя уровня для агента.
pub fn access_name(access: AccessLevel) -> &'static str {
    access.as_str()
}

/// Что сказать агенту про уровень, которого не хватает.
pub fn access_hint(access: AccessLevel) -> String {
    format!(
        "allow `{}` access for the server's profile in `{BIN} ui` (on macOS the owner approves it \
         with Touch ID or the macOS password) and restart the MCP client",
        access_name(access)
    )
}

impl ToolRegistry {
    /// Реестр по настройкам. Неизвестный набор — ошибка: опечатка в профиле.
    pub fn new(options: &ServerOptions) -> Result<Self, String> {
        let toolsets = selected_toolsets(options.toolsets.as_deref())?;
        let mut tools: Vec<RegisteredTool> = operations()
            .iter()
            .filter(|op| options.max_access.allows(op.access) && toolsets.contains(op.toolset))
            .map(|op| RegisteredTool {
                tool: operation_tool(op),
                kind: ToolKind::Operation(op),
            })
            .collect();
        tools.push(RegisteredTool {
            tool: api_search_tool(),
            kind: ToolKind::ApiSearch,
        });
        tools.push(RegisteredTool {
            tool: api_request_tool(options.max_access),
            kind: ToolKind::ApiRequest,
        });
        Ok(Self {
            tools,
            max_access: options.max_access,
            toolsets,
        })
    }

    pub fn get(&self, name: &str) -> Option<&RegisteredTool> {
        self.tools.iter().find(|tool| tool.tool.name == name)
    }

    pub fn tools(&self) -> Vec<Tool> {
        self.tools.iter().map(|tool| tool.tool.clone()).collect()
    }

    pub fn max_access(&self) -> AccessLevel {
        self.max_access
    }

    pub fn toolset_enabled(&self, slug: &str) -> bool {
        self.toolsets.contains(slug)
    }

    /// Включённые наборы.
    pub fn enabled_toolsets(&self) -> Vec<&'static str> {
        toolsets()
            .iter()
            .map(|toolset| toolset.slug)
            .filter(|slug| self.toolsets.contains(slug))
            .collect()
    }

    /// Почему известный инструмент не зарегистрирован; `None` — инструмента нет вовсе.
    pub fn unavailable_reason(&self, name: &str) -> Option<String> {
        if let Some(op) = find_legacy(name).filter(|op| op.tool_name != name)
            && find(name).is_none()
        {
            let state = if self.get(op.tool_name).is_some() {
                "call it under the new name"
            } else {
                "it is not registered on this server either; see `api_search`"
            };
            return Some(format!(
                "tool `{name}` was renamed to `{}`: {state}",
                op.tool_name
            ));
        }
        let op = find(name)?;
        if op.tool_name != name {
            return Some(format!(
                "`{name}` is the panel function of tool `{}`; call the tool by that name",
                op.tool_name
            ));
        }
        let mut needs = Vec::new();
        if !self.max_access.allows(op.access) {
            needs.push(format!("`{}` access", access_name(op.access)));
        }
        if !self.toolset_enabled(op.toolset) {
            needs.push(format!("toolset `{}`", op.toolset));
        }
        let hint = if self.max_access.allows(op.access) {
            format!(
                "call the same panel function with `{API_REQUEST_TOOL}`, or ask the user to \
                 enable the toolset in `{BIN} ui`"
            )
        } else {
            format!(
                "if the change is intended, ask the user to {}",
                access_hint(op.access)
            )
        };
        Some(format!(
            "tool `{name}` is not registered on this server: it needs {}; {hint}",
            needs.join(" and ")
        ))
    }
}

/// Включённые наборы: `None`, пустой список или `all` — все.
fn selected_toolsets(selected: Option<&[String]>) -> Result<BTreeSet<&'static str>, String> {
    let all: BTreeSet<&'static str> = toolsets().iter().map(|toolset| toolset.slug).collect();
    let Some(selected) = selected.filter(|selected| !selected.is_empty()) else {
        return Ok(all);
    };
    if selected.iter().any(|slug| slug == "all") {
        return Ok(all);
    }
    selected
        .iter()
        .map(|slug| {
            all.iter()
                .copied()
                .find(|known| known == slug)
                .ok_or_else(|| {
                    format!(
                        "unknown toolset `{slug}`; available toolsets: {}",
                        all.iter().copied().collect::<Vec<_>>().join(", ")
                    )
                })
        })
        .collect()
}

/// Добавляет аргумент `save_to` в схему.
pub fn add_save_to_argument(schema: &mut JsonObject) {
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.insert(
            SAVE_TO_ARG.to_owned(),
            json!({
                "type": "string",
                "description": "Save the JSON response to this new local file instead of \
                    returning it (see server instructions). Cannot be combined with `jq`."
            }),
        );
    }
}

/// Инструмент операции: схема из параметров функции, `confirm` для опасных, `jq` и
/// `save_to`; описание с уровнем доступа.
pub fn operation_tool(op: &'static OperationDef) -> Tool {
    let mut properties = JsonObject::new();
    let mut required = Vec::new();
    for param in op.params {
        properties.insert(
            param.name.to_owned(),
            json!({"type": "string", "description": param.description}),
        );
        if param.required {
            required.push(Value::String(param.name.to_owned()));
        }
    }
    if op.confirm {
        properties.insert(
            CONFIRM_ARG.to_owned(),
            json!({
                "type": "boolean",
                "description": "Set to true to confirm this irreversible operation. Without it \
                    nothing is executed."
            }),
        );
        required.push(Value::String(CONFIRM_ARG.to_owned()));
    }
    let mut schema = JsonObject::new();
    schema.insert("type".into(), json!("object"));
    schema.insert("properties".into(), Value::Object(properties));
    schema.insert("required".into(), Value::Array(required));
    schema.insert("additionalProperties".into(), json!(false));
    add_jq_argument(&mut schema);
    add_save_to_argument(&mut schema);

    let mut description = format!("{}\n\n", op.summary.trim());
    if !op.description.trim().is_empty() {
        description.push_str(op.description.trim());
        description.push_str("\n\n");
    }
    description.push_str(match op.access {
        AccessLevel::Read => "Access: read-only.",
        AccessLevel::Write => "Access: write (creates or changes data).",
        AccessLevel::Destructive => "Access: destructive (makes irreversible changes).",
    });
    if op.confirm {
        description.push_str(" Requires `confirm: true` in the arguments.");
    }
    match op.api {
        Api::Billmgr => description.push_str(&format!(
            " Billing panel function `{}` ({} /billmgr).",
            op.func, op.method
        )),
        Api::Vm => description.push_str(&format!(
            " VM panel: {} {}; pass `elid` (the billing server id from `list_servers`) to open \
             its session.",
            op.method, op.path
        )),
    }

    let mut tool = Tool::new(op.tool_name, description, Arc::new(schema));
    tool.title = Some(op.summary.trim().to_owned());
    let mut annotations = ToolAnnotations::with_title(op.summary.trim());
    annotations.read_only_hint = Some(op.access == AccessLevel::Read);
    annotations.destructive_hint = Some(op.access == AccessLevel::Destructive);
    annotations.open_world_hint = Some(true);
    tool.annotations = Some(annotations);
    tool
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry(max_access: AccessLevel, toolsets: Option<&[&str]>) -> ToolRegistry {
        ToolRegistry::new(&ServerOptions {
            max_access,
            toolsets: toolsets.map(|list| list.iter().map(|s| (*s).to_owned()).collect()),
            ..ServerOptions::default()
        })
        .unwrap()
    }

    fn names(registry: &ToolRegistry) -> Vec<String> {
        registry
            .tools()
            .iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    #[test]
    fn levels_filter_operations() {
        let read = names(&registry(AccessLevel::Read, None));
        for name in [
            "list_servers",
            "list_vms",
            "list_payments",
            "api_search",
            "api_request",
        ] {
            assert!(read.contains(&name.to_owned()), "{name}: {read:?}");
        }
        for name in ["restart_vm", "delete_server", "reinstall_vm"] {
            assert!(!read.contains(&name.to_owned()), "{name}");
        }
        let write = names(&registry(AccessLevel::Write, None));
        assert!(write.contains(&"restart_vm".to_owned()));
        assert!(write.contains(&"create_payment".to_owned()));
        assert!(!write.contains(&"reinstall_vm".to_owned()));
        let all = registry(AccessLevel::Destructive, None);
        assert_eq!(all.tools().len(), operations().len() + 2);
        for tool in all.tools() {
            let annotations = tool.annotations.as_ref().unwrap();
            if let Some(op) = find(&tool.name) {
                assert_eq!(
                    annotations.read_only_hint,
                    Some(op.access == AccessLevel::Read)
                );
                assert_eq!(
                    annotations.destructive_hint,
                    Some(op.access == AccessLevel::Destructive)
                );
                let required = tool.input_schema["required"].as_array().unwrap();
                assert_eq!(required.iter().any(|v| v == "confirm"), op.confirm);
                assert!(tool.input_schema["properties"].get("jq").is_some());
                assert!(tool.input_schema["properties"].get("save_to").is_some());
            }
        }
    }

    #[test]
    fn toolsets_filter_operations_only() {
        let billing = registry(AccessLevel::Read, Some(&["billing"]));
        assert_eq!(
            names(&billing),
            ["list_payments", "api_search", "api_request"]
        );
        assert_eq!(billing.enabled_toolsets(), ["billing"]);
        assert_eq!(
            registry(AccessLevel::Read, Some(&["all"])).enabled_toolsets(),
            ["servers", "billing", "orders"]
        );
        let err = ToolRegistry::new(&ServerOptions {
            toolsets: Some(vec!["nope".into()]),
            ..ServerOptions::default()
        })
        .unwrap_err();
        assert!(err.contains("servers"), "{err}");
    }

    #[test]
    fn unavailable_tools_are_explained() {
        let registry = registry(AccessLevel::Read, Some(&["billing"]));
        let reason = registry.unavailable_reason("restart_vm").unwrap();
        assert!(reason.contains("`write` access"), "{reason}");
        assert!(reason.contains("toolset `servers`"), "{reason}");
        let reason = registry.unavailable_reason("list_servers").unwrap();
        assert!(reason.contains("api_request"), "{reason}");
        let reason = registry.unavailable_reason("vm-restart").unwrap();
        assert!(reason.contains("renamed to `restart_vm`"), "{reason}");
        let reason = registry.unavailable_reason("payment").unwrap();
        assert!(reason.contains("list_payments"), "{reason}");
        assert!(registry.unavailable_reason("no_such_tool").is_none());
    }
}
