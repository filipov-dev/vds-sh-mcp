//! Реестр MCP-инструментов сервера.
//!
//! Строится из операций снимка ([`vds_sh_api::generated::operations`]) с учётом уровня
//! доступа профиля и включённых наборов: инструменты выше уровня и вне наборов не
//! регистрируются, поэтому не видны в `tools/list` и не вызываются.
//!
//! Кабинет — две сущности, и операции диспетчируются по `api` функции:
//! - billmgr — [`FuncCall`] через [`BillmgrClient`] (сессия с автовходом);
//! - vm — [`VmClient`]: сессия панели открывается по ссылке-токену, которую выдаёт
//!   billmgr (`func=gotoserver&elid=...`); параметр `elid` vm-функций уходит на
//!   открытие сессии и в сам запрос не попадает.
//!
//! Имя инструмента — имя функции с точкой, заменённой на дефис ([`tool_name`]):
//! точки в именах MCP-инструментов не допускаются. При вызове принимаются оба
//! написания.
//!
//! Граница безопасности `run_operation`: обязательные параметры и `confirm`
//! проверяются до запроса; у destructive-операций с `confirm` запрос не отправляется,
//! пока в аргументах нет `confirm: true` — это проверяется здесь, а не на стороне
//! панели.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};
use vds_sh_api::client::{BillmgrClient, FuncCall, HttpMethod};
use vds_sh_api::error::BillmgrError;
use vds_sh_api::generated::operations;
use vds_sh_api::spec::{AccessLevel, Api, FuncDef, OperationSpec, ParamLocation};
use vds_sh_api::vm::{VmClient, VmError, VmMethod};

use crate::api_request::{API_REQUEST_TOOL, api_request_tool};

/// Имя инструмента для функции кабинета: точка заменяется на дефис.
pub fn tool_name(func: &str) -> String {
    func.replace('.', "-")
}

/// Набор инструментов, доступных при заданном уровне и списках наборов.
///
/// `toolsets = None` — все наборы; пустой список — ни одного. Запасной выход
/// [`API_REQUEST_TOOL`] регистрируется всегда с уровнем сервера, независимо от
/// наборов и фильтра уровней: свой доступ он не проверяет.
pub fn build_tools(level: AccessLevel, toolsets: Option<&[String]>) -> Vec<Tool> {
    let allowed: Option<BTreeSet<&str>> =
        toolsets.map(|names| names.iter().map(String::as_str).collect());
    let mut tools: Vec<Tool> = operations()
        .into_iter()
        .filter(|(operation, _)| level.allows(operation.access))
        .filter(|(operation, _)| {
            allowed
                .as_ref()
                .is_none_or(|allowed| operation_included(operation, allowed))
        })
        .map(|(operation, func)| operation_tool(&operation, &func))
        .collect();
    tools.push(api_request_tool(level));
    tools
}

fn operation_included(operation: &OperationSpec, allowed: &BTreeSet<&str>) -> bool {
    operation
        .toolset
        .as_deref()
        .is_some_and(|toolset| allowed.contains(toolset))
}

/// Инструмент операции: схема из параметров функции плюс `confirm` для опасных,
/// описание для агента с уровнем доступа.
fn operation_tool(operation: &OperationSpec, func: &FuncDef) -> Tool {
    let mut properties = JsonObject::new();
    let mut required = Vec::new();
    for param in &func.params {
        properties.insert(
            param.name.clone(),
            json!({
                "type": "string",
                "description": param.description,
            }),
        );
        if param.required {
            required.push(Value::String(param.name.clone()));
        }
    }
    if operation.confirm {
        properties.insert(
            "confirm".to_owned(),
            json!({
                "type": "boolean",
                "description": "Set to true to confirm this irreversible operation. \
                                Without it nothing is executed.",
            }),
        );
        required.push(Value::String("confirm".to_owned()));
    }
    let mut schema = JsonObject::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert("required".to_owned(), Value::Array(required));

    let mut description = String::new();
    if !operation.summary.is_empty() {
        description.push_str(operation.summary.trim());
        description.push_str("\n\n");
    }
    if !func.description.is_empty() {
        description.push_str(func.description.trim());
        description.push_str("\n\n");
    }
    description.push_str("Access: ");
    description.push_str(match operation.access {
        AccessLevel::Read => "read-only.",
        AccessLevel::Write => "write (creates or changes data).",
        // В операциях, попавших в инструменты, Internal не встречается: генератор
        // исключает его, а вызов идёт по таблице операций.
        AccessLevel::Destructive | AccessLevel::Internal => {
            "destructive (makes irreversible changes)."
        }
    });
    if operation.confirm {
        description.push_str(" Requires `confirm: true` in the arguments.");
    }
    if func.api == Api::Vm {
        description.push_str(
            " Runs in the VM panel; pass `elid` (the billing server id) to open its session.",
        );
    }

    let summary = operation.summary.trim();
    let mut tool = Tool::new(tool_name(&func.name), description, Arc::new(schema));
    if !summary.is_empty() {
        tool.title = Some(summary.to_owned());
    }
    tool.annotations = Some(annotations(summary, operation.access));
    tool
}

/// Аннотации по уровню доступа: как у соседних серверов — чтение только для чтения,
/// запись меняет данные, destructive меняет необратимо.
fn annotations(summary: &str, access: AccessLevel) -> ToolAnnotations {
    let mut annotations = if summary.is_empty() {
        ToolAnnotations::new()
    } else {
        ToolAnnotations::with_title(summary)
    };
    annotations.read_only_hint = Some(access == AccessLevel::Read);
    annotations.destructive_hint = Some(access == AccessLevel::Destructive);
    annotations
}

/// Находит операцию с функцией по имени инструмента или имени функции.
fn find(func_or_tool: &str) -> Option<(OperationSpec, Arc<FuncDef>)> {
    operations()
        .into_iter()
        .find(|(_, func)| func.name == func_or_tool || tool_name(&func.name) == func_or_tool)
}

/// Подготовленный вызов: в какую сущность и с какими параметрами.
#[derive(Debug, Clone)]
pub enum PreparedCall {
    /// Функция billmgr: `func` с параметрами (GET — query, POST — форма).
    Billmgr(FuncCall),
    /// Функция VM-панели: путь с подставленными `path`-параметрами, query для GET
    /// и JSON-тело для POST. `elid` извлечён отдельно: он нужен для открытия
    /// сессии панели и в запрос не уходит.
    Vm {
        elid: String,
        method: VmMethod,
        path: String,
        query: Vec<(String, String)>,
        body: Option<Value>,
    },
}

/// Собирает вызов из аргументов инструмента.
///
/// Обязательные параметры отсутствуют → понятная ошибка агенту; `confirm` в запрос
/// кабинета не уходит — он проверяется отдельно.
pub fn build_call(func_or_tool: &str, args: &Map<String, Value>) -> Result<PreparedCall, String> {
    let (operation, func) =
        find(func_or_tool).ok_or_else(|| format!("unknown tool `{func_or_tool}`"))?;

    if operation.confirm {
        let confirmed = args.get("confirm").and_then(Value::as_bool);
        if confirmed != Some(true) {
            return Err(format!(
                "operation `{}` requires `confirm: true` in the arguments: nothing was executed",
                tool_name(&func.name)
            ));
        }
    }

    let mut params = Vec::new();
    for param in &func.params {
        let value = match args.get(&param.name) {
            Some(Value::Null) | None => {
                if param.required {
                    return Err(format!(
                        "parameter `{}` is required for `{}`",
                        param.name,
                        tool_name(&func.name)
                    ));
                }
                continue;
            }
            Some(value) => value,
        };
        params.push((param.name.clone(), value_to_param(value)));
    }

    match func.api {
        Api::Billmgr => {
            let method = http_method(&func.method, func_or_tool)?;
            Ok(PreparedCall::Billmgr(FuncCall {
                func: func.name.clone(),
                method,
                params,
            }))
        }
        Api::Vm => {
            let method = vm_method(&func.method, func_or_tool)?;
            let mut elid = String::new();
            let mut path = func.path.clone();
            let mut query = Vec::new();
            let mut body = Map::new();
            for (name, value) in params {
                let location = func
                    .param(&name)
                    .map(|param| param.location)
                    // Параметр из аргументов есть в схеме функции всегда.
                    .expect("параметр аргумента описан в функции");
                match location {
                    ParamLocation::Path => {
                        if value.contains(['/', '?', '#']) {
                            return Err(format!(
                                "parameter `{name}` goes into the request path and must not contain `/`, `?` or `#`"
                            ));
                        }
                        path = path.replace(&format!("{{{name}}}"), &value);
                    }
                    ParamLocation::Query => {
                        if name == "elid" {
                            // Идентификатор услуги биллинга: только для сессии панели.
                            elid = value;
                        } else {
                            query.push((name, value));
                        }
                    }
                    ParamLocation::Body => {
                        body.insert(name, Value::String(value));
                    }
                    ParamLocation::Form => {
                        // У функций vm форм нет: форма — только у billmgr.
                        return Err(format!(
                            "function `{}` does not accept form parameters",
                            tool_name(&func.name)
                        ));
                    }
                }
            }
            if path.contains('{') {
                return Err(format!(
                    "missing a required path parameter for `{}`",
                    tool_name(&func.name)
                ));
            }
            if elid.is_empty() {
                return Err(format!(
                    "parameter `elid` is required for `{}`: it opens the VM panel session",
                    tool_name(&func.name)
                ));
            }
            let body = (!body.is_empty()).then_some(Value::Object(body));
            Ok(PreparedCall::Vm {
                elid,
                method,
                path,
                query,
                body,
            })
        }
    }
}

fn http_method(method: &str, func: &str) -> Result<HttpMethod, String> {
    match method {
        "GET" => Ok(HttpMethod::Get),
        "POST" => Ok(HttpMethod::Post),
        other => Err(format!("function `{func}`: unsupported method {other}")),
    }
}

fn vm_method(method: &str, func: &str) -> Result<VmMethod, String> {
    match method {
        "GET" => Ok(VmMethod::Get),
        "POST" => Ok(VmMethod::Post),
        "DELETE" => Ok(VmMethod::Delete),
        other => Err(format!("function `{func}`: unsupported method {other}")),
    }
}

pub(crate) fn value_to_param(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(true) => "1".to_owned(),
        Value::Bool(false) => "0".to_owned(),
        // Остальные типы агенту передавать нечего: схемы инструментов описаны
        // строками, но на всякий случай сериализуем явно.
        other => other.to_string(),
    }
}

/// Оба клиента кабинета и открытые сессии VM-панели.
///
/// Реестр сам открывает сессию VM-панели при первом вызове `vm.*`-инструмента
/// (по `elid` через billmgr) и один раз переоткрывает её при потере.
pub struct ToolClients {
    pub billmgr: Arc<BillmgrClient>,
    pub vm: Arc<VmClient>,
    /// Элиды, для которых сессия VM-панели уже открыта.
    vm_sessions: std::sync::Mutex<HashSet<String>>,
}

impl ToolClients {
    pub fn new(billmgr: Arc<BillmgrClient>, vm: Arc<VmClient>) -> Self {
        Self {
            billmgr,
            vm,
            vm_sessions: std::sync::Mutex::new(HashSet::new()),
        }
    }

    /// Открывает сессию VM-панели для услуги, если она ещё не открыта.
    async fn ensure_vm_session(&self, elid: &str) -> Result<(), String> {
        let already = self
            .vm_sessions
            .lock()
            .map(|sessions| sessions.contains(elid))
            .map_err(|_| "the VM session registry is poisoned".to_owned())?;
        if already {
            return Ok(());
        }
        let call = FuncCall::get("gotoserver")
            .with_param("elid", elid)
            .with_param("newwindow", "yes");
        let token_url = self
            .billmgr
            .redirect_url(&call)
            .await
            .map_err(|error| error.to_string())?;
        self.vm
            .open_session(&token_url)
            .await
            .map_err(|error| error.to_string())?;
        if let Ok(mut sessions) = self.vm_sessions.lock() {
            sessions.insert(elid.to_owned());
        }
        Ok(())
    }

    fn invalidate_vm_session(&self, elid: &str) {
        if let Ok(mut sessions) = self.vm_sessions.lock() {
            sessions.remove(elid);
        }
    }

    /// Выполняет вызов VM-панели: открывает сессию по `elid`, при потере сессии
    /// один раз переоткрывает её и повторяет запрос. Используется и реестром
    /// операций, и запасным выходом `api_request`.
    pub(crate) async fn vm_call_with_session(
        &self,
        elid: &str,
        method: VmMethod,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value, String> {
        self.ensure_vm_session(elid).await?;
        match self.vm.call(method, path, query, body).await {
            // Сессия панели потерялась: переоткрываю один раз и повторяю.
            Err(VmError::SessionLost) => {
                self.invalidate_vm_session(elid);
                self.ensure_vm_session(elid).await?;
                self.vm
                    .call(method, path, query, body)
                    .await
                    .map_err(|error| error.to_string())
            }
            other => other.map_err(|error| error.to_string()),
        }
    }
}

/// Выполняет инструмент: подтверждение и обязательные параметры — до запроса,
/// затем вызов нужной сущности. Ошибки возвращаются текстом без секретов.
pub async fn run_operation(
    clients: &ToolClients,
    func_or_tool: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    // Запасной выход диспетчируется мимо таблицы операций: его путь и аргументы
    // описаны в самом модуле.
    if func_or_tool == API_REQUEST_TOOL {
        return crate::api_request::run(clients, args).await;
    }
    let prepared = build_call(func_or_tool, args)?;
    match prepared {
        PreparedCall::Billmgr(call) => clients
            .billmgr
            .call(&call)
            .await
            .map_err(|error: BillmgrError| error.to_string()),
        PreparedCall::Vm {
            elid,
            method,
            path,
            query,
            body,
        } => {
            clients
                .vm_call_with_session(&elid, method, &path, &query, body.as_ref())
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use vds_sh_api::credentials::{CredentialStore, InMemoryStore, VdsCredentials};

    fn names(level: AccessLevel, toolsets: Option<&[String]>) -> Vec<String> {
        build_tools(level, toolsets)
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    #[test]
    fn read_level_registers_only_read_tools() {
        let tools = build_tools(AccessLevel::Read, None);
        let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        assert!(names.contains(&"vds".to_owned()), "tools: {names:?}");
        assert!(names.contains(&"vm-list".to_owned()), "tools: {names:?}");
        assert!(names.contains(&"payment".to_owned()), "tools: {names:?}");
        assert!(
            !names.contains(&"vm-restart".to_owned()),
            "tools: {names:?}"
        );
        assert!(
            !names.contains(&"vds-delete".to_owned()),
            "tools: {names:?}"
        );
        // auth и gotoserver — internal, в инструменты не попадают.
        assert!(!names.contains(&"auth".to_owned()), "tools: {names:?}");
        assert!(
            !names.contains(&"gotoserver".to_owned()),
            "tools: {names:?}"
        );
        // Запасной выход виден и на чтении, но помечен как меняющий данные.
        assert!(
            names.contains(&API_REQUEST_TOOL.to_owned()),
            "tools: {names:?}"
        );
    }

    /// `api_request` зарегистрирован на каждом уровне с `readOnlyHint: false`;
    /// описание называет обе панели.
    #[test]
    fn api_request_is_always_registered() {
        for level in [
            AccessLevel::Read,
            AccessLevel::Write,
            AccessLevel::Destructive,
        ] {
            let tool = build_tools(level, None)
                .into_iter()
                .find(|tool| tool.name == API_REQUEST_TOOL)
                .unwrap_or_else(|| panic!("api_request на уровне {level:?}"));
            let annotations = tool.annotations.as_ref().expect("annotations");
            assert_eq!(annotations.read_only_hint, Some(false));
            assert_eq!(
                annotations.destructive_hint,
                Some(level == AccessLevel::Destructive)
            );
            let description = tool.description.unwrap_or_default();
            assert!(description.contains("/billmgr"), "{description}");
            assert!(description.contains("/virtual_machines"), "{description}");
        }
    }

    #[test]
    fn write_level_opens_power_and_topup() {
        let tools = names(AccessLevel::Write, None);
        assert!(tools.contains(&"vm-restart".to_owned()), "tools: {tools:?}");
        assert!(
            tools.contains(&"vm-shutdown-acpi".to_owned()),
            "tools: {tools:?}"
        );
        assert!(tools.contains(&"vm-rescue".to_owned()), "tools: {tools:?}");
        assert!(
            tools.contains(&"payment-add".to_owned()),
            "tools: {tools:?}"
        );
        assert!(tools.contains(&"vds-order".to_owned()), "tools: {tools:?}");
        assert!(
            !tools.contains(&"vm-reinstall".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            !tools.contains(&"vds-delete".to_owned()),
            "tools: {tools:?}"
        );
    }

    #[test]
    fn destructive_level_opens_confirm_tools() {
        let tools = build_tools(AccessLevel::Destructive, None);
        let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        assert!(names.contains(&"vds-delete".to_owned()), "tools: {names:?}");
        assert!(
            names.contains(&"vm-reinstall".to_owned()),
            "tools: {names:?}"
        );
        for tool in &tools {
            let annotations = tool.annotations.as_ref().expect("annotations");
            if tool.name == "vds-delete" || tool.name == "vm-reinstall" {
                assert_eq!(annotations.read_only_hint, Some(false));
                assert_eq!(annotations.destructive_hint, Some(true));
                let required = tool
                    .input_schema
                    .get("required")
                    .and_then(Value::as_array)
                    .expect("required");
                assert!(
                    required.iter().any(|value| value == "confirm"),
                    "confirm not required for {}: {:?}",
                    tool.name,
                    tool.input_schema
                );
            }
        }
    }

    #[test]
    fn toolsets_filter() {
        let tools = names(AccessLevel::Read, Some(&["billing".to_owned()]));
        assert!(tools.contains(&"payment".to_owned()), "tools: {tools:?}");
        assert!(!tools.contains(&"vds".to_owned()), "tools: {tools:?}");
        assert!(!tools.contains(&"vm-list".to_owned()), "tools: {tools:?}");
        // Наборы запасной выход не ограничивают.
        assert!(
            tools.contains(&API_REQUEST_TOOL.to_owned()),
            "tools: {tools:?}"
        );
        let names = names(AccessLevel::Read, Some(&[]));
        assert_eq!(names, [API_REQUEST_TOOL.to_owned()]);
    }

    #[test]
    fn missing_required_param_is_reported() {
        // vds.delete требует elid; confirm при этом тоже обязателен — но проверка
        // confirm идёт первой.
        let error = build_call("vds-delete", &Map::new()).unwrap_err();
        assert!(error.contains("confirm"), "error: {error}");
        assert!(error.contains("nothing was executed"), "error: {error}");
    }

    #[test]
    fn unknown_tool_is_reported() {
        assert!(build_call("no-such-tool", &Map::new()).is_err());
    }

    #[test]
    fn build_call_maps_billmgr_params_and_method() {
        let mut args = Map::new();
        args.insert("elid".to_owned(), Value::String("42".to_owned()));
        args.insert("confirm".to_owned(), Value::Bool(true));
        let prepared = build_call("vds-delete", &args).unwrap();
        let PreparedCall::Billmgr(call) = prepared else {
            panic!("ожидали вызов billmgr");
        };
        assert_eq!(call.func, "vds.delete");
        assert!(matches!(call.method, HttpMethod::Post));
        assert!(
            call.params
                .iter()
                .any(|(name, value)| name == "elid" && value == "42"),
            "params: {:?}",
            call.params
        );
        // confirm в вызов панели не уходит.
        assert!(
            call.params.iter().all(|(name, _)| name != "confirm"),
            "params: {:?}",
            call.params
        );
    }

    #[test]
    fn build_call_substitutes_vm_path_and_extracts_elid() {
        let mut args = Map::new();
        args.insert("elid".to_owned(), Value::String("42".to_owned()));
        args.insert("uuid".to_owned(), Value::String("UUID1".to_owned()));
        args.insert("template".to_owned(), Value::String("ubuntu".to_owned()));
        args.insert("confirm".to_owned(), Value::Bool(true));
        let prepared = build_call("vm-reinstall", &args).unwrap();
        let PreparedCall::Vm {
            elid,
            method,
            path,
            query,
            body,
        } = prepared
        else {
            panic!("ожидали вызов vm");
        };
        assert_eq!(elid, "42");
        assert!(matches!(method, VmMethod::Post));
        assert_eq!(path, "/virtual_machines/UUID1/reinstall");
        // elid ушёл на сессию, в query не попал; template — в тело.
        assert!(query.is_empty(), "query: {query:?}");
        let body = body.expect("тело reinstall");
        assert_eq!(
            body.get("template"),
            Some(&Value::String("ubuntu".to_owned()))
        );
    }

    #[test]
    fn vm_without_elid_is_rejected() {
        let mut args = Map::new();
        args.insert("uuid".to_owned(), Value::String("UUID1".to_owned()));
        let error = build_call("vm-restart", &args).unwrap_err();
        assert!(error.contains("elid"), "error: {error}");
    }

    #[test]
    fn vm_path_value_with_slash_is_rejected() {
        let mut args = Map::new();
        args.insert("elid".to_owned(), Value::String("42".to_owned()));
        args.insert("uuid".to_owned(), Value::String("a/b?x".to_owned()));
        let error = build_call("vm-restart", &args).unwrap_err();
        assert!(error.contains("path"), "error: {error}");
    }

    /// Полная цепочка vm-вызова: billmgr отдаёт редирект на панель с токеном,
    /// сессия панели открывается, запрос без cookie получает 401, реестр
    /// переоткрывает сессию и повторяет — инструмент отвечает.
    #[tokio::test]
    async fn run_operation_opens_vm_session_and_retries_after_loss() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let billmgr = MockServer::start().await;
        let vm = MockServer::start().await;

        // gotoserver: 302 на панель с тестовым токеном.
        Mock::given(method("GET"))
            .and(query_param("func", "gotoserver"))
            .and(query_param("elid", "42"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/?token=TESTTOKEN", vm.uri())),
            )
            .mount(&billmgr)
            .await;

        // Открытие сессии по ссылке-токену: страница ставит cookie.
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200).append_header("Set-Cookie", "vm_session=SID1; Path=/"),
            )
            .mount(&vm)
            .await;

        // Запрос списка: без cookie — 401 (потеря сессии), с cookie — ответ.
        Mock::given(method("GET"))
            .and(path("/virtual_machines"))
            .respond_with(|req: &wiremock::Request| {
                let fresh = req
                    .headers
                    .get("cookie")
                    .and_then(|value| value.to_str().ok())
                    .map(|value| value.contains("SID1"))
                    .unwrap_or(false);
                if fresh {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({ "list": [{}] }))
                } else {
                    ResponseTemplate::new(401)
                }
            })
            .mount(&vm)
            .await;

        let store: Arc<dyn CredentialStore> = Arc::new(InMemoryStore::new());
        store
            .save("default", &VdsCredentials::new("u@example.com", "p"))
            .unwrap();
        let billmgr_client = BillmgrClient::new(
            billmgr.uri().parse().unwrap(),
            Arc::clone(&store),
            "default".to_owned(),
            1024 * 1024,
        )
        .unwrap();
        let vm_client = VmClient::new(vm.uri().parse().unwrap(), 1024 * 1024).unwrap();
        let clients = ToolClients::new(Arc::new(billmgr_client), Arc::new(vm_client));

        let mut args = Map::new();
        args.insert("elid".to_owned(), Value::String("42".to_owned()));
        let value = run_operation(&clients, "vm-list", &args).await.unwrap();
        assert_eq!(value["list"].as_array().unwrap().len(), 1, "{value}");
    }

    #[test]
    fn confirm_refuses_without_running_client() {
        let store: Arc<dyn CredentialStore> = Arc::new(InMemoryStore::new());
        store
            .save("default", &VdsCredentials::new("u@example.com", "p"))
            .unwrap();
        let client = BillmgrClient::new(
            "https://example.org".parse().unwrap(),
            Arc::clone(&store),
            "default".to_owned(),
            1024 * 1024,
        )
        .unwrap();
        let vm = VmClient::new("https://example.org".parse().unwrap(), 1024 * 1024).unwrap();
        let clients = ToolClients::new(Arc::new(client), Arc::new(vm));
        let mut args = Map::new();
        args.insert("elid".to_owned(), Value::String("1".to_owned()));
        let error = block_on(run_operation(&clients, "vds-delete", &args)).unwrap_err();
        assert!(error.contains("confirm"), "error: {error}");
    }

    /// Блокирующее ожидание одного async-вызова в тесте.
    fn block_on<F: std::future::Future<Output = Result<Value, String>>>(
        future: F,
    ) -> Result<Value, String> {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(future)
    }
}
