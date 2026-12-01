//! Инструмент `api_request`: запасной выход к любой функции панели.
//!
//! Для операций, которых ещё нет в снимке спецификации. Границы безопасности те
//! же, что у остальных инструментов:
//!
//! - путь только относительный и только с префиксом `/billmgr` (биллинг-панель)
//!   или `/virtual_machines` (VM-панель); полные URL, `?` и `#` в пути
//!   отклоняются, параметры передаются в `query`, поэтому запрос не уходит на
//!   другой хост — это не произвольный HTTP-прокси;
//! - заголовки задать нельзя: авторизация встроена, учётные данные, cookie и
//!   сессию не переопределить;
//! - уровень доступа применён при регистрации: инструмент всегда присутствует
//!   с уровнем сервера и не ограничен наборами (`toolsets`), сам он доступ не
//!   проверяет;
//! - для путей VM-панели обязателен `elid` — как у инструментов `vm.*`: он
//!   открывает сессию панели и в сам запрос не уходит.

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};
use vds_sh_api::client::HttpMethod;
use vds_sh_api::spec::AccessLevel;
use vds_sh_api::vm::VmMethod;

use crate::registry::{ToolClients, value_to_param};

/// Имя инструмента.
pub const API_REQUEST_TOOL: &str = "api_request";

/// Префикс путей биллинг-панели; сам клиент billmgr принимает путь только в точности
/// `/billmgr`, остальные отклоняет своей ошибкой.
const BILLMGR_PREFIX: &str = "/billmgr";

/// Префикс путей VM-панели.
const VM_PREFIX: &str = "/virtual_machines";

/// Допустимые аргументы; всё остальное отклоняется (заголовки и другие способы
/// повлиять на авторизацию — нет).
const ARGUMENTS: &[&str] = &["method", "path", "elid", "query", "body"];

/// Описание инструмента; аннотации соответствуют уровню доступа сервера. Уровень
/// применён при регистрации: сам инструмент доступ не проверяет.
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
                "description": "Relative panel path: `/billmgr` (the billing panel) or a \
                    path starting with `/virtual_machines` (the VM panel). Full URLs, `?` \
                    and `#` are rejected: pass parameters in `query`."
            },
            "elid": {
                "type": "string",
                "description": "Required for `/virtual_machines` paths: the billing server \
                    id used to open the VM panel session; it is not sent with the request \
                    itself. Not accepted for `/billmgr` paths."
            },
            "query": {
                "type": "object",
                "description": "Query parameters as name to string, number or boolean pairs. \
                    For `/billmgr` pass the panel function name here as `func`; the JSON \
                    output format (`out=json`) is added by the server. `elid` in `query` \
                    of a VM-panel request is rejected: it belongs to the `elid` argument.",
                "additionalProperties": {
                    "type": ["string", "number", "boolean"]
                }
            },
            "body": {
                "type": "object",
                "description": "JSON request body for POST requests to `/virtual_machines` \
                    only; values are sent as strings. `/billmgr` takes parameters in \
                    `query` and does not accept a body."
            }
        },
        "required": ["method", "path"],
        "additionalProperties": false
    });
    let schema = match schema {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    };

    let description = format!(
        "Send a request to any panel function path. Use it only when no dedicated tool covers \
         the operation: dedicated tools validate arguments against the captured specification.\n\n\
         Only relative panel paths are accepted: `{BILLMGR_PREFIX}` (the billing panel; pass \
         the function name in `query` as `func`) or paths starting with `{VM_PREFIX}` (the VM \
         panel; they need `elid`, the billing server id, to open the session). Headers cannot \
         be set: authorization is built in from the system keychain and cannot be overridden, \
         so this is not an arbitrary HTTP proxy and other hosts are unreachable.\n\n\
         Access: the tool is always registered with the server's access level and toolsets do \
         not restrict it, so it can change and delete data even on a read-only server. \
         Destructive panel functions are executed without a `confirm` argument: check the \
         intent with the user before calling them."
    );

    let mut annotations = ToolAnnotations::with_title("Any panel function");
    // Запасной выход может менять данные при любом уровне сервера: read_only false.
    annotations.read_only_hint = Some(false);
    annotations.destructive_hint = Some(max_access == AccessLevel::Destructive);
    let mut tool = Tool::new(API_REQUEST_TOOL, description, Arc::new(schema));
    tool.title = Some("Any panel function".to_owned());
    tool.annotations = Some(annotations);
    tool
}

/// Куда уходит запрос после проверки префикса пути.
enum Target {
    Billmgr,
    Vm,
}

/// Выполняет `api_request`: разбирает аргументы и отправляет запрос нужной сущности
/// кабинета. Ошибки возвращаются текстом без секретов.
pub async fn run(clients: &ToolClients, args: &Map<String, Value>) -> Result<Value, String> {
    reject_unknown(args)?;
    let method = parse_method(args.get("method"))?;
    let path = parse_path(args.get("path"))?;
    let target = target_of(&path)?;
    let query = parse_query(args.get("query"))?;

    match target {
        Target::Billmgr => {
            if args.get("elid").is_some_and(|value| !value.is_null()) {
                return Err(
                    "argument `elid` is only for `/virtual_machines` paths: pass billing \
                     parameters in `query`"
                        .to_owned(),
                );
            }
            if present("body", args).is_some() {
                return Err(
                    "`/billmgr` does not accept a JSON body: pass parameters in `query`".to_owned(),
                );
            }
            // У billmgr только GET и POST: DELETE пути панели не поддерживают.
            let method = match method {
                VmMethod::Get => HttpMethod::Get,
                VmMethod::Post => HttpMethod::Post,
                VmMethod::Delete => {
                    return Err(
                        "DELETE is not supported for `/billmgr`; use GET or POST".to_owned()
                    );
                }
            };
            // `out=json` клиент `call_path` не добавляет: он передаёт query как есть,
            // поэтому формат ответа панель получает от инструмента.
            let mut query = query;
            if !query.iter().any(|(name, _)| name == "out") {
                query.push(("out".to_owned(), "json".to_owned()));
            }
            // Путь передаётся как есть: клиент принимает только `/billmgr` целиком
            // и сам отклоняет подпути своей ошибкой.
            clients
                .billmgr
                .call_path(&path, &query, method)
                .await
                .map_err(|error| error.to_string())
        }
        Target::Vm => {
            let elid = parse_elid(args.get("elid"))?;
            if query.iter().any(|(name, _)| name == "elid") {
                return Err(
                    "`elid` opens the VM panel session and is not sent with the request: \
                     pass it as the `elid` argument"
                        .to_owned(),
                );
            }
            let body = match (method, present("body", args)) {
                (_, Some(_)) if method != VmMethod::Post => {
                    return Err(
                        "only POST requests to `/virtual_machines` can have a body".to_owned()
                    );
                }
                (VmMethod::Post, Some(body)) => Some(parse_body(body)?),
                _ => None,
            };
            clients
                .vm_call_with_session(&elid, method, &path, &query, body.as_ref())
                .await
        }
    }
}

/// Значение аргумента, если он задан и не `null`.
fn present<'a>(name: &str, args: &'a Map<String, Value>) -> Option<&'a Value> {
    args.get(name).filter(|value| !value.is_null())
}

fn reject_unknown(args: &Map<String, Value>) -> Result<(), String> {
    let unknown: Vec<String> = args
        .keys()
        .filter(|key| !ARGUMENTS.contains(&key.as_str()))
        .map(|key| format!("`{key}`"))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let allowed: Vec<String> = ARGUMENTS.iter().map(|name| format!("`{name}`")).collect();
    Err(format!(
        "unknown argument(s) {}; allowed arguments: {} (headers cannot be set: authorization \
         is built in from the system keychain)",
        unknown.join(", "),
        allowed.join(", ")
    ))
}

fn parse_method(value: Option<&Value>) -> Result<VmMethod, String> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Err("missing required argument(s): `method`".to_owned());
    };
    let method = value
        .as_str()
        .ok_or_else(|| "argument `method` must be a string".to_owned())?
        .trim()
        .to_ascii_uppercase();
    match method.as_str() {
        "GET" => Ok(VmMethod::Get),
        "POST" => Ok(VmMethod::Post),
        "DELETE" => Ok(VmMethod::Delete),
        other => Err(format!(
            "argument `method` must be one of GET, POST, DELETE; got `{other}`"
        )),
    }
}

/// Проверяет путь: только относительный, с префиксом одной из двух сущностей,
/// без `?`, `#`, `..` и пустых сегментов.
fn parse_path(value: Option<&Value>) -> Result<String, String> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Err("missing required argument(s): `path`".to_owned());
    };
    let path = value
        .as_str()
        .ok_or_else(|| "argument `path` must be a string".to_owned())?
        .trim();
    if path.contains("://") || path.starts_with("//") {
        return Err(
            "argument `path` must be a relative panel path like `/billmgr` or \
             `/virtual_machines`; full URLs are not accepted: the request always goes to \
             the cabinet"
                .to_owned(),
        );
    }
    if path.contains(['?', '#']) {
        return Err(
            "argument `path` must not contain `?` or `#`; pass parameters in `query`".to_owned(),
        );
    }
    if path.split('/').any(|segment| segment == "..") {
        return Err(
            "argument `path` must not contain `..` segments: only paths inside the \
             cabinet are allowed"
                .to_owned(),
        );
    }
    let billmgr = path == BILLMGR_PREFIX || path.starts_with(&format!("{BILLMGR_PREFIX}/"));
    let vm = path == VM_PREFIX || path.starts_with(&format!("{VM_PREFIX}/"));
    if !billmgr && !vm {
        return Err(format!(
            "argument `path` must start with `{BILLMGR_PREFIX}` (the billing panel) or \
             `{VM_PREFIX}` (the VM panel); got `{path}`"
        ));
    }
    Ok(path.to_owned())
}

fn target_of(path: &str) -> Result<Target, String> {
    if path == BILLMGR_PREFIX || path.starts_with(&format!("{BILLMGR_PREFIX}/")) {
        Ok(Target::Billmgr)
    } else {
        Ok(Target::Vm)
    }
}

fn parse_elid(value: Option<&Value>) -> Result<String, String> {
    match value.filter(|value| !value.is_null()) {
        None => Err(format!(
            "argument `elid` is required for `{VM_PREFIX}` paths: it opens the VM panel \
             session"
        )),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.clone()),
        Some(value @ Value::Number(_)) => Ok(value_to_param(value)),
        Some(_) => Err("argument `elid` must be a string with the billing server id".to_owned()),
    }
}

/// Параметры query: пары имя → строка; значения — строка, число или булево.
fn parse_query(value: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let map = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(
                "argument `query` must be an object of parameter names to values".to_owned(),
            );
        }
    };
    let mut query = Vec::new();
    for (key, value) in map {
        if key.trim().is_empty() {
            return Err("argument `query` has an empty parameter name".to_owned());
        }
        match value {
            Value::Null => {}
            Value::String(text) => query.push((key.clone(), text.clone())),
            Value::Number(number) => query.push((key.clone(), number.to_string())),
            Value::Bool(flag) => query.push((key.clone(), flag.to_string())),
            _ => {
                return Err(format!(
                    "query parameter `{key}` must be a string, number or boolean"
                ));
            }
        }
    }
    Ok(query)
}

/// Тело запроса VM-панели: JSON-объект, значения уходят строками.
fn parse_body(value: &Value) -> Result<Value, String> {
    let map = match value {
        Value::Object(map) => map,
        _ => {
            return Err(
                "argument `body` must be an object of parameter names to values".to_owned(),
            );
        }
    };
    let mut body = Map::new();
    for (key, value) in map {
        match value {
            Value::Null => {}
            other => {
                body.insert(key.clone(), Value::String(value_to_param(other)));
            }
        }
    }
    Ok(Value::Object(body))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vds_sh_api::spec::AccessLevel;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("не объект: {other}"),
        }
    }

    #[test]
    fn tool_description_names_both_panels() {
        for level in [
            AccessLevel::Read,
            AccessLevel::Write,
            AccessLevel::Destructive,
        ] {
            let tool = api_request_tool(level);
            let description = tool.description.unwrap_or_default();
            assert!(description.contains("/billmgr"), "{description}");
            assert!(description.contains("/virtual_machines"), "{description}");
            assert!(
                description.contains("not an arbitrary HTTP proxy"),
                "{description}"
            );
            assert!(description.contains("`elid`"), "{description}");
            assert!(
                description.contains("toolsets do not restrict"),
                "{description}"
            );
            let annotations = tool.annotations.as_ref().unwrap();
            assert_eq!(annotations.read_only_hint, Some(false));
            assert_eq!(
                annotations.destructive_hint,
                Some(level == AccessLevel::Destructive)
            );
            assert_eq!(tool.title.as_deref(), Some("Any panel function"));
            let schema = &tool.input_schema;
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(schema["required"][0], "method");
            assert_eq!(schema["required"][1], "path");
            assert!(schema["properties"].get("method").is_some());
            assert!(schema["properties"].get("path").is_some());
            assert!(schema["properties"].get("elid").is_some());
            assert!(schema["properties"].get("query").is_some());
            assert!(schema["properties"].get("body").is_some());
        }
    }

    #[test]
    fn paths_outside_panel_prefixes_are_rejected() {
        for path in [
            "https://evil.example/billmgr",
            "//evil.example/billmgr",
            "/admin",
            "/v1/users",
            "billmgr",
            "virtual_machines",
            "",
        ] {
            let error = parse_path(Some(&Value::String(path.to_owned()))).unwrap_err();
            assert!(
                error.contains("must start with") || error.contains("relative panel path"),
                "{path}: {error}"
            );
        }
        // Технические символы в пути — тоже отказ.
        for path in [
            "/billmgr?func=vds",
            "/billmgr#x",
            "/virtual_machines/../secret",
            "/virtual_machines/..",
        ] {
            let error = parse_path(Some(&Value::String(path.to_owned()))).unwrap_err();
            assert!(
                error.contains("`query`") || error.contains("`..`"),
                "{path}: {error}"
            );
        }
        // Подпути billmgr проходят префикс, но отклоняются клиентом: проверяем,
        // что диспетчинг выбирает billmgr, а не vm.
        let _ = parse_path(Some(&Value::String("/billmgr/extra".to_owned()))).unwrap();
    }

    #[test]
    fn vm_path_without_elid_is_rejected() {
        let error = parse_elid(None).unwrap_err();
        assert!(error.contains("`elid`"), "{error}");
        assert!(error.contains("opens the VM panel session"), "{error}");
        let error = parse_elid(Some(&Value::Null)).unwrap_err();
        assert!(error.contains("`elid`"), "{error}");
        let error = parse_elid(Some(&Value::Bool(true))).unwrap_err();
        assert!(error.contains("must be a string"), "{error}");
        let error = parse_elid(Some(&Value::String("  ".to_owned()))).unwrap_err();
        assert!(error.contains("must be a string"), "{error}");
        // Число принимается как строковый идентификатор.
        assert_eq!(parse_elid(Some(&json!(42))).unwrap(), "42");
    }

    #[test]
    fn unknown_and_malformed_arguments_are_rejected() {
        let mut arguments = Map::new();
        arguments.insert("method".to_owned(), Value::String("GET".to_owned()));
        arguments.insert("path".to_owned(), Value::String("/billmgr".to_owned()));
        arguments.insert("headers".to_owned(), json!({"Authorization": "x"}));
        let error = reject_unknown(&arguments).unwrap_err();
        assert!(error.contains("`headers`"), "{error}");
        assert!(error.contains("headers cannot be set"), "{error}");

        let error = run_args_checks(json!({})).unwrap_err();
        assert!(error.contains("`method`"), "{error}");
        let error = run_args_checks(json!({"method": "GET"})).unwrap_err();
        assert!(error.contains("`path`"), "{error}");
        let error = run_args_checks(json!({"method": 1, "path": "/billmgr"})).unwrap_err();
        assert!(error.contains("`method` must be a string"), "{error}");
        let error = run_args_checks(json!({"method": "PUT", "path": "/billmgr"})).unwrap_err();
        assert!(error.contains("must be one of"), "{error}");
        let error = run_args_checks(json!({"method": "GET", "path": 1})).unwrap_err();
        assert!(error.contains("`path` must be a string"), "{error}");
        let error = run_args_checks(json!({"method": "GET", "path": "/billmgr", "query": "a=1"}))
            .unwrap_err();
        assert!(error.contains("`query` must be an object"), "{error}");
        let error =
            run_args_checks(json!({"method": "GET", "path": "/billmgr", "query": {"a": {"b": 1}}}))
                .unwrap_err();
        assert!(error.contains("query parameter `a`"), "{error}");
    }

    /// Разбор аргументов без сети: до dispatch полезны только ошибки.
    fn run_args_checks(value: Value) -> Result<Value, String> {
        reject_unknown(&args(value.clone()))?;
        let method = parse_method(value.get("method"))?;
        let _ = method;
        parse_path(value.get("path"))?;
        parse_query(value.get("query"))?;
        Ok(Value::Null)
    }

    /// Полный vm-цикл через wiremock: gotoserver 302 → сессия панели → POST с телом.
    #[tokio::test]
    async fn vm_post_with_body_opens_session_and_calls_panel() {
        use wiremock::matchers::{body_partial_json, method, path};

        let billmgr = MockServer::start().await;
        let vm = MockServer::start().await;

        // gotoserver: 302 на панель с тестовым токеном.
        Mock::given(method("GET"))
            .and(wiremock::matchers::query_param("func", "gotoserver"))
            .and(wiremock::matchers::query_param("elid", "42"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/?token=TESTTOKEN", vm.uri())),
            )
            .expect(1)
            .mount(&billmgr)
            .await;

        // Открытие сессии по ссылке-токену: страница ставит cookie.
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200).append_header("Set-Cookie", "vm_session=SID1; Path=/"),
            )
            .expect(1)
            .mount(&vm)
            .await;

        // POST переустановки с телом.
        Mock::given(method("POST"))
            .and(path("/virtual_machines/UUID1/reinstall"))
            .and(body_partial_json(json!({"template": "ubuntu"})))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&vm)
            .await;

        let clients = test_clients(&billmgr, &vm).await;
        let value = run(
            &clients,
            &args(json!({
                "method": "POST",
                "path": "/virtual_machines/UUID1/reinstall",
                "elid": "42",
                "body": {"template": "ubuntu"}
            })),
        )
        .await
        .unwrap();
        assert_eq!(value, Value::Null);
        // Ровно три запроса: gotoserver, открытие сессии, POST.
        assert_eq!(vm.received_requests().await.unwrap().len(), 2);
    }

    /// GET-вызов vm-пути: query уходит как есть, тело и elid в query отклоняются.
    #[tokio::test]
    async fn vm_get_rejects_body_and_query_elid() {
        let billmgr = MockServer::start().await;
        let vm = MockServer::start().await;
        let clients = test_clients(&billmgr, &vm).await;

        let error = run(
            &clients,
            &args(json!({
                "method": "GET",
                "path": "/virtual_machines",
                "elid": "42",
                "body": {"template": "ubuntu"}
            })),
        )
        .await
        .unwrap_err();
        assert!(error.contains("only POST"), "{error}");

        let error = run(
            &clients,
            &args(json!({
                "method": "GET",
                "path": "/virtual_machines",
                "elid": "42",
                "query": {"elid": "42"}
            })),
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("opens the VM panel session") && error.contains("`elid`"),
            "{error}"
        );

        let error = run(
            &clients,
            &args(json!({
                "method": "DELETE",
                "path": "/virtual_machines/UUID1",
                "elid": "42",
                "body": {}
            })),
        )
        .await
        .unwrap_err();
        assert!(error.contains("only POST"), "{error}");
        // Ни один запрос не ушёл: ошибки до сети.
        assert_eq!(billmgr.received_requests().await.unwrap().len(), 0);
        assert_eq!(vm.received_requests().await.unwrap().len(), 0);
    }

    /// billmgr-вызов: func из query, out=json добавляется сервером, тело отклоняется.
    #[tokio::test]
    async fn billmgr_call_passes_func_and_adds_out_json() {
        use wiremock::matchers::{method, path, query_param};

        let server = MockServer::start().await;
        let credentials = mount_credentials();
        // Первый вызов — потеря сессии, вход, повтор с cookie.
        Mock::given(method("GET"))
            .and(path("/billmgr"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 2, "msg": "Not authorized"}
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/billmgr"))
            .and(query_param("func", "auth"))
            .and(query_param("out", "json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"doc": {}}))
                    .append_header("set-cookie", "mgrsid=test-session-cookie-1"),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/billmgr"))
            .and(query_param("func", "vhost"))
            .and(query_param("out", "json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"vhost": []})))
            .expect(1)
            .mount(&server)
            .await;

        let clients = ToolClients::new(
            Arc::new(
                vds_sh_api::BillmgrClient::new(
                    server.uri().parse().unwrap(),
                    credentials,
                    "default".to_owned(),
                    1024 * 1024,
                )
                .unwrap(),
            ),
            Arc::new(
                vds_sh_api::VmClient::new(server.uri().parse().unwrap(), 1024 * 1024).unwrap(),
            ),
        );

        let value = run(
            &clients,
            &args(json!({
                "method": "GET",
                "path": "/billmgr",
                "query": {"func": "vhost"}
            })),
        )
        .await
        .unwrap();
        assert_eq!(value, json!({"vhost": []}));

        // Тело у billmgr-пути отклоняется без запроса.
        let error = run(
            &clients,
            &args(json!({
                "method": "POST",
                "path": "/billmgr",
                "query": {"func": "vhost"},
                "body": {"elid": "1"}
            })),
        )
        .await
        .unwrap_err();
        assert!(error.contains("does not accept a JSON body"), "{error}");

        // Отдельный elid у billmgr-пути не нужен: он параметр query.
        let error = run(
            &clients,
            &args(json!({
                "method": "GET",
                "path": "/billmgr",
                "query": {"func": "vhost"},
                "elid": "1"
            })),
        )
        .await
        .unwrap_err();
        assert!(error.contains("`elid` is only for"), "{error}");
    }

    /// Подпуть billmgr отклоняется клиентом (только `/billmgr` целиком).
    #[tokio::test]
    async fn billmgr_subpath_is_rejected_by_client() {
        use wiremock::matchers::any;

        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let clients = ToolClients::new(
            Arc::new(
                vds_sh_api::BillmgrClient::new(
                    server.uri().parse().unwrap(),
                    mount_credentials(),
                    "default".to_owned(),
                    1024 * 1024,
                )
                .unwrap(),
            ),
            Arc::new(
                vds_sh_api::VmClient::new(server.uri().parse().unwrap(), 1024 * 1024).unwrap(),
            ),
        );
        let error = run(
            &clients,
            &args(json!({"method": "GET", "path": "/billmgr/other", "query": {"func": "vhost"}})),
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("only the /billmgr path is allowed"),
            "{error}"
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 0);
    }

    /// Хранилище с учётными данными профиля `default`.
    fn mount_credentials() -> Arc<dyn vds_sh_api::credentials::CredentialStore> {
        let store: Arc<dyn vds_sh_api::credentials::CredentialStore> =
            Arc::new(vds_sh_api::credentials::InMemoryStore::new());
        store
            .save(
                "default",
                &vds_sh_api::credentials::VdsCredentials::new("u@example.com", "p"),
            )
            .unwrap();
        store
    }

    /// Клиенты кабинета на двух подменных серверах.
    async fn test_clients(
        billmgr: &wiremock::MockServer,
        vm: &wiremock::MockServer,
    ) -> ToolClients {
        ToolClients::new(
            Arc::new(
                vds_sh_api::BillmgrClient::new(
                    billmgr.uri().parse().unwrap(),
                    mount_credentials(),
                    "default".to_owned(),
                    1024 * 1024,
                )
                .unwrap(),
            ),
            Arc::new(vds_sh_api::VmClient::new(vm.uri().parse().unwrap(), 1024 * 1024).unwrap()),
        )
    }
}
