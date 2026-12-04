//! Инструмент `api_request`: запрос к любой функции панели в пределах уровня доступа.
//!
//! Для операций, которых нет в снимке спецификации. Границы безопасности те же, что у
//! остальных инструментов:
//!
//! - путь только относительный и только `/billmgr` (биллинг-панель) или с префиксом
//!   `/virtual_machines` (VM-панель); полные URL, `?`, `#` и `..` отклоняются, параметры
//!   передаются в `query`, поэтому запрос не уходит на другой хост — это не произвольный
//!   HTTP-прокси;
//! - заголовки задать нельзя: авторизация встроена, учётные данные, cookie и сессию не
//!   переопределить; внутренние функции (вход, открытие сессии VM-панели) недоступны;
//! - уровень каждого запроса определяется до отправки и не может быть выше уровня
//!   профиля; `confirm: true` нужен у любого запроса уровня destructive;
//! - путь VM-панели, имя функции billmgr и имена параметров проверяются по белому списку
//!   символов: разбор URL выбрасывает `\t\n\r` и превращает `\` в `/`, а BILLmanager
//!   раскодирует `%` повторно, и иначе уровень считался бы по одной строке, а в панель ушла
//!   бы другая;
//! - для путей VM-панели обязателен `elid`: он открывает сессию панели и в сам запрос не
//!   уходит.
//!
//! Уровень запроса. Известная функция или путь снимка — уровень операции. billmgr меняет
//! данные и GET-запросом, поэтому чтением бывает только известная функция чтения из снимка
//! без параметров отправки формы (`sok`, `snext`, `sback`, `clicked_button`); с ними —
//! не ниже записи. Неизвестная функция billmgr — запись. Неизвестные функции и пути с
//! удалением, приостановкой, отменой или переустановкой в имени — удаление. У VM-панели
//! неизвестный GET — чтение, POST — запись, DELETE — удаление.

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};
use vds_sh_api::client::HttpMethod;
use vds_sh_api::spec::{AccessLevel, Api, OperationDef, operations};
use vds_sh_api::vm::VmMethod;

use crate::error::ToolError;
use crate::jq::{JQ_ARG, add_jq_argument};
use crate::registry::{BIN, SAVE_TO_ARG, access_hint, access_name, add_save_to_argument};
use crate::request::{CONFIRM_ARG, check_confirm, value_to_param};

/// Имя инструмента.
pub const API_REQUEST_TOOL: &str = "api_request";

/// Путь биллинг-панели: клиент billmgr принимает только его.
const BILLMGR_PATH: &str = "/billmgr";

/// Префикс путей VM-панели.
const VM_PREFIX: &str = "/virtual_machines";

/// Функции, которые сервер вызывает сам: вход и открытие сессии VM-панели. Агенту они
/// недоступны: вход с другими учётными данными или ссылка с токеном сессии ему не нужны.
const INTERNAL_FUNCS: &[&str] = &["auth", "logon", "logout", "gotoserver"];

/// Слова в имени функции или пути, которые означают необратимое действие.
const DESTRUCTIVE_WORDS: &[&str] = &[
    "delete",
    "remove",
    "destroy",
    "erase",
    "wipe",
    "cancel",
    "suspend",
    "reinstall",
    "close",
];

/// Параметры billmgr, которые отправляют форму (сохраняют, переходят по шагам мастера,
/// нажимают кнопку): с ними запрос меняет данные.
const SUBMIT_PARAMS: &[&str] = &["sok", "snext", "sback", "clicked_button"];

/// Имя функции billmgr или параметра query: только латиница, цифры и `._-`. Пробелы,
/// управляющие символы и `%` отклоняются: BILLmanager раскодирует значения повторно
/// (`vds.dele%74e`), и уровень, посчитанный по сырой строке, разошёлся бы с вызванной
/// функцией.
fn check_name(kind: &str, name: &str) -> Result<(), ToolError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ToolError::new(format!(
            "{kind} `{}` may contain only ASCII letters, digits and `.`, `_`, `-` (no spaces, \
             control characters or percent-encoding)",
            name.escape_debug()
        )));
    }
    Ok(())
}

/// Допустимые аргументы; всё остальное отклоняется.
const ARGUMENTS: &[&str] = &[
    "method",
    "path",
    "elid",
    "query",
    "body",
    CONFIRM_ARG,
    JQ_ARG,
    SAVE_TO_ARG,
];

/// Описание инструмента. Аннотации — по уровню сервера: запрос выше него не выполняется.
pub fn api_request_tool(max_access: AccessLevel) -> Tool {
    let schema = json!({
        "type": "object",
        "properties": {
            "method": {
                "type": "string",
                "enum": ["GET", "POST", "DELETE"],
                "description": "HTTP method."
            },
            "path": {
                "type": "string",
                "description": "Relative panel path: `/billmgr` (the billing panel) or a path \
                    starting with `/virtual_machines` (the VM panel). Full URLs, `?`, `#` and \
                    `..` are rejected: pass parameters in `query`."
            },
            "elid": {
                "type": "string",
                "description": "Required for `/virtual_machines` paths: the billing server id \
                    used to open the VM panel session; it is not sent with the request itself. \
                    Not accepted for `/billmgr`."
            },
            "query": {
                "type": "object",
                "description": "Query parameters as name to string, number or boolean pairs. \
                    For `/billmgr` pass the panel function name as `func` (and `elid`, `p_num` \
                    and other parameters here); the JSON output format is added by the server.",
                "additionalProperties": {"type": ["string", "number", "boolean"]}
            },
            "body": {
                "type": "object",
                "description": "JSON request body for POST requests to `/virtual_machines` \
                    only; values are sent as strings."
            },
            "confirm": {
                "type": "boolean",
                "description": "Set to true for panel functions whose tool requires \
                    confirmation (deleting a server, reinstalling the OS)."
            }
        },
        "required": ["method", "path"],
        "additionalProperties": false
    });
    let mut schema = match schema {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    };
    add_jq_argument(&mut schema);
    add_save_to_argument(&mut schema);

    let description = format!(
        "Send a request to any function of the cabinet. Use it only when no dedicated tool \
         covers the operation (find one with `api_search` first): dedicated tools validate \
         arguments against the captured specification.\n\n\
         Only relative panel paths are accepted: `{BILLMGR_PATH}` (the billing panel; pass the \
         function name in `query` as `func`) or paths starting with `{VM_PREFIX}` (the VM panel; \
         they need `elid`, the billing server id, to open the session). Headers cannot be set: \
         authorization is built in from the system keychain and cannot be overridden, so this is \
         not an arbitrary HTTP proxy and other hosts are unreachable. Login and session \
         functions are not available.\n\n\
         Access: every request gets a level before it is sent. Functions and paths of the \
         specification have the level of their tool; form submit parameters (`sok`, `snext`, \
         `sback`, `clicked_button`) raise a billing function to write. An unknown billing \
         function is write; names with delete, suspend, cancel or reinstall are destructive. \
         In the VM panel an unknown GET is read-only, POST is write, DELETE is destructive. \
         Every destructive request needs `confirm: true`. Function names, parameter names \
         and path segments may contain only ASCII letters, digits and `.`, `_`, `-` (`~` in \
         paths). Requests above the server's access level (`{}`) are refused; toolsets do \
         not restrict this tool.",
        access_name(max_access)
    );
    let mut tool = Tool::new(API_REQUEST_TOOL, description, Arc::new(schema));
    tool.title = Some("Any cabinet function".to_owned());
    let mut annotations = ToolAnnotations::with_title("Any cabinet function");
    annotations.read_only_hint = Some(max_access == AccessLevel::Read);
    annotations.destructive_hint = Some(max_access == AccessLevel::Destructive);
    annotations.open_world_hint = Some(true);
    tool.annotations = Some(annotations);
    tool
}

/// Куда уходит запрос.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// `/billmgr` с query (в нём `func`).
    Billmgr {
        method: HttpMethod,
        query: Vec<(String, String)>,
    },
    /// Путь VM-панели.
    Vm {
        elid: String,
        method: VmMethod,
        path: String,
        query: Vec<(String, String)>,
        body: Option<Value>,
    },
}

/// Разобранный запрос с уровнем доступа.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedRequest {
    pub target: Target,
    pub access: AccessLevel,
    /// Операция снимка, которой соответствует запрос.
    pub operation: Option<&'static OperationDef>,
}

/// Разбирает аргументы (без `jq` и `save_to`), определяет уровень запроса и проверяет его
/// против `max_access` и подтверждение. Ошибки — до отправки запроса.
pub fn parse(
    args: &Map<String, Value>,
    max_access: AccessLevel,
) -> Result<ParsedRequest, ToolError> {
    reject_unknown(args)?;
    let method = parse_method(args.get("method"))?;
    let path = parse_path(args.get("path"))?;
    let query = parse_query(args.get("query"))?;
    let parsed = if path == BILLMGR_PATH {
        if present("elid", args).is_some() {
            return Err(ToolError::new(
                "argument `elid` is only for `/virtual_machines` paths: pass billing parameters \
                 in `query`",
            ));
        }
        if present("body", args).is_some() {
            return Err(ToolError::new(
                "`/billmgr` does not accept a JSON body: pass parameters in `query`",
            ));
        }
        let method = match method {
            VmMethod::Get => HttpMethod::Get,
            VmMethod::Post => HttpMethod::Post,
            VmMethod::Delete => {
                return Err(ToolError::new(
                    "DELETE is not supported for `/billmgr`; use GET or POST",
                ));
            }
        };
        let (access, operation) = billmgr_access(&query)?;
        // Ответ панели — всегда JSON: формат задаёт сервер.
        let mut query: Vec<(String, String)> = query
            .into_iter()
            .filter(|(name, _)| name != "out")
            .collect();
        query.push(("out".to_owned(), "json".to_owned()));
        ParsedRequest {
            target: Target::Billmgr { method, query },
            access,
            operation,
        }
    } else {
        let elid = parse_elid(args.get("elid"))?;
        if query.iter().any(|(name, _)| name == "elid") {
            return Err(ToolError::new(
                "`elid` opens the VM panel session and is not sent with the request: pass it as \
                 the `elid` argument",
            ));
        }
        let body = match present("body", args) {
            Some(_) if method != VmMethod::Post => {
                return Err(ToolError::new(
                    "only POST requests to `/virtual_machines` can have a body",
                ));
            }
            Some(body) => Some(parse_body(body)?),
            None => None,
        };
        let (access, operation) = vm_access(method, &path);
        ParsedRequest {
            target: Target::Vm {
                elid,
                method,
                path,
                query,
                body,
            },
            access,
            operation,
        }
    };
    if !max_access.allows(parsed.access) {
        return Err(ToolError::new(format!(
            "this request needs `{}` access, but the server allows only `{}`: nothing was sent. \
             If the change is intended, ask the user to {}",
            access_name(parsed.access),
            access_name(max_access),
            access_hint(parsed.access)
        )));
    }
    // Подтверждение нужно у операций снимка с `confirm` и у любого запроса уровня
    // destructive, даже если функции нет в снимке.
    if let Some(op) = parsed.operation.filter(|op| op.confirm) {
        check_confirm(op.tool_name, args)?;
    } else if parsed.access == AccessLevel::Destructive {
        check_confirm(API_REQUEST_TOOL, args)?;
    }
    Ok(parsed)
}

/// Уровень запроса к billmgr по функции из query (см. описание модуля).
/// billmgr меняет данные и GET-запросом, поэтому метод на уровень не влияет.
fn billmgr_access(
    query: &[(String, String)],
) -> Result<(AccessLevel, Option<&'static OperationDef>), ToolError> {
    let func = query
        .iter()
        .find(|(name, _)| name == "func")
        .map(|(_, value)| value.trim().to_ascii_lowercase())
        .filter(|func| !func.is_empty())
        .ok_or_else(|| {
            ToolError::new(
                "pass the billing panel function name in `query` as `func`, e.g. \
                 `{\"func\": \"vds\"}`",
            )
        })?;
    check_name("function name", &func)?;
    if INTERNAL_FUNCS.contains(&func.as_str()) {
        return Err(ToolError::new(format!(
            "function `{func}` is handled by the server itself (login and sessions) and is not \
             available through `{API_REQUEST_TOOL}`"
        )));
    }
    let submits = query
        .iter()
        .any(|(name, _)| SUBMIT_PARAMS.contains(&name.as_str()));
    let known = operations()
        .iter()
        .find(|op| op.api == Api::Billmgr && op.func == func);
    let access = match known {
        Some(op) if submits => op.access.max(AccessLevel::Write),
        Some(op) => op.access,
        None if has_destructive_word(&func) => AccessLevel::Destructive,
        None => AccessLevel::Write,
    };
    Ok((access, known))
}

/// Уровень запроса к VM-панели по методу и пути (см. описание модуля).
fn vm_access(method: VmMethod, path: &str) -> (AccessLevel, Option<&'static OperationDef>) {
    let method_name = match method {
        VmMethod::Get => "GET",
        VmMethod::Post => "POST",
        VmMethod::Delete => "DELETE",
    };
    let known = operations().iter().find(|op| {
        op.api == Api::Vm && op.method == method_name && matches_template(op.path, path)
    });
    let access = match (known, method) {
        (Some(op), _) => op.access,
        (None, VmMethod::Delete) => AccessLevel::Destructive,
        (None, _) if has_destructive_word(&path.to_ascii_lowercase()) => AccessLevel::Destructive,
        (None, VmMethod::Get) => AccessLevel::Read,
        (None, VmMethod::Post) => AccessLevel::Write,
    };
    (access, known)
}

fn has_destructive_word(text: &str) -> bool {
    DESTRUCTIVE_WORDS.iter().any(|word| text.contains(word))
}

/// Совпадает ли путь с шаблоном (`{uuid}` — любой непустой сегмент).
fn matches_template(template: &str, path: &str) -> bool {
    let template: Vec<&str> = template.trim_end_matches('/').split('/').collect();
    let path: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    template.len() == path.len()
        && template.iter().zip(&path).all(|(expected, actual)| {
            (expected.starts_with('{') && !actual.is_empty()) || expected == actual
        })
}

/// Значение аргумента, если он задан и не `null`.
fn present<'a>(name: &str, args: &'a Map<String, Value>) -> Option<&'a Value> {
    args.get(name).filter(|value| !value.is_null())
}

fn reject_unknown(args: &Map<String, Value>) -> Result<(), ToolError> {
    let unknown: Vec<String> = args
        .keys()
        .filter(|key| !ARGUMENTS.contains(&key.as_str()))
        .map(|key| format!("`{key}`"))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let allowed: Vec<String> = ARGUMENTS.iter().map(|name| format!("`{name}`")).collect();
    Err(ToolError::new(format!(
        "unknown argument(s) {}; allowed arguments: {} (headers cannot be set: authorization is \
         built in from the system keychain)",
        unknown.join(", "),
        allowed.join(", ")
    )))
}

fn parse_method(value: Option<&Value>) -> Result<VmMethod, ToolError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Err(ToolError::new("missing required argument(s): `method`"));
    };
    let method = value
        .as_str()
        .ok_or_else(|| ToolError::new("argument `method` must be a string"))?
        .trim()
        .to_ascii_uppercase();
    match method.as_str() {
        "GET" => Ok(VmMethod::Get),
        "POST" => Ok(VmMethod::Post),
        "DELETE" => Ok(VmMethod::Delete),
        other => Err(ToolError::new(format!(
            "argument `method` must be one of GET, POST, DELETE; got `{other}`"
        ))),
    }
}

/// Проверяет путь: только относительный, `/billmgr` или с префиксом VM-панели, без `?`,
/// `#`, `..` и `%`.
fn parse_path(value: Option<&Value>) -> Result<String, ToolError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Err(ToolError::new("missing required argument(s): `path`"));
    };
    let path = value
        .as_str()
        .ok_or_else(|| ToolError::new("argument `path` must be a string"))?
        .trim();
    if path.contains("://") || path.starts_with("//") {
        return Err(ToolError::new(
            "argument `path` must be a relative panel path like `/billmgr` or \
             `/virtual_machines`; full URLs are not accepted: the request always goes to the \
             cabinet",
        ));
    }
    if path.contains(['?', '#']) {
        return Err(ToolError::new(
            "argument `path` must not contain `?` or `#`; pass parameters in `query`",
        ));
    }
    if path.contains('%')
        || path
            .split('/')
            .any(|segment| segment == ".." || segment == ".")
    {
        return Err(ToolError::new(
            "argument `path` must not contain `..`, `.` segments or percent-encoding: only \
             paths inside the cabinet are allowed",
        ));
    }
    if path == BILLMGR_PATH {
        return Ok(path.to_owned());
    }
    if path.starts_with(VM_PREFIX) {
        vds_sh_api::vm::check_path(path)
            .map_err(|problem| ToolError::new(format!("argument `path`: {problem}")))?;
        return Ok(path.to_owned());
    }
    Err(ToolError::new(format!(
        "argument `path` must be `{BILLMGR_PATH}` (the billing panel) or start with \
         `{VM_PREFIX}` (the VM panel); got `{path}`"
    )))
}

fn parse_elid(value: Option<&Value>) -> Result<String, ToolError> {
    match value.filter(|value| !value.is_null()) {
        None => Err(ToolError::new(format!(
            "argument `elid` is required for `{VM_PREFIX}` paths: it opens the VM panel session"
        ))),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.trim().to_owned()),
        Some(value @ Value::Number(_)) => Ok(value_to_param(value)),
        Some(_) => Err(ToolError::new(
            "argument `elid` must be a string with the billing server id",
        )),
    }
}

/// Параметры query: пары имя → строка; значения — строка, число или булево.
fn parse_query(value: Option<&Value>) -> Result<Vec<(String, String)>, ToolError> {
    let map = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(ToolError::new(
                "argument `query` must be an object of parameter names to values",
            ));
        }
    };
    let mut query = Vec::new();
    for (key, value) in map {
        check_name("query parameter name", key)?;
        match value {
            Value::Null => {}
            Value::String(text) => query.push((key.clone(), text.clone())),
            Value::Number(number) => query.push((key.clone(), number.to_string())),
            Value::Bool(flag) => query.push((key.clone(), flag.to_string())),
            _ => {
                return Err(ToolError::new(format!(
                    "query parameter `{key}` must be a string, number or boolean"
                )));
            }
        }
    }
    Ok(query)
}

/// Тело запроса VM-панели: JSON-объект, значения уходят строками.
fn parse_body(value: &Value) -> Result<Value, ToolError> {
    let Value::Object(map) = value else {
        return Err(ToolError::new(
            "argument `body` must be an object of parameter names to values",
        ));
    };
    let body: Map<String, Value> = map
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| (key.clone(), Value::String(value_to_param(value))))
        .collect();
    Ok(Value::Object(body))
}

/// Подсказка, что запрос `api_request` можно заменить инструментом.
pub fn tool_hint(parsed: &ParsedRequest) -> Option<String> {
    parsed.operation.map(|op| {
        format!(
            "[This request matches tool `{}`; prefer it: it validates the arguments. See `{BIN}` \
             tool list or `api_search`.]",
            op.tool_name
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("не объект: {other}"),
        }
    }

    fn level(value: Value) -> Result<AccessLevel, String> {
        parse(&args(value), AccessLevel::Destructive)
            .map(|parsed| parsed.access)
            .map_err(|err| err.message().to_owned())
    }

    #[test]
    fn tool_schema_and_annotations() {
        for max in [
            AccessLevel::Read,
            AccessLevel::Write,
            AccessLevel::Destructive,
        ] {
            let tool = api_request_tool(max);
            let description = tool.description.clone().unwrap_or_default();
            assert!(description.contains("/billmgr"), "{description}");
            assert!(description.contains("/virtual_machines"), "{description}");
            assert!(description.contains("not an arbitrary HTTP proxy"));
            let annotations = tool.annotations.as_ref().unwrap();
            assert_eq!(annotations.read_only_hint, Some(max == AccessLevel::Read));
            assert_eq!(
                annotations.destructive_hint,
                Some(max == AccessLevel::Destructive)
            );
            for arg in ["method", "path", "elid", "query", "body", "jq", "save_to"] {
                assert!(tool.input_schema["properties"].get(arg).is_some(), "{arg}");
            }
        }
    }

    #[test]
    fn billmgr_levels() {
        let get =
            |query: Value| level(json!({"method": "GET", "path": "/billmgr", "query": query}));
        assert_eq!(get(json!({"func": "vds"})), Ok(AccessLevel::Read));
        assert_eq!(
            get(json!({"func": "vds.edit", "elid": 1})),
            Ok(AccessLevel::Read)
        );
        // Неизвестная функция — не ниже записи, даже список или форма просмотра.
        assert_eq!(get(json!({"func": "ticket"})), Ok(AccessLevel::Write));
        assert_eq!(
            get(json!({"func": "domain.edit", "elid": 1})),
            Ok(AccessLevel::Write)
        );
        // Отправка формы — запись.
        for submit in ["sok", "snext", "sback", "clicked_button"] {
            assert_eq!(
                get(json!({"func": "vds.edit", "elid": 1, submit: "ok"})),
                Ok(AccessLevel::Write),
                "{submit}"
            );
        }
        assert_eq!(get(json!({"func": "vds.reboot"})), Ok(AccessLevel::Write));
        // Неизвестная удаляющая функция — destructive и только с подтверждением.
        assert!(
            get(json!({"func": "vds.suspend"}))
                .unwrap_err()
                .contains("confirm")
        );
        assert_eq!(
            level(json!({
                "method": "GET", "path": "/billmgr", "query": {"func": "vds.suspend"},
                "confirm": true
            })),
            Ok(AccessLevel::Destructive)
        );
        // `%`, пробелы и управляющие символы в имени функции и именах параметров: панель
        // раскодирует их повторно, и уровень разошёлся бы с вызванной функцией.
        for func in [
            "vds.dele%74e",
            "vds delete",
            "vds.\tdelete",
            "vds\ndelete",
            "vds\\x",
        ] {
            let err = get(json!({"func": func})).unwrap_err();
            assert!(err.contains("function name"), "{func:?}: {err}");
        }
        for name in ["s%6fk", "s ok", "sok\t", "a\rb"] {
            let err = get(json!({"func": "vds", name: "ok"})).unwrap_err();
            assert!(err.contains("query parameter name"), "{name:?}: {err}");
        }
        assert_eq!(
            level(json!({
                "method": "GET", "path": "/billmgr", "query": {"func": "vds.delete"},
                "confirm": true
            })),
            Ok(AccessLevel::Destructive)
        );
        assert_eq!(
            level(json!({"method": "POST", "path": "/billmgr", "query": {"func": "ticket"}})),
            Ok(AccessLevel::Write)
        );
        for func in ["auth", "logon", "gotoserver"] {
            let err = get(json!({"func": func})).unwrap_err();
            assert!(err.contains("handled by the server"), "{err}");
        }
        assert!(get(json!({})).unwrap_err().contains("`func`"));

        let parsed = parse(
            &args(json!({"method": "GET", "path": "/billmgr", "query": {"func": "vds", "out": "xml"}})),
            AccessLevel::Read,
        )
        .unwrap();
        let Target::Billmgr { query, .. } = parsed.target else {
            panic!("ожидали billmgr");
        };
        assert_eq!(
            query,
            [("func".into(), "vds".into()), ("out".into(), "json".into())]
        );
    }

    #[test]
    fn vm_levels_and_templates() {
        let vm = |method: &str, path: &str| {
            level(json!({"method": method, "path": path, "elid": "1", "confirm": true}))
        };
        assert_eq!(vm("GET", "/virtual_machines"), Ok(AccessLevel::Read));
        assert_eq!(
            vm("GET", "/virtual_machines/U1/events"),
            Ok(AccessLevel::Read)
        );
        assert_eq!(
            vm("POST", "/virtual_machines/U1/restart"),
            Ok(AccessLevel::Write)
        );
        assert_eq!(
            vm("POST", "/virtual_machines/U1/reinstall"),
            Ok(AccessLevel::Destructive)
        );
        assert_eq!(
            vm("POST", "/virtual_machines/U1/snapshot"),
            Ok(AccessLevel::Write)
        );
        assert_eq!(
            vm("DELETE", "/virtual_machines/U1"),
            Ok(AccessLevel::Destructive)
        );
        assert!(matches_template(
            "/virtual_machines/{uuid}",
            "/virtual_machines/abc"
        ));
        assert!(!matches_template(
            "/virtual_machines/{uuid}",
            "/virtual_machines/abc/x"
        ));
    }

    #[test]
    fn vm_paths_that_url_parsing_would_rewrite_are_rejected() {
        // Разбор URL выбросил бы `\t\n\r` и превратил `\` в `/`: уровень и `confirm`
        // считались бы по одному пути, а в панель ушёл бы другой.
        for path in [
            "/virtual_machines/U1/rein\tstall",
            "/virtual_machines/U1/rein\nstall",
            "/virtual_machines/U1\\reinstall",
            "/virtual_machines/U1//reinstall",
            "/virtual_machines/.\t./auth/v4/whoami",
            "/virtual_machines/U1/re%69nstall",
            "/virtual_machines/U1/",
            "/virtual_machinesX/U1",
        ] {
            for max in [AccessLevel::Write, AccessLevel::Destructive] {
                let request = args(json!({
                    "method": "POST", "path": path, "elid": "1", "confirm": true
                }));
                assert!(parse(&request, max).is_err(), "{path:?} at {max:?}");
            }
        }
        // Любой destructive-запрос без совпадения со снимком тоже требует `confirm`.
        let request =
            args(json!({"method": "DELETE", "path": "/virtual_machines/U1", "elid": "1"}));
        let err = parse(&request, AccessLevel::Destructive).unwrap_err();
        assert!(err.message().contains("confirm"), "{err}");
        let request = args(json!({
            "method": "POST", "path": "/virtual_machines/U1/wipe_disk", "elid": "1"
        }));
        let err = parse(&request, AccessLevel::Destructive).unwrap_err();
        assert!(err.message().contains("confirm"), "{err}");
    }

    #[test]
    fn level_and_confirm_are_enforced() {
        let request =
            args(json!({"method": "POST", "path": "/virtual_machines/U1/restart", "elid": "1"}));
        let err = parse(&request, AccessLevel::Read).unwrap_err();
        assert!(err.message().contains("needs `write` access"), "{err}");
        assert!(err.message().contains("vds-sh-mcp ui"), "{err}");
        assert!(parse(&request, AccessLevel::Write).is_ok());

        let reinstall = args(json!({
            "method": "POST", "path": "/virtual_machines/U1/reinstall", "elid": "1",
            "body": {"template": "ubuntu"}
        }));
        let err = parse(&reinstall, AccessLevel::Destructive).unwrap_err();
        assert!(err.message().contains("confirm"), "{err}");
        let mut confirmed = reinstall.clone();
        confirmed.insert("confirm".into(), json!(true));
        let parsed = parse(&confirmed, AccessLevel::Destructive).unwrap();
        assert_eq!(
            parsed.operation.map(|op| op.tool_name),
            Some("reinstall_vm")
        );
        assert!(tool_hint(&parsed).unwrap().contains("reinstall_vm"));
    }

    #[test]
    fn malformed_requests_are_rejected() {
        for (value, expected) in [
            (json!({}), "`method`"),
            (json!({"method": "GET"}), "`path`"),
            (
                json!({"method": "PUT", "path": "/billmgr"}),
                "must be one of",
            ),
            (
                json!({"method": "GET", "path": "https://evil.example/billmgr"}),
                "relative",
            ),
            (
                json!({"method": "GET", "path": "/billmgr?func=vds"}),
                "`query`",
            ),
            (
                json!({"method": "GET", "path": "/virtual_machines/../x"}),
                "`..`",
            ),
            (
                json!({"method": "GET", "path": "/billmgr/other"}),
                "must be `/billmgr`",
            ),
            (
                json!({"method": "GET", "path": "/admin"}),
                "must be `/billmgr`",
            ),
            (
                json!({"method": "GET", "path": "/billmgr", "headers": {}}),
                "headers cannot",
            ),
            (
                json!({"method": "GET", "path": "/billmgr", "query": "a"}),
                "must be an object",
            ),
            (
                json!({"method": "GET", "path": "/billmgr", "query": {"func": "vds"}, "elid": "1"}),
                "only for",
            ),
            (
                json!({"method": "POST", "path": "/billmgr", "query": {"func": "x"}, "body": {}}),
                "JSON body",
            ),
            (
                json!({"method": "GET", "path": "/virtual_machines"}),
                "`elid`",
            ),
            (
                json!({"method": "GET", "path": "/virtual_machines", "elid": "1", "body": {}}),
                "only POST",
            ),
            (
                json!({"method": "GET", "path": "/virtual_machines", "elid": "1", "query": {"elid": 1}}),
                "`elid` argument",
            ),
        ] {
            let err = level(value.clone()).unwrap_err();
            assert!(err.contains(expected), "{value}: {err}");
        }
    }
}
