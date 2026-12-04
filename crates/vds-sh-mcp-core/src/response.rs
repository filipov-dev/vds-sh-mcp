//! Представление ответа кабинета в результате инструмента.
//!
//! Порядок обработки ([`render`]): вырезание учётных данных → постраничная выдача →
//! сохранение в файл (`save_to`) или фильтр `jq` → предел размера → обёртка
//! `{"result", "pagination"}` → пометка о вырезанных значениях. Фильтр получает уже
//! очищенный ответ, поэтому никакой фильтр не видит пароля, cookie и токенов.

use std::path::PathBuf;

use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::jq::{JqFilter, JqRunner};
use crate::redact::{Secrets, redact_json};

/// Параметр номера страницы списков billmgr.
pub const PAGE_PARAM: &str = "p_num";

/// Обрезает текст до `max` байт по границе символа. `true` — текст был обрезан.
pub fn truncate_text(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

/// Успешный результат инструмента.
pub fn success(text: String) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

/// Результат инструмента с `isError: true`.
pub fn failure(err: &ToolError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(err.message())])
}

/// Как агенту запросить следующую страницу списка.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NextPage {
    /// У инструмента есть аргумент `p_num`.
    #[default]
    Argument,
    /// `api_request`: номер страницы — в `query.p_num`.
    ApiRequestQuery,
    /// У инструмента нет `p_num`: следующую страницу функции даёт только `api_request`.
    ViaApiRequest { func: &'static str },
}

/// Что сделать с ответом: фильтр или файл (не оба сразу) и предел размера.
#[derive(Debug, Clone, Default)]
pub struct Output {
    pub jq: Option<JqFilter>,
    /// Как запросить следующую страницу.
    pub next_page: NextPage,
    /// Проверенный путь файла для `save_to` (см. [`crate::files::FilePolicy::check_write`]).
    pub save_to: Option<PathBuf>,
    /// Наибольший размер ответа агенту, байт.
    pub max_bytes: usize,
}

/// Постраничная выдача billmgr: номер страницы, размер, всего элементов.
///
/// Списки биллинга отвечают документом с полями `p_num`, `p_cnt` и `p_elems` (числом,
/// строкой или текстовым узлом `{"$": "..."}`), на верхнем уровне или в `doc`.
pub fn pagination(value: &Value, next_page: NextPage) -> Option<Value> {
    let doc = value
        .get("doc")
        .filter(|doc| doc.is_object())
        .unwrap_or(value);
    let number = |name: &str| -> Option<u64> {
        let field = doc.get(name)?;
        let field = field.get("$").unwrap_or(field);
        match field {
            Value::Number(number) => number.as_u64(),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        }
    };
    let page = number(PAGE_PARAM)?.max(1);
    let size = number("p_cnt").filter(|size| *size > 0)?;
    let total = number("p_elems")?;
    let pages = total.div_ceil(size).max(1);
    let mut out = Map::new();
    out.insert("page".into(), json!(page));
    out.insert("page_size".into(), json!(size));
    out.insert("total".into(), json!(total));
    out.insert("pages".into(), json!(pages));
    if page < pages {
        out.insert("next_page".into(), json!(page + 1));
        match next_page {
            NextPage::Argument => {
                out.insert("pass_as".into(), json!(PAGE_PARAM));
            }
            NextPage::ApiRequestQuery => {
                out.insert("pass_as".into(), json!(format!("query.{PAGE_PARAM}")));
            }
            NextPage::ViaApiRequest { func } => {
                out.insert(
                    "how".into(),
                    json!(format!(
                        "this tool has no `{PAGE_PARAM}` argument: call `api_request` with \
                         `method: GET`, `path: /billmgr` and `query` with `func: {func}`, the \
                         same parameters and `{PAGE_PARAM}` set to `next_page`"
                    )),
                );
            }
        }
    }
    Some(Value::Object(out))
}

/// Превращает ответ кабинета в текст для агента (см. описание модуля).
///
/// Ошибки после запроса говорят, что запрос уже выполнен: если это была запись, агент не
/// должен повторять её из-за ошибки фильтра или файла.
pub async fn render(
    mut value: Value,
    secrets: &Secrets,
    output: &Output,
    runner: &JqRunner,
) -> Result<String, ToolError> {
    let redactions = redact_json(&mut value, secrets);
    let pages = pagination(&value, output.next_page);
    let after_request = |problem: String| {
        ToolError::new(format!(
            "the cabinet request succeeded, but {problem}. Repeating a request that changes \
             data would apply the change again"
        ))
    };
    let text = if let Some(path) = &output.save_to {
        save(path, &value)
            .await
            .map_err(|err| after_request(format!("the response was not saved: {err}")))?
    } else if let Some(filter) = &output.jq {
        let result = runner
            .run(filter, value, output.max_bytes)
            .await
            .map_err(|err| {
                after_request(format!("the `jq` filter failed: {err}. Fix the filter"))
            })?;
        if result.truncated {
            return Err(after_request(format!(
                "the filtered result is larger than {} bytes; select fewer fields or items with \
                 the filter",
                output.max_bytes
            )));
        }
        result.text
    } else {
        let text = value.to_string();
        if text.len() > output.max_bytes {
            return Err(after_request(format!(
                "the response is larger than the server's limit of {} bytes, so it was not \
                 returned. Select less with a `jq` filter, read it page by page, or save it to a \
                 file with `save_to`",
                output.max_bytes
            )));
        }
        text
    };
    let mut text = match pages {
        // Результат — компактный JSON целиком, поэтому склейка даёт валидный JSON.
        Some(pages) => format!("{{\"result\":{text},\"pagination\":{pages}}}"),
        None => text,
    };
    if let Some(note) = redactions.note() {
        text.push_str("\n\n");
        text.push_str(&note);
    }
    Ok(text)
}

/// Записывает ответ в файл (JSON с отступами) и возвращает `{"saved_to", "bytes"}`. Файл
/// создаётся заново: существующий не перезаписывается.
async fn save(path: &PathBuf, value: &Value) -> Result<String, String> {
    use tokio::io::AsyncWriteExt;

    let bytes = serde_json::to_vec_pretty(value).map_err(|err| err.to_string())?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(|err| format!("cannot create {}: {err}", path.display()))?;
    file.write_all(&bytes)
        .await
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    file.flush().await.map_err(|err| err.to_string())?;
    Ok(json!({"saved_to": path.display().to_string(), "bytes": bytes.len()}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(max_bytes: usize) -> Output {
        Output {
            max_bytes,
            ..Output::default()
        }
    }

    #[test]
    fn truncates_on_char_boundary() {
        let mut text = "ёёё".to_owned();
        assert!(truncate_text(&mut text, 3));
        assert_eq!(text, "ё");
        assert!(!truncate_text(&mut text, 10));
    }

    #[test]
    fn billmgr_pagination_from_text_nodes() {
        let value = json!({"doc": {
            "p_num": {"$": "1"}, "p_cnt": {"$": "2"}, "p_elems": {"$": "5"}, "elem": []
        }});
        assert_eq!(
            pagination(&value, NextPage::Argument),
            Some(json!({
                "page": 1, "page_size": 2, "total": 5, "pages": 3,
                "next_page": 2, "pass_as": "p_num"
            }))
        );
        let last = json!({"p_num": "3", "p_cnt": 2, "p_elems": "5"});
        assert_eq!(
            pagination(&last, NextPage::Argument)
                .unwrap()
                .get("next_page"),
            None
        );
        assert_eq!(pagination(&json!({"elem": []}), NextPage::Argument), None);
        // Без аргумента `p_num` у инструмента — подсказка через `api_request`.
        let pages = pagination(&value, NextPage::ViaApiRequest { func: "vds.edit" }).unwrap();
        assert_eq!(pages.get("pass_as"), None);
        assert!(pages["how"].as_str().unwrap().contains("func: vds.edit"));
        let pages = pagination(&value, NextPage::ApiRequestQuery).unwrap();
        assert_eq!(pages["pass_as"], "query.p_num");
    }

    #[tokio::test]
    async fn wraps_pages_and_rejects_large_responses() {
        let value = json!({"doc": {"p_num": "1", "p_cnt": "1", "p_elems": "2", "elem": [1]}});
        let text = render(
            value.clone(),
            &Secrets::default(),
            &output(1024),
            &JqRunner::in_process(),
        )
        .await
        .unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["pagination"]["next_page"], 2);
        assert_eq!(parsed["result"]["doc"]["elem"], json!([1]));

        let err = render(
            value,
            &Secrets::default(),
            &output(10),
            &JqRunner::in_process(),
        )
        .await
        .unwrap_err();
        assert!(err.message().contains("limit"), "{err}");
        assert!(err.message().contains("succeeded"), "{err}");
    }

    #[tokio::test]
    async fn filter_and_file() {
        let value = json!({"elem": [{"id": "1", "name": "a"}, {"id": "2", "name": "b"}]});
        let out = Output {
            jq: Some(JqFilter::parse("[.elem[].id]").unwrap()),
            ..output(1024)
        };
        let text = render(
            value.clone(),
            &Secrets::default(),
            &out,
            &JqRunner::in_process(),
        )
        .await
        .unwrap();
        assert_eq!(text, r#"["1","2"]"#);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.json");
        let out = Output {
            save_to: Some(path.clone()),
            ..output(10)
        };
        let text = render(
            value.clone(),
            &Secrets::default(),
            &out,
            &JqRunner::in_process(),
        )
        .await
        .unwrap();
        assert!(text.contains("saved_to"), "{text}");
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, value);
        // Существующий файл не перезаписывается.
        assert!(
            render(value, &Secrets::default(), &out, &JqRunner::in_process())
                .await
                .is_err()
        );
    }
}
