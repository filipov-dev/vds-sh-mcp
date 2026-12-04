//! Сборка вызова кабинета из аргументов инструмента операции.
//!
//! Граница безопасности: неизвестные аргументы и отсутствующие обязательные параметры
//! отклоняются до запроса; у операций с `confirm` запрос не отправляется, пока в
//! аргументах нет `confirm: true`. `confirm` в кабинет не уходит.

use serde_json::{Map, Value};
use vds_sh_api::client::{FuncCall, HttpMethod};
use vds_sh_api::spec::{Api, OperationDef, ParamLocation};
use vds_sh_api::vm::VmMethod;

use crate::error::ToolError;

/// Аргумент подтверждения опасных операций.
pub const CONFIRM_ARG: &str = "confirm";

/// Подготовленный вызов: в какую сущность и с какими параметрами.
#[derive(Debug, Clone, PartialEq)]
pub enum PreparedCall {
    /// Функция billmgr: `func` с параметрами (GET — query, POST — форма).
    Billmgr(FuncCall),
    /// Функция VM-панели: путь с подставленными `path`-параметрами, query и JSON-тело.
    /// `elid` нужен для открытия сессии панели и в запрос не уходит.
    Vm {
        elid: String,
        method: VmMethod,
        path: String,
        query: Vec<(String, String)>,
        body: Option<Value>,
    },
}

/// Проверяет `confirm: true` для операции, которая его требует.
pub fn check_confirm(tool: &str, args: &Map<String, Value>) -> Result<(), ToolError> {
    if args.get(CONFIRM_ARG).and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    Err(ToolError::new(format!(
        "operation `{tool}` requires `confirm: true` in the arguments: nothing was executed. \
         Ask the user before confirming: the change is irreversible"
    )))
}

/// Значение параметра строкой: числа как есть, булевы — `1`/`0`.
pub fn value_to_param(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(true) => "1".to_owned(),
        Value::Bool(false) => "0".to_owned(),
        other => other.to_string(),
    }
}

/// Собирает вызов операции из аргументов (без `jq` и `save_to`: их забирает сервер).
pub fn build_call(op: &OperationDef, args: &Map<String, Value>) -> Result<PreparedCall, ToolError> {
    let unknown: Vec<String> = args
        .keys()
        .filter(|key| op.param(key).is_none() && !(op.confirm && key.as_str() == CONFIRM_ARG))
        .map(|key| format!("`{key}`"))
        .collect();
    if !unknown.is_empty() {
        return Err(ToolError::new(format!(
            "unknown argument(s) {} for `{}`; see the tool schema",
            unknown.join(", "),
            op.tool_name
        )));
    }
    if op.confirm {
        check_confirm(op.tool_name, args)?;
    }

    let mut params = Vec::new();
    for param in op.params {
        match args.get(param.name) {
            None | Some(Value::Null) if param.required => {
                return Err(ToolError::new(format!(
                    "argument `{}` is required for `{}`",
                    param.name, op.tool_name
                )));
            }
            None | Some(Value::Null) => {}
            Some(value @ (Value::Array(_) | Value::Object(_))) => {
                return Err(ToolError::new(format!(
                    "argument `{}` must be a string or a number, got {value}",
                    param.name
                )));
            }
            Some(value) => params.push((param, value_to_param(value))),
        }
    }

    match op.api {
        Api::Billmgr => {
            let method = match op.method {
                "POST" => HttpMethod::Post,
                _ => HttpMethod::Get,
            };
            Ok(PreparedCall::Billmgr(FuncCall {
                func: op.func.to_owned(),
                method,
                params: params
                    .into_iter()
                    .map(|(param, value)| (param.name.to_owned(), value))
                    .collect(),
            }))
        }
        Api::Vm => {
            let method = match op.method {
                "POST" => VmMethod::Post,
                "DELETE" => VmMethod::Delete,
                _ => VmMethod::Get,
            };
            let mut elid = String::new();
            let mut path = op.path.to_owned();
            let mut query = Vec::new();
            let mut body = Map::new();
            for (param, value) in params {
                match param.location {
                    ParamLocation::Path => {
                        // Значение проверяется до подстановки: разбор URL выбросил бы
                        // `\t\n\r` и превратил `\` в `/`, изменив путь операции.
                        if let Err(problem) = vds_sh_api::vm::check_segment(&value) {
                            return Err(ToolError::new(format!(
                                "argument `{}` goes into the request path and must be a \
                                 non-empty id: {problem}",
                                param.name
                            )));
                        }
                        path = path.replace(&format!("{{{}}}", param.name), &value);
                    }
                    // Идентификатор услуги биллинга: только для сессии панели.
                    ParamLocation::Query if param.name == "elid" => elid = value,
                    ParamLocation::Query | ParamLocation::Form => {
                        query.push((param.name.to_owned(), value));
                    }
                    ParamLocation::Body => {
                        body.insert(param.name.to_owned(), Value::String(value));
                    }
                }
            }
            if elid.trim().is_empty() {
                return Err(ToolError::new(format!(
                    "argument `elid` is required for `{}`: it opens the VM panel session",
                    op.tool_name
                )));
            }
            Ok(PreparedCall::Vm {
                elid,
                method,
                path,
                query,
                body: (!body.is_empty()).then_some(Value::Object(body)),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use vds_sh_api::spec::find;

    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn op(name: &str) -> &'static OperationDef {
        find(name).unwrap()
    }

    #[test]
    fn confirm_is_checked_first_and_not_sent() {
        let err = build_call(op("delete_server"), &Map::new()).unwrap_err();
        assert!(err.message().contains("nothing was executed"), "{err}");
        let call = build_call(
            op("delete_server"),
            &args(json!({"elid": 42, "confirm": true})),
        )
        .unwrap();
        let PreparedCall::Billmgr(call) = call else {
            panic!("ожидали вызов billmgr");
        };
        assert_eq!(call.func, "vds.delete");
        assert_eq!(call.method, HttpMethod::Post);
        assert_eq!(call.params, [("elid".to_owned(), "42".to_owned())]);
    }

    #[test]
    fn unknown_and_missing_arguments() {
        let err = build_call(op("list_servers"), &args(json!({"x": 1}))).unwrap_err();
        assert!(err.message().contains("`x`"), "{err}");
        // `confirm` у операции без подтверждения — тоже неизвестный аргумент.
        assert!(build_call(op("list_servers"), &args(json!({"confirm": true}))).is_err());
        let err = build_call(op("get_server"), &Map::new()).unwrap_err();
        assert!(err.message().contains("`elid`"), "{err}");
    }

    #[test]
    fn vm_path_body_and_elid() {
        let call = build_call(
            op("reinstall_vm"),
            &args(json!({"elid": "42", "uuid": "UUID1", "template": "ubuntu", "confirm": true})),
        )
        .unwrap();
        assert_eq!(
            call,
            PreparedCall::Vm {
                elid: "42".into(),
                method: VmMethod::Post,
                path: "/virtual_machines/UUID1/reinstall".into(),
                query: Vec::new(),
                body: Some(json!({"template": "ubuntu"})),
            }
        );
        let err =
            build_call(op("restart_vm"), &args(json!({"elid": "1", "uuid": "a/b"}))).unwrap_err();
        assert!(err.message().contains("path"), "{err}");
        // Значения, которые разбор URL переписал бы в другой путь (`get_vm` с
        // `U1\treinstall` стал бы `/U1reinstall`, `U1\\x` — `/U1/x`).
        for uuid in [
            "U1\treinstall",
            "U1\\reinstall",
            "..",
            ".",
            "U1%2f..",
            "a b",
            "",
            "\n",
        ] {
            let err =
                build_call(op("get_vm"), &args(json!({"elid": "1", "uuid": uuid}))).unwrap_err();
            assert!(err.message().contains("path"), "{uuid:?}: {err}");
        }
        let err = build_call(op("restart_vm"), &args(json!({"uuid": "u"}))).unwrap_err();
        assert!(err.message().contains("elid"), "{err}");
    }
}
