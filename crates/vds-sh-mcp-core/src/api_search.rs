//! Инструмент `api_search`: поиск по всем операциям кабинета vds.sh.
//!
//! Ищет и по незарегистрированным операциям (выше уровня профиля или вне включённых
//! наборов), чтобы агент узнал, что операция существует и что её включает, а не изобретал
//! обходные пути. Работает локально по таблице операций, в кабинет не обращается.
//!
//! Оценка простая и предсказуемая: запрос делится на слова (всё, что не буква и не цифра, —
//! разделитель), у каждого слова есть варианты ([`variants`]), каждый вариант ищется
//! подстрокой без учёта регистра в полях операции с весами ([`score`]); слово получает вес
//! лучшего поля среди вариантов. Сначала идут операции, совпавшие по большему числу слов,
//! затем по сумме весов, затем с более коротким именем, затем по алфавиту.
//!
//! Варианты слова:
//!
//! - само слово (`ё` приводится к `е`);
//! - для русских слов — основа без окончания ([`russian_stem`]): «машины» → «машин»;
//! - английский перевод русской основы по словарю [`RU_EN`]: «перезагрузка» → `restart`;
//! - для английских слов — единственное число (`servers` → `server`).

use std::sync::Arc;

use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};
use vds_sh_api::spec::{Api, OperationDef, find, find_legacy, operations, toolsets};

use crate::api_request::API_REQUEST_TOOL;
use crate::error::ToolError;
use crate::registry::{BIN, ToolRegistry, access_hint, access_name, operation_tool};

/// Имя инструмента.
pub const API_SEARCH_TOOL: &str = "api_search";

/// Сколько результатов по умолчанию и максимум.
pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 100;

const ARGUMENTS: &[&str] = &["query", "tool_name", "toolset", "limit"];

/// Бонус за точное совпадение всего запроса с именем инструмента или функции.
const EXACT_BONUS: u32 = 100;

/// Минимальная длина русской основы: короче — слово ищется как есть.
const MIN_STEM_CHARS: usize = 4;

/// Окончания русских слов, самые длинные первыми. Это не морфология, а грубое отсечение,
/// которого хватает для поиска подстрокой.
const RUSSIAN_ENDINGS: &[&str] = &[
    "иями", "ями", "ами", "его", "ого", "ему", "ому", "ыми", "ими", "иях", "ах", "ях", "ов", "ев",
    "ей", "ой", "ий", "ый", "ая", "яя", "ое", "ее", "ые", "ие", "ую", "юю", "ом", "ем", "ам", "ям",
    "а", "я", "о", "е", "ы", "и", "у", "ю", "ь", "й",
];

/// Перевод основ русских слов в слова, которые встречаются в именах инструментов, функциях
/// и описаниях. Ключ сравнивается с началом основы (или слова) запроса.
const RU_EN: &[(&str, &[&str])] = &[
    ("сервер", &["server", "vds"]),
    ("услуг", &["service", "server"]),
    ("машин", &["vm", "virtual machine"]),
    ("виртуал", &["vm", "virtual"]),
    ("вм", &["vm"]),
    ("впс", &["vds", "server"]),
    ("платеж", &["payment"]),
    ("оплат", &["payment"]),
    ("пополн", &["top-up", "create"]),
    ("баланс", &["balance"]),
    ("счет", &["payment"]),
    ("тариф", &["tariff", "order"]),
    ("заказ", &["order"]),
    ("перезагруз", &["restart"]),
    ("рестарт", &["restart"]),
    ("перезапуск", &["restart"]),
    ("выключ", &["shutdown", "power off"]),
    ("отключ", &["shutdown", "power off"]),
    ("питани", &["power"]),
    ("переустанов", &["reinstall"]),
    ("переустан", &["reinstall"]),
    ("установ", &["install", "template"]),
    ("шаблон", &["template"]),
    ("образ", &["template", "iso"]),
    ("удал", &["delete"]),
    ("событ", &["event"]),
    ("журнал", &["event", "history"]),
    ("лог", &["event"]),
    ("метрик", &["metric"]),
    ("нагрузк", &["metric"]),
    ("ресурс", &["metric", "resource"]),
    ("восстановлени", &["rescue"]),
    ("спасени", &["rescue"]),
    ("рескью", &["rescue"]),
    ("адрес", &["ip", "address"]),
    ("айпи", &["ip"]),
    ("истори", &["history"]),
    ("карточк", &["card", "get"]),
    ("список", &["list"]),
    ("парамет", &["param"]),
    ("цен", &["tariff", "price"]),
];

/// Описание инструмента.
pub fn api_search_tool() -> Tool {
    let schema = json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Words to search for in English or Russian (tool names, panel \
                    functions, paths, summaries), e.g. `restart vm`, `payment` or \
                    `переустановка сервера`."
            },
            "tool_name": {
                "type": "string",
                "description": "Exact tool name (or panel function) of one operation to get its \
                    full input schema instead of searching. Mutually exclusive with `query`."
            },
            "toolset": {
                "type": "string",
                "description": "Limit the search to one toolset (`servers`, `billing`, \
                    `orders`). Without `query`, lists all operations of the toolset."
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_LIMIT,
                "description": format!("Maximum number of results (default {DEFAULT_LIMIT}, max {MAX_LIMIT}).")
            }
        },
        "additionalProperties": false
    });
    let schema = match schema {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    };
    let description = format!(
        "Search all operations of the vds.sh cabinet by words in English or Russian, including \
         those whose tools are not registered on this server. Each result shows the tool name, \
         the panel function or path, access level, toolset, required arguments, whether the \
         tool is registered here and, if not, what enables it (`enable_with`). Pass `tool_name` \
         to get the full input schema of one operation.\n\n\
         If the tool is registered, call it directly. If only its toolset is disabled, call the \
         same panel function with `{API_REQUEST_TOOL}`. If it needs a higher access level, ask \
         the user for what `enable_with` names; only the user can change the access (in \
         `{BIN} ui`).\n\nAccess: read-only (does not call the cabinet)."
    );
    let mut tool = Tool::new(API_SEARCH_TOOL, description, Arc::new(schema));
    tool.title = Some("Search vds.sh operations".to_owned());
    let mut annotations = ToolAnnotations::with_title("Search vds.sh operations");
    annotations.read_only_hint = Some(true);
    annotations.destructive_hint = Some(false);
    annotations.open_world_hint = Some(false);
    tool.annotations = Some(annotations);
    tool
}

/// Выполняет поиск; результат — компактный JSON.
pub fn search(args: &JsonObject, registry: &ToolRegistry) -> Result<String, ToolError> {
    reject_unknown(args)?;
    let query = optional_string(args, "query")?.unwrap_or_default();
    let tool_name = optional_string(args, "tool_name")?;
    let toolset = optional_string(args, "toolset")?.filter(|slug| !slug.is_empty());
    let limit = parse_limit(args.get("limit"))?;

    if let Some(name) = tool_name.filter(|name| !name.is_empty()) {
        if !query.is_empty() {
            return Err(ToolError::new(
                "`query` and `tool_name` are mutually exclusive; pass `tool_name` to inspect one \
                 operation or `query` to search",
            ));
        }
        return describe(name, registry);
    }

    if let Some(slug) = toolset
        && !toolsets().iter().any(|t| t.slug == slug)
    {
        let list: Vec<&str> = toolsets().iter().map(|t| t.slug).collect();
        return Err(ToolError::new(format!(
            "unknown toolset `{slug}`; available toolsets: {}",
            list.join(", ")
        )));
    }
    if query.is_empty() && toolset.is_none() {
        return Err(ToolError::new(
            "pass `query` (words to search for), `toolset`, or `tool_name`",
        ));
    }

    let hits = rank(query, toolset);
    let total = hits.len();
    let results: Vec<Value> = hits
        .into_iter()
        .take(limit)
        .map(|(op, _)| summary_entry(op, registry))
        .collect();
    let mut out = Map::new();
    out.insert("total_matches".into(), json!(total));
    out.insert("returned".into(), json!(results.len()));
    out.insert("results".into(), Value::Array(results));
    if total > limit {
        out.insert(
            "note".into(),
            json!("More operations match: refine the query, filter by `toolset` or raise `limit`."),
        );
    } else if total == 0 {
        out.insert(
            "note".into(),
            json!(format!(
                "No operation of the captured specification matches. Other panel functions can \
                 still be called with `{API_REQUEST_TOOL}` within the access level."
            )),
        );
    }
    Ok(Value::Object(out).to_string())
}

/// Операции, отсортированные по релевантности, с оценкой.
pub fn rank(query: &str, toolset: Option<&str>) -> Vec<(&'static OperationDef, u32)> {
    let tokens = tokenize(query);
    let whole = normalize(query.trim());
    let mut hits: Vec<(&'static OperationDef, usize, u32)> = operations()
        .iter()
        .filter(|op| toolset.is_none_or(|slug| op.toolset == slug))
        .filter_map(|op| {
            if tokens.is_empty() {
                return Some((op, 0, 0));
            }
            let (matched, mut score) = score(op, &tokens);
            if matched == 0 {
                return None;
            }
            if whole == op.tool_name || whole == op.func {
                score += EXACT_BONUS;
            }
            Some((op, matched, score))
        })
        .collect();
    hits.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            // При равной оценке короче имя — меньше посторонних слов. Без запроса (только
            // набор) список идёт по алфавиту.
            .then_with(|| {
                if tokens.is_empty() {
                    std::cmp::Ordering::Equal
                } else {
                    a.0.tool_name.len().cmp(&b.0.tool_name.len())
                }
            })
            .then_with(|| a.0.tool_name.cmp(b.0.tool_name))
    });
    hits.into_iter().map(|(op, _, score)| (op, score)).collect()
}

/// Нижний регистр и `ё` → `е`.
fn normalize(text: &str) -> String {
    text.to_lowercase().replace('ё', "е")
}

/// Слова запроса без повторов, у каждого — список вариантов (см. описание модуля).
fn tokenize(query: &str) -> Vec<Vec<String>> {
    let mut words: Vec<String> = Vec::new();
    for word in query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let word = normalize(word);
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words.iter().map(|word| variants(word)).collect()
}

/// Варианты одного слова: само слово, русская основа и её перевод, английское единственное
/// число.
fn variants(word: &str) -> Vec<String> {
    let mut out = vec![word.to_owned()];
    let mut push = |value: &str| {
        if !value.is_empty() && !out.iter().any(|known| known == value) {
            out.push(value.to_owned());
        }
    };
    if word.chars().any(is_cyrillic) {
        let stem = russian_stem(word);
        push(&stem);
        for (key, translations) in RU_EN {
            if word.starts_with(key) || stem.starts_with(key) {
                for translation in *translations {
                    push(translation);
                }
            }
        }
    } else if word.len() > 3 {
        if let Some(stem) = word.strip_suffix("ies") {
            push(&format!("{stem}y"));
        } else if let Some(singular) = word.strip_suffix('s') {
            push(singular);
        }
    }
    out
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё')
}

/// Основа русского слова: без самого длинного подходящего окончания, если остаётся не меньше
/// [`MIN_STEM_CHARS`] букв.
fn russian_stem(word: &str) -> String {
    let length = word.chars().count();
    for ending in RUSSIAN_ENDINGS {
        if let Some(stem) = word.strip_suffix(ending)
            && length - ending.chars().count() >= MIN_STEM_CHARS
        {
            return stem.to_owned();
        }
    }
    word.to_owned()
}

/// Сколько слов совпало и сумма весов лучших полей.
fn score(op: &OperationDef, tokens: &[Vec<String>]) -> (usize, u32) {
    let fields: [(u32, String); 6] = [
        (6, op.tool_name.to_lowercase()),
        (4, op.func.to_lowercase()),
        (3, format!("{} {}", op.path, op.method).to_lowercase()),
        (3, toolset_text(op)),
        (2, normalize(&format!("{} {}", op.summary, op.summary_ru))),
        (1, normalize(op.description)),
    ];
    let mut matched = 0;
    let mut total = 0;
    for variants in tokens {
        let best = variants
            .iter()
            .flat_map(|needle| {
                fields
                    .iter()
                    .map(move |(weight, text)| field_score(text, needle, *weight))
            })
            .max()
            .unwrap_or(0);
        if best > 0 {
            matched += 1;
            total += best;
        }
    }
    (matched, total)
}

/// Вес совпадения слова с полем: начало слова поля (`vm` в `restart_vm`) — двойной вес,
/// середина слова — одинарный, нет совпадения — 0.
fn field_score(text: &str, needle: &str, weight: u32) -> u32 {
    let mut best = 0;
    for (index, _) in text.match_indices(needle) {
        let word_start = text[..index]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        if word_start {
            return weight * 2;
        }
        best = weight;
    }
    best
}

/// Slug и описания набора.
fn toolset_text(op: &OperationDef) -> String {
    let toolset = toolsets().iter().find(|t| t.slug == op.toolset);
    normalize(&format!(
        "{} {} {}",
        op.toolset,
        toolset.map(|t| t.description).unwrap_or_default(),
        toolset.map(|t| t.description_ru).unwrap_or_default()
    ))
}

/// Как вызвать операцию через `api_request`.
fn request_form(op: &OperationDef) -> Value {
    match op.api {
        Api::Billmgr => json!({
            "method": op.method,
            "path": "/billmgr",
            "query": {"func": op.func}
        }),
        Api::Vm => json!({"method": op.method, "path": op.path, "elid": "<billing server id>"}),
    }
}

/// Краткая запись операции для результатов поиска.
fn summary_entry(op: &'static OperationDef, registry: &ToolRegistry) -> Value {
    let mut entry = Map::new();
    entry.insert("tool_name".into(), json!(op.tool_name));
    entry.insert("summary".into(), json!(op.summary.trim()));
    entry.insert("summary_ru".into(), json!(op.summary_ru.trim()));
    entry.insert("func".into(), json!(op.func));
    entry.insert("method".into(), json!(op.method));
    entry.insert("path".into(), json!(op.path));
    entry.insert("access".into(), json!(access_name(op.access)));
    entry.insert("toolset".into(), json!(op.toolset));
    if op.confirm {
        entry.insert("confirm".into(), json!(true));
    }
    entry.insert("required_params".into(), json!(required_params(op)));
    insert_availability(&mut entry, op, registry);
    Value::Object(entry)
}

/// Полное описание одной операции со схемой аргументов.
fn describe(name: &str, registry: &ToolRegistry) -> Result<String, ToolError> {
    let Some(op) = find(name).or_else(|| find_legacy(name)) else {
        let similar: Vec<&str> = rank(name, None)
            .into_iter()
            .take(5)
            .map(|(op, _)| op.tool_name)
            .collect();
        let hint = if similar.is_empty() {
            "use `query` to search".to_owned()
        } else {
            format!("similar: {}", similar.join(", "))
        };
        return Err(ToolError::new(format!(
            "unknown operation `{name}`; {hint}"
        )));
    };
    let mut entry = Map::new();
    entry.insert("tool_name".into(), json!(op.tool_name));
    entry.insert("summary".into(), json!(op.summary.trim()));
    entry.insert("summary_ru".into(), json!(op.summary_ru.trim()));
    entry.insert("description".into(), json!(op.description.trim()));
    entry.insert("func".into(), json!(op.func));
    entry.insert("method".into(), json!(op.method));
    entry.insert("path".into(), json!(op.path));
    entry.insert("access".into(), json!(access_name(op.access)));
    entry.insert("toolset".into(), json!(op.toolset));
    entry.insert("confirm".into(), json!(op.confirm));
    insert_availability(&mut entry, op, registry);
    entry.insert("api_request".into(), request_form(op));
    let tool = operation_tool(op);
    entry.insert(
        "input_schema".into(),
        Value::Object(tool.input_schema.as_ref().clone()),
    );
    Ok(Value::Object(entry).to_string())
}

/// `registered`, а для незарегистрированных — что их включает (`enable_with`) и что делать
/// (`note`).
fn insert_availability(entry: &mut Map<String, Value>, op: &OperationDef, registry: &ToolRegistry) {
    let registered = registry.get(op.tool_name).is_some();
    entry.insert("registered".into(), json!(registered));
    if registered {
        return;
    }
    let access_ok = registry.max_access().allows(op.access);
    let mut needs = Vec::new();
    if !access_ok {
        needs.push(format!("`{}` access", access_name(op.access)));
    }
    if !registry.toolset_enabled(op.toolset) {
        needs.push(format!("toolset `{}`", op.toolset));
    }
    entry.insert(
        "enable_with".into(),
        json!(format!(
            "{} for the server's profile (`{BIN} ui`)",
            needs.join(" and ")
        )),
    );
    let note = if access_ok {
        format!(
            "Its toolset is not enabled: call the same panel function with \
             `{API_REQUEST_TOOL}` (see `api_request` in `tool_name` mode), or ask the user to \
             enable the toolset in `{BIN} ui`."
        )
    } else {
        format!(
            "Needs a higher access level than this server allows: if the change is intended, \
             ask the user to {}.",
            access_hint(op.access)
        )
    };
    entry.insert("note".into(), json!(note));
}

/// Имена обязательных параметров.
fn required_params(op: &OperationDef) -> Vec<&'static str> {
    op.params
        .iter()
        .filter(|param| param.required)
        .map(|param| param.name)
        .collect()
}

fn reject_unknown(args: &JsonObject) -> Result<(), ToolError> {
    let unknown: Vec<String> = args
        .keys()
        .filter(|key| !ARGUMENTS.contains(&key.as_str()))
        .map(|key| format!("`{key}`"))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(ToolError::new(format!(
        "unknown argument(s) {}; allowed arguments: `query`, `tool_name`, `toolset`, `limit`",
        unknown.join(", ")
    )))
}

fn optional_string<'a>(args: &'a JsonObject, name: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim())),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a string"
        ))),
    }
}

fn parse_limit(value: Option<&Value>) -> Result<usize, ToolError> {
    let limit = match value {
        None | Some(Value::Null) => return Ok(DEFAULT_LIMIT),
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
        Some(_) => None,
    };
    match limit {
        Some(0) | None => Err(ToolError::new(format!(
            "argument `limit` must be a positive integer (max {MAX_LIMIT})"
        ))),
        Some(n) => Ok(usize::try_from(n).unwrap_or(MAX_LIMIT).min(MAX_LIMIT)),
    }
}

#[cfg(test)]
mod tests {
    use vds_sh_api::spec::AccessLevel;

    use super::*;
    use crate::ServerOptions;

    fn registry(max_access: AccessLevel, toolsets: Option<&[&str]>) -> ToolRegistry {
        ToolRegistry::new(&ServerOptions {
            max_access,
            toolsets: toolsets.map(|t| t.iter().map(|s| (*s).to_owned()).collect()),
            ..ServerOptions::default()
        })
        .unwrap()
    }

    fn run(value: Value, registry: &ToolRegistry) -> Result<Value, ToolError> {
        let Value::Object(args) = value else {
            panic!("не объект")
        };
        search(&args, registry).map(|text| serde_json::from_str(&text).unwrap())
    }

    fn first(query: &str) -> &'static str {
        rank(query, None)
            .first()
            .map(|(op, _)| op.tool_name)
            .unwrap_or_default()
    }

    #[test]
    fn stems_and_variants() {
        assert_eq!(russian_stem("машины"), "машин");
        assert_eq!(russian_stem("вм"), "вм");
        let variants = variants("перезагрузка");
        assert!(variants.contains(&"restart".to_owned()), "{variants:?}");
        assert!(super::variants("servers").contains(&"server".to_owned()));
    }

    #[test]
    fn english_and_russian_queries() {
        assert_eq!(first("restart vm"), "restart_vm");
        assert_eq!(first("перезагрузить машину"), "restart_vm");
        assert_eq!(first("переустановка"), "reinstall_vm");
        assert_eq!(first("удалить сервер"), "delete_server");
        assert_eq!(first("платежи"), "list_payments");
        assert_eq!(first("пополнить баланс"), "create_payment");
        assert_eq!(first("события машины"), "list_vm_events");
        assert_eq!(first("метрики"), "get_vm_metrics");
        assert_eq!(first("ip адреса сервера"), "list_server_ips");
        assert_eq!(first("тарифы"), "list_tariffs");
        assert_eq!(first("vds.delete"), "delete_server");
        assert!(rank("zzzqqq", None).is_empty());
    }

    #[test]
    fn results_show_registration_and_what_enables_it() {
        let read = registry(AccessLevel::Read, None);
        let result = run(json!({"query": "restart vm", "limit": 3}), &read).unwrap();
        let top = &result["results"][0];
        assert_eq!(top["tool_name"], "restart_vm");
        assert_eq!(top["access"], "write");
        assert_eq!(top["registered"], false);
        assert_eq!(
            top["enable_with"],
            "`write` access for the server's profile (`vds-sh-mcp ui`)"
        );
        assert_eq!(top["required_params"], json!(["elid", "uuid"]));

        let billing = registry(AccessLevel::Read, Some(&["billing"]));
        let result = run(json!({"query": "list servers"}), &billing).unwrap();
        let top = &result["results"][0];
        assert_eq!(top["tool_name"], "list_servers");
        assert_eq!(top["registered"], false);
        assert!(top["note"].as_str().unwrap().contains("api_request"));

        let result = run(json!({"query": "payments"}), &billing).unwrap();
        assert_eq!(result["results"][0]["registered"], true);
        assert!(result["results"][0].get("enable_with").is_none());
    }

    #[test]
    fn tool_name_and_toolset_modes() {
        let read = registry(AccessLevel::Read, None);
        let result = run(json!({"tool_name": "reinstall_vm"}), &read).unwrap();
        assert_eq!(result["confirm"], true);
        assert_eq!(result["access"], "destructive");
        assert_eq!(result["input_schema"]["type"], "object");
        assert!(result["input_schema"]["properties"]["confirm"].is_object());
        assert_eq!(
            result["api_request"]["path"],
            "/virtual_machines/{uuid}/reinstall"
        );
        // Прежнее имя тоже находится.
        let result = run(json!({"tool_name": "vm-restart"}), &read).unwrap();
        assert_eq!(result["tool_name"], "restart_vm");
        let err = run(json!({"tool_name": "restart"}), &read).unwrap_err();
        assert!(err.message().contains("restart_vm"), "{err}");

        let result = run(json!({"toolset": "billing"}), &read).unwrap();
        assert!(
            result["results"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["toolset"] == "billing")
        );
        let err = run(json!({"toolset": "x"}), &read).unwrap_err();
        assert!(err.message().contains("unknown toolset"), "{err}");
    }

    #[test]
    fn argument_errors() {
        let read = registry(AccessLevel::Read, None);
        for (value, expected) in [
            (json!({}), "pass `query`"),
            (
                json!({"query": "x", "tool_name": "get_vm"}),
                "mutually exclusive",
            ),
            (json!({"query": 1}), "must be a string"),
            (json!({"q": "x"}), "unknown argument(s) `q`"),
            (json!({"query": "vm", "limit": 0}), "`limit`"),
        ] {
            let err = run(value.clone(), &read).unwrap_err();
            assert!(err.message().contains(expected), "{value}: {err}");
        }
        let result = run(json!({"query": "vm", "limit": 1}), &read).unwrap();
        assert_eq!(result["returned"], 1);
        assert!(result["note"].is_string());
    }

    #[test]
    fn tool_is_read_only() {
        let tool = api_search_tool();
        assert_eq!(
            tool.annotations.as_ref().and_then(|a| a.read_only_hint),
            Some(true)
        );
    }
}
