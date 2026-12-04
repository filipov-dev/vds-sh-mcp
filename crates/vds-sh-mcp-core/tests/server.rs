//! Сервер целиком: рукопожатие MCP, вызовы через подменные панели (wiremock), уровни
//! доступа, `jq`, постраничная выдача, `save_to` и вырезание учётных данных. Данные
//! вымышленные (`example.com`), учётные данные — в памяти.

use std::sync::Arc;

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult, JsonObject};
use serde_json::{Value, json};
use vds_sh_api::client::BillmgrClient;
use vds_sh_api::credentials::{CredentialStore, InMemoryStore, VdsCredentials};
use vds_sh_api::spec::AccessLevel;
use vds_sh_api::vm::VmClient;
use vds_sh_mcp_core::{FilePolicy, ServerOptions, ToolClients, VdsServer};
use wiremock::matchers::{body_partial_json, body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PASSWORD: &str = "test-password-LEAKCHECK-3";
const COOKIE: &str = "test-session-cookie-1";

fn store(with_credentials: bool) -> Arc<dyn CredentialStore> {
    let store = InMemoryStore::new();
    if with_credentials {
        store
            .save(
                "default",
                &VdsCredentials::new("user@example.com", PASSWORD),
            )
            .unwrap();
    }
    Arc::new(store)
}

fn server_at(
    billmgr: &str,
    vm: &str,
    store: Arc<dyn CredentialStore>,
    options: ServerOptions,
    files: FilePolicy,
) -> VdsServer {
    let billmgr = BillmgrClient::new(
        billmgr.parse().unwrap(),
        store,
        "default".to_owned(),
        1024 * 1024,
    )
    .unwrap();
    let vm = VmClient::new(vm.parse().unwrap(), 1024 * 1024).unwrap();
    VdsServer::new(
        ToolClients::new(Arc::new(billmgr), Arc::new(vm)),
        options,
        files,
    )
    .unwrap()
}

fn offline(level: AccessLevel) -> VdsServer {
    server_at(
        "https://billing.example.com",
        "https://vm.example.com",
        store(false),
        ServerOptions {
            max_access: level,
            ..ServerOptions::default()
        },
        FilePolicy::new(&[]).unwrap(),
    )
}

fn args(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        other => panic!("не объект: {other}"),
    }
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Вход в биллинг: ответ ставит cookie сессии.
async fn mount_login(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/billmgr"))
        .and(body_string_contains("func=auth"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"doc": {}}))
                .append_header("set-cookie", format!("mgrsid={COOKIE}")),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn handshake_lists_tools_of_the_level() {
    let server = offline(AccessLevel::Read);
    let (server_io, client_io) = tokio::io::duplex(256 * 1024);
    let handle = tokio::spawn(async move {
        let running = server.serve(server_io).await.unwrap();
        let _ = running.waiting().await;
    });
    let client = ().serve(client_io).await.unwrap();
    let info = client.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "vds-sh-mcp");
    assert!(
        info.instructions
            .as_deref()
            .unwrap_or_default()
            .contains("read-only")
    );
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
    for name in [
        "list_servers",
        "list_vms",
        "list_payments",
        "api_search",
        "api_request",
    ] {
        assert!(names.contains(&name.to_owned()), "{name}: {names:?}");
    }
    assert!(!names.contains(&"restart_vm".to_owned()), "{names:?}");

    // Неизвестный инструмент — ошибка протокола, известный выше уровня — объяснение.
    let error = client
        .call_tool(CallToolRequestParams::new("no_such_tool"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unknown tool"), "{error}");
    let result = client
        .call_tool(CallToolRequestParams::new("restart_vm"))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert!(
        text(&result).contains("`write` access"),
        "{}",
        text(&result)
    );
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn call_without_credentials_suggests_auth_login() {
    let result = offline(AccessLevel::Read)
        .call("list_servers", JsonObject::new())
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert!(text(&result).contains("auth login"), "{}", text(&result));
}

#[tokio::test]
async fn destructive_tools_require_confirm_and_old_names_work() {
    let server = offline(AccessLevel::Destructive);
    // Прежнее имя `vds-delete` ведёт к `delete_server`.
    let result = server
        .call("vds-delete", args(json!({"elid": "1"})))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    let message = text(&result);
    assert!(message.contains("confirm"), "{message}");
    assert!(message.contains("nothing was executed"), "{message}");
}

#[tokio::test]
async fn list_with_pagination_jq_and_redaction() {
    let billmgr = MockServer::start().await;
    mount_login(&billmgr).await;
    Mock::given(method("GET"))
        .and(path("/billmgr"))
        .and(query_param("func", "vds"))
        .and(query_param("out", "json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"doc": {
            "p_num": {"$": "1"}, "p_cnt": {"$": "2"}, "p_elems": {"$": "3"},
            "tparams": {"auth": {"$": "0123456789abcdef"}},
            "elem": [
                {"id": {"$": "101"}, "name": {"$": "web.example.com"}, "password": {"$": "root-pass"}},
                {"id": {"$": "102"}, "name": {"$": "db.example.com"}, "note": PASSWORD}
            ]
        }})))
        .mount(&billmgr)
        .await;
    let server = server_at(
        &billmgr.uri(),
        "https://vm.example.com",
        store(true),
        ServerOptions::default(),
        FilePolicy::new(&[]).unwrap(),
    );

    let result = server
        .call("list_servers", JsonObject::new())
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{}", text(&result));
    let body = text(&result);
    assert!(!body.contains("root-pass"), "{body}");
    assert!(!body.contains(PASSWORD), "{body}");
    assert!(!body.contains("0123456789abcdef"), "{body}");
    assert!(body.contains("[redacted]"), "{body}");
    let value: Value = serde_json::Deserializer::from_str(&body)
        .into_iter()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(value["pagination"]["next_page"], 2);
    assert_eq!(value["pagination"]["pass_as"], "p_num");
    assert_eq!(value["result"]["doc"]["elem"][0]["id"]["$"], "101");

    let result = server
        .call(
            "list_servers",
            args(json!({"jq": "[.doc.elem[] | .name.\"$\"]"})),
        )
        .await
        .unwrap();
    let body = text(&result);
    let value: Value = serde_json::from_str(body.lines().next().unwrap()).unwrap();
    assert_eq!(
        value["result"],
        json!(["web.example.com", "db.example.com"])
    );

    // Сломанный фильтр — до запроса.
    let before = billmgr.received_requests().await.unwrap().len();
    let result = server
        .call("list_servers", args(json!({"jq": ".[[["})))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(billmgr.received_requests().await.unwrap().len(), before);

    // Пароль не уходит в адресе ни одного запроса.
    for request in billmgr.received_requests().await.unwrap() {
        assert!(!request.url.as_str().contains(PASSWORD), "{}", request.url);
    }
}

#[tokio::test]
async fn response_limit_and_save_to() {
    let billmgr = MockServer::start().await;
    mount_login(&billmgr).await;
    let elems: Vec<Value> = (0..200)
        .map(|i| json!({"id": {"$": i.to_string()}, "info": "x".repeat(50)}))
        .collect();
    Mock::given(method("GET"))
        .and(query_param("func", "payment"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"doc": {"elem": elems}})))
        .mount(&billmgr)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(
        &billmgr.uri(),
        "https://vm.example.com",
        store(true),
        ServerOptions {
            max_response_bytes: 1024,
            ..ServerOptions::default()
        },
        FilePolicy::new(&[dir.path().to_path_buf()]).unwrap(),
    );
    let result = server
        .call("list_payments", JsonObject::new())
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    let message = text(&result);
    assert!(message.contains("succeeded"), "{message}");
    assert!(message.contains("save_to"), "{message}");

    let target = dir.path().join("payments.json");
    let result = server
        .call(
            "list_payments",
            args(json!({"save_to": target.display().to_string()})),
        )
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{}", text(&result));
    assert!(text(&result).contains("saved_to"));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
    assert_eq!(saved["doc"]["elem"].as_array().unwrap().len(), 200);

    // Существующий файл не перезаписывается, путь вне каталогов отклоняется.
    for path in [
        target.display().to_string(),
        "/definitely/outside/x.json".to_owned(),
    ] {
        let result = server
            .call("list_payments", args(json!({"save_to": path})))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true), "{path}");
    }
    let result = server
        .call(
            "list_payments",
            args(json!({"save_to": dir.path().join("y.json").display().to_string(), "jq": "."})),
        )
        .await
        .unwrap();
    assert!(
        text(&result).contains("cannot be combined"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn api_request_checks_the_level_before_sending() {
    let billmgr = MockServer::start().await;
    mount_login(&billmgr).await;
    Mock::given(method("GET"))
        .and(query_param("func", "payment"))
        .and(query_param("out", "json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"doc": {"elem": []}})))
        .expect(1)
        .mount(&billmgr)
        .await;
    let server = server_at(
        &billmgr.uri(),
        "https://vm.example.com",
        store(true),
        ServerOptions::default(),
        FilePolicy::new(&[]).unwrap(),
    );
    let result = server
        .call(
            "api_request",
            args(json!({"method": "GET", "path": "/billmgr", "query": {"func": "payment"}})),
        )
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{}", text(&result));

    for request in [
        json!({"method": "GET", "path": "/billmgr", "query": {"func": "vds.suspend", "elid": 1}}),
        json!({"method": "GET", "path": "/billmgr", "query": {"func": "ticket"}}),
        json!({"method": "GET", "path": "/billmgr", "query": {"func": "vds.dele%74e", "elid": 1}}),
        json!({"method": "POST", "path": "/billmgr", "query": {"func": "payment.add"}}),
        json!({"method": "GET", "path": "https://evil.example.com/billmgr"}),
    ] {
        let result = server
            .call("api_request", args(request.clone()))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true), "{request}");
    }
    // Ни один отклонённый запрос не дошёл до панели: только вход и `payment`.
    let funcs: Vec<String> = billmgr
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|request| {
            request
                .url
                .query_pairs()
                .find(|(name, _)| name == "func")
                .map(|(_, value)| value.into_owned())
        })
        .collect();
    assert_eq!(funcs, ["payment"], "{funcs:?}");
}

#[tokio::test]
async fn vm_tool_opens_the_panel_session() {
    let billmgr = MockServer::start().await;
    let vm = MockServer::start().await;
    mount_login(&billmgr).await;
    Mock::given(method("GET"))
        .and(query_param("func", "gotoserver"))
        .and(query_param("elid", "42"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/?token=TESTTOKEN", vm.uri())),
        )
        .expect(1)
        .mount(&billmgr)
        .await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(
            ResponseTemplate::new(200).append_header("Set-Cookie", "vm_session=SID1; Path=/"),
        )
        .mount(&vm)
        .await;
    Mock::given(method("POST"))
        .and(path("/virtual_machines/UUID1/reinstall"))
        .and(body_partial_json(json!({"template": "ubuntu"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"vnc_password": "vnc-secret-1"})),
        )
        .expect(1)
        .mount(&vm)
        .await;
    let server = server_at(
        &billmgr.uri(),
        &vm.uri(),
        store(true),
        ServerOptions {
            max_access: AccessLevel::Destructive,
            ..ServerOptions::default()
        },
        FilePolicy::new(&[]).unwrap(),
    );
    let result = server
        .call(
            "reinstall_vm",
            args(json!({"elid": "42", "uuid": "UUID1", "template": "ubuntu", "confirm": true})),
        )
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{}", text(&result));
    let body = text(&result);
    assert!(!body.contains("vnc-secret-1"), "{body}");
    assert!(body.contains("[redacted]"), "{body}");
}

#[tokio::test]
async fn api_search_works_offline() {
    let result = offline(AccessLevel::Read)
        .call("api_search", args(json!({"query": "перезагрузить машину"})))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&text(&result)).unwrap();
    assert_eq!(value["results"][0]["tool_name"], "restart_vm");
    assert_eq!(value["results"][0]["registered"], false);
}
