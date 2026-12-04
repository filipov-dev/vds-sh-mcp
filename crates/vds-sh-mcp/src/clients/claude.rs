//! Claude Code: регистрация через `claude mcp add`.
//!
//! Конфигурацию Claude Code (`~/.claude.json`, `.mcp.json`) напрямую не правим — только
//! через его CLI, чтобы не зависеть от внутреннего формата файлов и не задеть чужие записи.
//! Читаем её только до изменений ([`is_up_to_date`], [`mcp_kit::replacement`]), чтобы не
//! потерять переменные окружения готовой записи.

use std::io;
use std::process::Command;

use anyhow::{Context, bail};
use mcp_kit::registrations::ConfigPaths;
use mcp_kit::replacement::{self, ClaudeScope, NewEntry, Replacement};

use super::{IDENTITY, Scope, ServerSpec, is_own_command, shell_join};

/// Имя исполняемого файла Claude Code CLI.
pub const CLAUDE_PROGRAM: &str = "claude";

/// Результат внешней команды.
#[derive(Debug, Clone, Default)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Запуск внешних команд; в тестах подменяется записью вызовов.
pub trait CommandRunner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutput>;
}

/// Запуск через `std::process::Command`.
#[derive(Debug, Default)]
pub struct SystemRunner;

/// Запасное имя программы, если `program` не нашлась.
///
/// На Windows `Command` ищет в PATH только `<имя>.exe`, а установка Claude Code через npm
/// кладёт обёртку `claude.cmd` (нативный установщик — `claude.exe`, его находит первая
/// попытка). Rust экранирует аргументы для `.cmd` сам и отказывается запускать, если
/// безопасно экранировать нельзя. В других ОС и при других ошибках запасного имени нет.
fn windows_cmd_fallback(program: &str, windows: bool, err: &io::Error) -> Option<String> {
    (windows && err.kind() == io::ErrorKind::NotFound && !program.contains('.'))
        .then(|| format!("{program}.cmd"))
}

impl CommandRunner for SystemRunner {
    fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutput> {
        let output = match Command::new(program).args(args).output() {
            Err(err) => match windows_cmd_fallback(program, cfg!(windows), &err) {
                Some(fallback) => Command::new(fallback).args(args).output()?,
                None => return Err(err),
            },
            Ok(output) => output,
        };
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// Аргументы `claude mcp add --scope <scope> <name> -- <exe> serve --profile <p>`.
pub fn add_args(scope: Scope, spec: &ServerSpec) -> Vec<String> {
    let mut args = strings(&[
        "mcp",
        "add",
        "--scope",
        scope.as_str(),
        spec.name.as_str(),
        "--",
    ]);
    args.push(spec.command.clone());
    args.extend(spec.args.iter().cloned());
    args
}

/// Аргументы `claude mcp remove --scope <scope> <name>`.
pub fn remove_args(scope: Scope, name: &str) -> Vec<String> {
    strings(&["mcp", "remove", "--scope", scope.as_str(), name])
}

/// Аргументы `claude mcp get <name>`.
pub fn get_args(name: &str) -> Vec<String> {
    strings(&["mcp", "get", name])
}

fn display(args: &[String]) -> String {
    shell_join(std::iter::once(CLAUDE_PROGRAM).chain(args.iter().map(String::as_str)))
}

/// Проверяет, что Claude Code CLI доступен, до изменения конфигурации.
pub fn ensure_available(runner: &mut dyn CommandRunner) -> anyhow::Result<()> {
    match runner.run(CLAUDE_PROGRAM, &["--version".to_owned()]) {
        Ok(output) if output.success => Ok(()),
        Ok(output) => bail!(
            "`{CLAUDE_PROGRAM} --version` failed: {}",
            output.stderr.trim()
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => bail!(
            "Claude Code CLI `{CLAUDE_PROGRAM}` was not found in PATH; install Claude Code first"
        ),
        Err(err) => Err(err).context("failed to run Claude Code CLI"),
    }
}

/// Проверяет до любых изменений, что станет с записью, если заменить её на `spec`. `true` —
/// запись уже запускает эту команду, менять нечего.
///
/// [`register`] удаляет прежнюю свою запись целиком. Значения её переменных окружения
/// программа не читает и перенести не может, поэтому своя запись с переменными — ошибка.
/// Если файл с записью не читается, проверить её нельзя — это тоже ошибка.
pub fn is_up_to_date(paths: &ConfigPaths, scope: Scope, spec: &ServerSpec) -> anyhow::Result<bool> {
    let name = spec.name.as_str();
    let new = NewEntry {
        scope: match scope {
            Scope::User => ClaudeScope::User,
            Scope::Project => ClaudeScope::Project,
        },
        name,
        command: std::path::Path::new(&spec.command),
        args: &spec.args,
    };
    match replacement::check(paths, &IDENTITY, new) {
        Err(problem) => bail!(
            "cannot check whether Claude Code already has MCP server `{name}`: {problem}; nothing \
             was changed"
        ),
        Ok(Replacement::Allowed) => Ok(false),
        Ok(Replacement::UpToDate) => Ok(true),
        Ok(Replacement::LosesEnv(names)) => bail!(
            "MCP server `{name}` in Claude Code ({} scope) sets environment variables ({}), and \
             a new entry would lose them; nothing was changed. Change the command of the entry \
             by hand to `{}`",
            scope.as_str(),
            names.join(", "),
            spec.display(),
        ),
    }
}

/// Сообщение Claude Code о том, что сервер с таким именем уже есть.
fn already_exists(output: &CommandOutput) -> bool {
    let text = format!("{}\n{}", output.stdout, output.stderr).to_ascii_lowercase();
    text.contains("already exists")
}

/// Запускает ли существующая запись `vds-sh-mcp`: по строке `Command:` в выводе
/// `claude mcp get`. Если вывод не разобрать, запись считается чужой.
fn existing_is_own(output: &CommandOutput) -> bool {
    output.success
        && output.stdout.lines().any(|line| {
            line.trim()
                .strip_prefix("Command:")
                .is_some_and(|command| is_own_command(command.trim()))
        })
}

fn run_checked(runner: &mut dyn CommandRunner, args: &[String]) -> anyhow::Result<CommandOutput> {
    runner
        .run(CLAUDE_PROGRAM, args)
        .with_context(|| format!("failed to run `{}`", display(args)))
}

/// Регистрирует сервер в Claude Code: своя запись с тем же именем обновляется
/// (remove + add), чужая — не трогается, вместо неё понятная ошибка.
pub fn register(
    runner: &mut dyn CommandRunner,
    scope: Scope,
    spec: &ServerSpec,
) -> anyhow::Result<()> {
    let name = spec.name.as_str();
    let add = add_args(scope, spec);
    let output = run_checked(runner, &add)?;
    if output.success {
        return Ok(());
    }
    if !already_exists(&output) {
        bail!("`{}` failed: {}", display(&add), output.stderr.trim());
    }

    // Запись с этим именем уже есть: своя — обновляется, чужая — не заменяется.
    let remove = remove_args(scope, name);
    let existing = run_checked(runner, &get_args(name))?;
    if !existing_is_own(&existing) {
        bail!(
            "Claude Code already has another MCP server named `{name}`; it was not changed. \
             Remove it with `claude mcp remove --scope {scope} {name}` or rename this \
             registration",
            scope = scope.as_str()
        );
    }
    let output = run_checked(runner, &remove)?;
    if !output.success {
        bail!("`{}` failed: {}", display(&remove), output.stderr.trim());
    }
    let output = run_checked(runner, &add)?;
    if !output.success {
        bail!("`{}` failed: {}", display(&add), output.stderr.trim());
    }
    Ok(())
}

#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;

    use super::*;

    /// Записывает вызовы и возвращает заранее заданные результаты; `claude` не запускается.
    #[derive(Debug, Default)]
    pub struct FakeRunner {
        pub calls: Vec<Vec<String>>,
        pub results: VecDeque<CommandOutput>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&mut self, program: &str, args: &[String]) -> io::Result<CommandOutput> {
            assert_eq!(program, CLAUDE_PROGRAM);
            self.calls.push(args.to_vec());
            Ok(self.results.pop_front().unwrap_or(CommandOutput {
                success: true,
                ..Default::default()
            }))
        }
    }

    /// Ответ `claude mcp add`, когда сервер с таким именем уже есть.
    pub fn exists() -> CommandOutput {
        CommandOutput {
            success: false,
            stderr: "MCP server vds-sh already exists in user config".into(),
            ..Default::default()
        }
    }

    /// Ответ `claude mcp get` для записи с командой `command`.
    pub fn get_output(command: &str) -> CommandOutput {
        CommandOutput {
            success: true,
            stdout: format!(
                "vds-sh:\n  Scope: User config (available in all your projects)\n  \
                 Type: stdio\n  Command: {command}\n  Args: serve --profile default\n"
            ),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{FakeRunner, exists, get_output};
    use super::*;
    use crate::clients::TEST_EXE;

    fn spec() -> ServerSpec {
        ServerSpec {
            name: "vds-sh".into(),
            command: TEST_EXE.into(),
            args: vec!["serve".into(), "--profile".into(), "default".into()],
        }
    }

    #[test]
    fn windows_falls_back_to_cmd_wrapper() {
        let not_found = io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(
            windows_cmd_fallback(CLAUDE_PROGRAM, true, &not_found).as_deref(),
            Some("claude.cmd")
        );
        // Не Windows, другая ошибка или имя уже с расширением — без повтора.
        assert_eq!(
            windows_cmd_fallback(CLAUDE_PROGRAM, false, &not_found),
            None
        );
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(windows_cmd_fallback(CLAUDE_PROGRAM, true, &denied), None);
        assert_eq!(windows_cmd_fallback("claude.cmd", true, &not_found), None);
    }

    #[test]
    fn windows_paths_in_argv_and_get_output() {
        let exe = r"C:\Users\u\AppData\Local\Programs\vds-sh-mcp\vds-sh-mcp.exe";
        let spec = ServerSpec {
            command: exe.into(),
            ..spec()
        };
        // Путь уходит в argv одним аргументом, без кавычек и экранирования.
        let args = add_args(Scope::User, &spec);
        assert_eq!(args[6], exe);
        // Для показа путь с `\` берётся в кавычки, как в POSIX shell.
        assert!(display(&args).contains(&format!("-- '{exe}' serve")));
        // Запись с Windows-путём к vds-sh-mcp — своя, её можно заменить.
        assert!(existing_is_own(&get_output(exe)));
        assert!(existing_is_own(&get_output(r"C:\Tools\VDS-SH-MCP.EXE")));
        assert!(!existing_is_own(&get_output(
            r"C:\Program Files\nodejs\node.exe"
        )));
    }

    #[test]
    fn builds_argv() {
        assert_eq!(
            add_args(Scope::User, &spec()),
            [
                "mcp",
                "add",
                "--scope",
                "user",
                "vds-sh",
                "--",
                TEST_EXE,
                "serve",
                "--profile",
                "default"
            ]
        );
        assert_eq!(
            remove_args(Scope::Project, "vds-sh"),
            ["mcp", "remove", "--scope", "project", "vds-sh"]
        );
        assert_eq!(get_args("vds-sh"), ["mcp", "get", "vds-sh"]);
    }

    #[test]
    fn register_adds_entry_without_confirmation() {
        let mut runner = FakeRunner::default();
        register(&mut runner, Scope::User, &spec()).unwrap();
        assert_eq!(runner.calls, [add_args(Scope::User, &spec())]);
    }

    #[test]
    fn register_updates_own_entry_without_duplicates() {
        let mut runner = FakeRunner {
            results: [exists(), get_output(TEST_EXE)].into(),
            ..Default::default()
        };
        register(&mut runner, Scope::User, &spec()).unwrap();
        // Повторная регистрация: add → get → remove → add, без дублей.
        assert_eq!(
            runner.calls,
            [
                add_args(Scope::User, &spec()),
                get_args("vds-sh"),
                remove_args(Scope::User, "vds-sh"),
                add_args(Scope::User, &spec())
            ]
        );
    }

    #[test]
    fn foreign_entry_is_not_replaced() {
        let mut runner = FakeRunner {
            results: [exists(), get_output("node")].into(),
            ..Default::default()
        };
        let err = register(&mut runner, Scope::User, &spec()).unwrap_err();
        assert!(err.to_string().contains("another MCP server"), "{err}");
        assert!(err.to_string().contains("it was not changed"), "{err}");
        // Чужая запись не удалялась: только add и get.
        assert_eq!(
            runner.calls,
            [add_args(Scope::User, &spec()), get_args("vds-sh")]
        );
    }

    #[test]
    fn other_failures_are_errors() {
        let mut runner = FakeRunner {
            results: [CommandOutput {
                success: false,
                stderr: "boom".into(),
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        let err = register(&mut runner, Scope::User, &spec()).unwrap_err();
        assert!(err.to_string().contains("boom"));
        assert_eq!(runner.calls.len(), 1);
    }
}
