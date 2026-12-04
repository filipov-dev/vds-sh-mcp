//! Аргументы настоящим бинарником: удалённые флаги, справка и команды без сети.
//! Системное хранилище здесь не читается: каталог настроек временный, профиля нет.

use std::process::{Command, Output, Stdio};

/// Бинарник с пустым каталогом настроек и закрытым stdin.
fn run(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_vds-sh-mcp"))
        .args(args)
        .env("VDS_SH_MCP_CONFIG_DIR", dir.path())
        .env_remove("VDS_SH_MCP_PROFILE")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn removed_options_are_explained() {
    for args in [
        &["serve", "--profile", "default", "--allow-write"][..],
        &["serve", "--toolsets", "servers"][..],
        &["call", "--allow-destructive", "list_servers"][..],
        &["connect", "codex", "--allow-write"][..],
    ] {
        let output = run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains("vds-sh-mcp ui"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn help_lists_the_commands() {
    let output = run(&["--help"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    for command in ["serve", "call", "connect", "auth", "toolsets", "ui"] {
        assert!(stdout.contains(command), "{command}: {stdout}");
    }
    assert!(!stdout.contains("jq-worker"), "{stdout}");
}

#[test]
fn toolsets_are_listed() {
    let output = run(&["toolsets"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    for slug in ["servers", "billing", "orders"] {
        assert!(stdout.contains(slug), "{stdout}");
    }
}

#[test]
fn call_lists_read_only_tools_without_credentials() {
    let output = run(&["call"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("list_servers"), "{stdout}");
    assert!(stdout.contains("api_request"), "{stdout}");
    assert!(!stdout.contains("restart_vm"), "{stdout}");

    // Схема инструмента — без обращения к кабинету.
    let output = run(&["call", "--schema", "get_server"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("elid"), "{stdout}");
}

#[test]
fn ui_needs_a_terminal() {
    let output = run(&["ui"]);
    assert!(!output.status.success());
}
