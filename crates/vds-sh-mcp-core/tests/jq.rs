//! Фильтр `jq` в потоке процесса: результат, несколько значений, ошибки и предел размера.

use serde_json::json;
use vds_sh_mcp_core::JqRunner;
use vds_sh_mcp_core::jq::JqFilter;

#[tokio::test]
async fn filters_outputs_and_errors() {
    let runner = JqRunner::in_process();
    let input = json!({"doc": {"elem": [{"id": 1, "name": "a"}, {"id": 2, "name": "b"}]}});

    let filter = JqFilter::parse("[.doc.elem[] | .id]").unwrap();
    let out = runner.run(&filter, input.clone(), 1024).await.unwrap();
    assert_eq!(out.text, "[1,2]");
    assert!(!out.truncated);

    // Несколько значений — массив, ни одного — `[]`.
    let filter = JqFilter::parse(".doc.elem[] | .name").unwrap();
    let out = runner.run(&filter, input.clone(), 1024).await.unwrap();
    assert_eq!(out.text, r#"["a","b"]"#);
    let filter = JqFilter::parse("empty").unwrap();
    assert_eq!(
        runner.run(&filter, input.clone(), 1024).await.unwrap().text,
        "[]"
    );

    // Ошибка выполнения и предел размера.
    let filter = JqFilter::parse(r#"error("boom")"#).unwrap();
    assert!(runner.run(&filter, input.clone(), 1024).await.is_err());
    let filter = JqFilter::parse(".").unwrap();
    assert!(runner.run(&filter, input, 8).await.unwrap().truncated);

    // Окружение недоступно, синтаксис проверяется до запуска.
    assert!(JqFilter::parse("env").is_err());
    assert!(JqFilter::parse(".[[[").is_err());
    assert!(JqFilter::parse("").is_err());
}
