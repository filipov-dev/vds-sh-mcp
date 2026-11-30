//! Проверки снимка спецификации через сгенерированные операции.
//!
//! Состав и атрибуты операций снимка фиксируются здесь: от них зависит реестр
//! MCP-инструментов и модель доступа. Ссылки операций на функции каталога и
//! наборы инструментов дополнительно проверяет сборка (`build.rs`).

use vds_sh_api::generated::operations;
use vds_sh_api::spec::load_overlay;

/// Аутентификация — внутренняя операция: в MCP-инструменты не превращается.
#[test]
fn auth_is_not_an_operation() {
    let operations = operations();
    assert!(!operations.is_empty());
    assert!(
        operations
            .iter()
            .all(|(operation, _)| operation.func != "auth"),
        "auth не должен становиться MCP-инструментом"
    );
}

/// У каждой операции непустое описание — оно становится описанием MCP-инструмента.
#[test]
fn every_operation_has_summary() {
    for (operation, _) in operations() {
        assert!(
            !operation.summary.trim().is_empty(),
            "пустое summary у операции {}",
            operation.func
        );
    }
}

/// Разрушающие операции переустановки ОС и удаления сервера требуют подтверждения.
#[test]
fn destructive_operations_require_confirm() {
    let operations = operations();
    for func in ["vm.reinstall", "vds.delete"] {
        let (operation, _) = operations
            .iter()
            .find(|(operation, _)| operation.func == func)
            .unwrap_or_else(|| panic!("операции {func} нет среди операций"));
        assert!(
            operation.confirm,
            "операция {func} должна требовать confirm: true"
        );
    }
}

/// Внутренние операции не попадают в инструменты: auth и gotoserver — служебные
/// функции обеих сущностей.
#[test]
fn internal_funcs_are_not_operations() {
    for func in ["auth", "gotoserver"] {
        assert!(
            operations()
                .iter()
                .all(|(operation, _)| operation.func != func),
            "{func} не должен становиться MCP-инструментом"
        );
    }
}

/// VM-операции ссылаются на путь с подстановкой uuid и параметр elid — он нужен
/// для открытия сессии панели.
#[test]
fn vm_operations_carry_elid_and_uuid_path() {
    for (operation, func) in operations() {
        if operation.func != "vm.list" && !operation.func.starts_with("vm.") {
            continue;
        }
        assert_eq!(func.api, vds_sh_api::spec::Api::Vm, "{}", operation.func);
        assert!(
            func.param("elid").is_some_and(|param| param.required),
            "у {} нет обязательного elid",
            operation.func
        );
        if operation.func != "vm.list" {
            assert!(
                func.path.contains("{uuid}"),
                "в пути {} нет подстановки uuid",
                func.path
            );
        }
    }
}

/// Каждая операция принадлежит существующему набору инструментов.
#[test]
fn every_operation_references_existing_toolset() {
    let overlay = load_overlay();
    let slugs: Vec<&str> = overlay
        .toolsets
        .iter()
        .map(|toolset| toolset.slug.as_str())
        .collect();
    for (operation, _) in operations() {
        let toolset = operation
            .toolset
            .as_deref()
            .unwrap_or_else(|| panic!("у операции {} нет набора инструментов", operation.func));
        assert!(
            slugs.contains(&toolset),
            "операция {}: набора {toolset} нет в дополнении",
            operation.func
        );
    }
}
