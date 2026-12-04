//! Проверки снимка спецификации через сгенерированную таблицу операций.
//!
//! Состав и атрибуты операций снимка фиксируются здесь: от них зависит реестр
//! MCP-инструментов и модель доступа. Ссылки операций на функции каталога и
//! наборы инструментов дополнительно проверяет сборка (`build.rs`).

use vds_sh_api::spec::{AccessLevel, Api, ParamLocation, find, operations, toolsets};

/// Внутренние функции (вход и открытие сессии VM-панели) инструментами не становятся.
#[test]
fn internal_funcs_are_not_operations() {
    assert!(!operations().is_empty());
    for func in ["logon", "auth", "gotoserver"] {
        assert!(
            operations().iter().all(|op| op.func != func),
            "{func} не должен становиться MCP-инструментом"
        );
    }
}

/// У каждой операции есть описания на обоих языках и имя в snake_case.
#[test]
fn every_operation_is_described() {
    for op in operations() {
        assert!(!op.summary.trim().is_empty(), "{}", op.func);
        assert!(!op.summary_ru.trim().is_empty(), "{}", op.func);
        assert!(
            op.tool_name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_'),
            "{}",
            op.tool_name
        );
    }
}

/// Разрушающие операции переустановки ОС и удаления сервера требуют подтверждения.
#[test]
fn destructive_operations_require_confirm() {
    for name in ["reinstall_vm", "delete_server"] {
        let op = find(name).unwrap_or_else(|| panic!("операции {name} нет"));
        assert_eq!(op.access, AccessLevel::Destructive, "{name}");
        assert!(op.confirm, "операция {name} должна требовать confirm: true");
    }
}

/// VM-операции ссылаются на путь с подстановкой uuid и параметр elid — он нужен
/// для открытия сессии панели.
#[test]
fn vm_operations_carry_elid_and_uuid_path() {
    for op in operations().iter().filter(|op| op.api == Api::Vm) {
        assert!(
            op.param("elid").is_some_and(|param| param.required),
            "у {} нет обязательного elid",
            op.func
        );
        if op.func != "vm.list" {
            assert!(op.path.contains("{uuid}"), "{}", op.path);
            assert_eq!(
                op.param("uuid").map(|param| param.location),
                Some(ParamLocation::Path)
            );
        }
    }
}

/// Каждая операция принадлежит существующему набору инструментов.
#[test]
fn every_operation_references_existing_toolset() {
    for op in operations() {
        assert!(
            toolsets().iter().any(|toolset| toolset.slug == op.toolset),
            "операция {}: набора {} нет",
            op.func,
            op.toolset
        );
    }
}
