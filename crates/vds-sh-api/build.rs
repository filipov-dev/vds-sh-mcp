//! Генерация таблицы операций из снимка спецификации кабинета vds.sh.
//!
//! Результат — `$OUT_DIR/operations.rs` со статическими таблицами `OPERATIONS` и
//! `TOOLSETS` и базовыми адресами обеих сущностей кабинета; их подключает
//! `src/spec.rs`. Внутренние операции (`access = internal`: вход и открытие сессии
//! VM-панели) в таблицу не попадают: их вызывает сам клиент.
//!
//! Ошибки снимка ловятся здесь, до запуска сервера: некорректный JSON или
//! операция дополнения, ссылающаяся на функцию, которой нет в каталоге, или
//! на набор инструментов, которого нет в дополнении, ломают сборку.

use std::{env, fs, path::PathBuf};

const CATALOG_PATH: &str = "spec/catalog.json";
const OVERLAY_PATH: &str = "spec/overlay.json";

fn main() {
    println!("cargo:rerun-if-changed={CATALOG_PATH}");
    println!("cargo:rerun-if-changed={OVERLAY_PATH}");
    println!("cargo:rerun-if-changed=build.rs");

    let catalog_raw = read(CATALOG_PATH);
    let overlay_raw = read(OVERLAY_PATH);

    let catalog = parse(&catalog_raw, CATALOG_PATH);
    let overlay = parse(&overlay_raw, OVERLAY_PATH);

    validate_catalog(&catalog);
    validate_overlay(&overlay, &catalog);

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR не задан")).join("operations.rs");
    fs::write(&out, generate(&catalog, &overlay))
        .expect("не удалось записать сгенерированные операции");
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("не удалось прочитать {path}: {error}"))
}

fn parse(raw: &str, path: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|error| panic!("{path}: некорректный JSON: {error}"))
}

fn as_array<'a>(
    value: &'a serde_json::Value,
    path: &str,
    field: &str,
) -> &'a Vec<serde_json::Value> {
    value
        .get(field)
        .and_then(|value| value.as_array())
        .unwrap_or_else(|| panic!("{path}: нет массива {field}"))
}

fn str_field<'a>(value: &'a serde_json::Value, path: &str, field: &str) -> &'a str {
    value
        .get(field)
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| panic!("{path}: нет строкового поля {field}"))
}

/// Проверка каталога: адреса сущностей, функции с уникальными именами, API, метод,
/// путь и параметры с допустимыми локациями.
fn validate_catalog(catalog: &serde_json::Value) {
    let apis = catalog
        .get("apis")
        .and_then(|value| value.as_object())
        .unwrap_or_else(|| panic!("{CATALOG_PATH}: нет объекта apis с базовыми адресами"));
    if apis.is_empty() {
        panic!("{CATALOG_PATH}: объект apis пуст");
    }
    for (key, base) in apis {
        if !base.is_string() || base.as_str().unwrap().trim().is_empty() {
            panic!("{CATALOG_PATH}: apis.{key}: пустой или нестроковый адрес");
        }
    }

    let funcs = as_array(catalog, CATALOG_PATH, "funcs");
    let mut names = Vec::new();
    for func in funcs {
        let name = str_field(func, CATALOG_PATH, "name");
        if name.trim().is_empty() {
            panic!("{CATALOG_PATH}: функция без имени");
        }
        if names.contains(&name) {
            panic!("{CATALOG_PATH}: функция {name} встречается в каталоге дважды");
        }
        names.push(name);

        let api = str_field(func, CATALOG_PATH, "api");
        if !apis.contains_key(api) {
            panic!("{CATALOG_PATH}: функция {name}: api {api} не описан в apis");
        }

        let method = str_field(func, CATALOG_PATH, "method");
        if !matches!(method, "GET" | "POST" | "DELETE") {
            panic!("{CATALOG_PATH}: функция {name}: метод {method} вне GET|POST|DELETE");
        }

        let path = str_field(func, CATALOG_PATH, "path");
        if !path.starts_with('/') {
            panic!("{CATALOG_PATH}: функция {name}: путь {path} не начинается с /");
        }
        // Подстановки пути должны совпадать с параметрами location=path.
        let placeholders: Vec<&str> = path.split(['{', '}']).skip(1).step_by(2).collect();
        for placeholder in placeholders {
            if !func
                .get("params")
                .and_then(|params| params.as_array())
                .is_some_and(|params| {
                    params.iter().any(|param| {
                        param.get("name").and_then(|n| n.as_str()) == Some(placeholder)
                            && param.get("location").and_then(|l| l.as_str()) == Some("path")
                    })
                })
            {
                panic!(
                    "{CATALOG_PATH}: функция {name}: подстановка {{{placeholder}}} без параметра location=path"
                );
            }
        }

        let params = as_array(func, CATALOG_PATH, "params");
        for param in params {
            let param_name = str_field(param, CATALOG_PATH, "name");
            let location = str_field(param, CATALOG_PATH, "location");
            if !matches!(location, "query" | "form" | "path" | "body") {
                panic!(
                    "{CATALOG_PATH}: параметр {name}.{param_name}: location {location} вне query|form|path|body"
                );
            }
            if !param
                .get("required")
                .is_some_and(|value| value.is_boolean())
            {
                panic!("{CATALOG_PATH}: параметр {name}.{param_name}: нет булева required");
            }
        }
    }
}

/// Проверка дополнения: наборы инструментов с уникальными slug и операции,
/// каждая из которых ссылается на функцию каталога и набор из дополнения.
fn validate_overlay(overlay: &serde_json::Value, catalog: &serde_json::Value) {
    let toolsets = as_array(overlay, OVERLAY_PATH, "toolsets");
    let mut slugs = Vec::new();
    for toolset in toolsets {
        let slug = str_field(toolset, OVERLAY_PATH, "slug");
        if slug.trim().is_empty() {
            panic!("{OVERLAY_PATH}: набор без slug");
        }
        if slugs.contains(&slug) {
            panic!("{OVERLAY_PATH}: набор {slug} встречается в дополнении дважды");
        }
        slugs.push(slug);
        for field in ["description", "description_ru"] {
            if str_field(toolset, OVERLAY_PATH, field).trim().is_empty() {
                panic!("{OVERLAY_PATH}: набор {slug}: пустое {field}");
            }
        }
    }

    let func_names: Vec<&str> = as_array(catalog, CATALOG_PATH, "funcs")
        .iter()
        .map(|func| str_field(func, CATALOG_PATH, "name"))
        .collect();

    let operations = as_array(overlay, OVERLAY_PATH, "operations");
    let mut tools: Vec<&str> = Vec::new();
    for operation in operations {
        let func = str_field(operation, OVERLAY_PATH, "func");
        if !func_names.contains(&func) {
            panic!("{OVERLAY_PATH}: операция {func}: функции нет в каталоге");
        }

        let access = str_field(operation, OVERLAY_PATH, "access");
        if !matches!(access, "read" | "write" | "destructive" | "internal") {
            panic!(
                "{OVERLAY_PATH}: операция {func}: access {access} вне read|write|destructive|internal"
            );
        }

        let toolset = operation
            .get("toolset")
            .unwrap_or_else(|| panic!("{OVERLAY_PATH}: операция {func}: нет поля toolset"));
        match toolset {
            serde_json::Value::Null => {}
            serde_json::Value::String(slug) => {
                if !slugs.contains(&slug.as_str()) {
                    panic!("{OVERLAY_PATH}: операция {func}: набора {slug} нет в дополнении");
                }
            }
            other => panic!(
                "{OVERLAY_PATH}: операция {func}: toolset должен быть строкой или null, получено {other}"
            ),
        }

        let summary = str_field(operation, OVERLAY_PATH, "summary");
        if summary.trim().is_empty() {
            panic!("{OVERLAY_PATH}: операция {func}: пустое summary");
        }

        // У инструмента — имя в snake_case, уникальное, набор и описание на русском
        // (по нему ищет `api_search`).
        if access != "internal" {
            let tool = str_field(operation, OVERLAY_PATH, "tool");
            let valid = !tool.is_empty()
                && tool.len() <= 64
                && tool
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                && tool.starts_with(|c: char| c.is_ascii_lowercase());
            if !valid {
                panic!("{OVERLAY_PATH}: операция {func}: имя инструмента {tool} не в snake_case");
            }
            if tools.contains(&tool) {
                panic!("{OVERLAY_PATH}: инструмент {tool} встречается дважды");
            }
            tools.push(tool);
            if !toolset.is_string() {
                panic!("{OVERLAY_PATH}: операция {func}: у инструмента нет набора");
            }
            if str_field(operation, OVERLAY_PATH, "summary_ru")
                .trim()
                .is_empty()
            {
                panic!("{OVERLAY_PATH}: операция {func}: пустое summary_ru");
            }
        }

        if let Some(confirm) = operation.get("confirm")
            && !confirm.is_boolean()
        {
            panic!(
                "{OVERLAY_PATH}: операция {func}: confirm должен быть булевым, получено {confirm}"
            );
        }
    }
}

/// Текст `$OUT_DIR/operations.rs`: базовые адреса, наборы и операции. Строки
/// выводятся через `{:?}` — это корректные строковые литералы Rust.
fn generate(catalog: &serde_json::Value, overlay: &serde_json::Value) -> String {
    let apis = catalog
        .get("apis")
        .and_then(|value| value.as_object())
        .expect("apis проверен выше");
    let base = |key: &str| {
        apis.get(key)
            .and_then(|value| value.as_str())
            .unwrap_or_else(|| panic!("{CATALOG_PATH}: нет адреса apis.{key}"))
            .trim_end_matches('/')
            .to_owned()
    };
    let mut code = String::new();
    code.push_str(&format!(
        "/// Адрес биллинг-панели.\npub const BILLMGR_BASE_URL: &str = {:?};\n\n",
        base("billmgr")
    ));
    code.push_str(&format!(
        "/// Адрес VM-панели.\npub const VM_BASE_URL: &str = {:?};\n\n",
        base("vm")
    ));

    code.push_str(
        "/// Наборы инструментов в порядке дополнения.\npub static TOOLSETS: &[ToolsetDef] = &[\n",
    );
    for toolset in as_array(overlay, OVERLAY_PATH, "toolsets") {
        code.push_str(&format!(
            "    ToolsetDef {{ slug: {:?}, description: {:?}, description_ru: {:?} }},\n",
            str_field(toolset, OVERLAY_PATH, "slug"),
            str_field(toolset, OVERLAY_PATH, "description"),
            str_field(toolset, OVERLAY_PATH, "description_ru"),
        ));
    }
    code.push_str("];\n\n");

    let funcs = as_array(catalog, CATALOG_PATH, "funcs");
    code.push_str(
        "/// Операции-инструменты в порядке дополнения; внутренних здесь нет.\npub static OPERATIONS: &[OperationDef] = &[\n",
    );
    for operation in as_array(overlay, OVERLAY_PATH, "operations") {
        let access = str_field(operation, OVERLAY_PATH, "access");
        if access == "internal" {
            continue;
        }
        let name = str_field(operation, OVERLAY_PATH, "func");
        let func = funcs
            .iter()
            .find(|func| str_field(func, CATALOG_PATH, "name") == name)
            .expect("функция проверена выше");
        let api = match str_field(func, CATALOG_PATH, "api") {
            "billmgr" => "Api::Billmgr",
            "vm" => "Api::Vm",
            other => panic!("{CATALOG_PATH}: функция {name}: неизвестный api {other}"),
        };
        let access = match access {
            "read" => "AccessLevel::Read",
            "write" => "AccessLevel::Write",
            _ => "AccessLevel::Destructive",
        };
        let mut params = String::new();
        for param in as_array(func, CATALOG_PATH, "params") {
            let location = match str_field(param, CATALOG_PATH, "location") {
                "query" => "ParamLocation::Query",
                "form" => "ParamLocation::Form",
                "path" => "ParamLocation::Path",
                _ => "ParamLocation::Body",
            };
            params.push_str(&format!(
                "            ParamDef {{ name: {:?}, location: {location}, required: {}, description: {:?} }},\n",
                str_field(param, CATALOG_PATH, "name"),
                param.get("required").and_then(|value| value.as_bool()).unwrap_or(false),
                param.get("description").and_then(|value| value.as_str()).unwrap_or(""),
            ));
        }
        code.push_str(&format!(
            "    OperationDef {{\n        tool_name: {:?},\n        func: {:?},\n        api: {api},\n        method: {:?},\n        path: {:?},\n        toolset: {:?},\n        access: {access},\n        confirm: {},\n        summary: {:?},\n        summary_ru: {:?},\n        description: {:?},\n        params: &[\n{params}        ],\n    }},\n",
            str_field(operation, OVERLAY_PATH, "tool"),
            name,
            str_field(func, CATALOG_PATH, "method"),
            str_field(func, CATALOG_PATH, "path"),
            str_field(operation, OVERLAY_PATH, "toolset"),
            operation.get("confirm").and_then(|value| value.as_bool()).unwrap_or(false),
            str_field(operation, OVERLAY_PATH, "summary"),
            str_field(operation, OVERLAY_PATH, "summary_ru"),
            func.get("description").and_then(|value| value.as_str()).unwrap_or(""),
        ));
    }
    code.push_str("];\n");
    code
}
