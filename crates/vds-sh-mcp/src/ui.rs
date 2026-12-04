//! Взаимодействие с пользователем в интерактивных командах (`auth login`, `connect`).
//!
//! Вынесено в трейт, чтобы сценарии можно было тестировать без терминала: тесты подставляют
//! [`testing::ScriptedUi`] с заранее заданными ответами, а настоящий терминал не открывается.

use std::io::{self, BufRead, Write};

/// Взаимодействие с пользователем.
pub trait Ui {
    /// Выводит строку пользователю.
    fn say(&mut self, line: &str);
    /// Скрытый ввод пароля: значение не отображается в терминале.
    fn read_password(&mut self, prompt: &str) -> io::Result<String>;
    /// Обычный (видимый) ввод строки, например логина.
    fn ask(&mut self, prompt: &str) -> io::Result<String>;
}

/// Терминал: вывод в stdout, пароль через `rpassword` (читает напрямую из TTY без эха).
#[derive(Debug, Default)]
pub struct TerminalUi;

impl Ui for TerminalUi {
    fn say(&mut self, line: &str) {
        println!("{line}");
    }

    fn read_password(&mut self, prompt: &str) -> io::Result<String> {
        rpassword::prompt_password(prompt)
    }

    fn ask(&mut self, prompt: &str) -> io::Result<String> {
        print!("{prompt}");
        io::stdout().flush()?;
        let mut answer = String::new();
        if io::stdin().lock().read_line(&mut answer)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "no answer on stdin",
            ));
        }
        Ok(answer.trim().to_owned())
    }
}

#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;

    use super::*;

    /// Сценарий ввода для тестов: заранее заданные пароли и ответы, весь вывод и все
    /// заданные вопросы сохраняются. Настоящий терминал не открывается.
    #[derive(Debug, Default)]
    pub struct ScriptedUi {
        /// Пароли для скрытого ввода, по порядку.
        pub passwords: VecDeque<String>,
        /// Ответы на видимые вопросы, по порядку.
        pub answers: VecDeque<String>,
        /// Всё, что сценарий вывел пользователю.
        pub output: Vec<String>,
        /// Заданные вопросы, по порядку.
        pub prompts: Vec<String>,
    }

    impl ScriptedUi {
        /// Весь вывод одной строкой.
        pub fn text(&self) -> String {
            self.output.join("\n")
        }

        /// Задавался ли вопрос с подсказкой, содержащей фрагмент.
        pub fn asked(&self, fragment: &str) -> bool {
            self.prompts.iter().any(|prompt| prompt.contains(fragment))
        }
    }

    impl Ui for ScriptedUi {
        fn say(&mut self, line: &str) {
            self.output.push(line.to_owned());
        }

        fn read_password(&mut self, prompt: &str) -> io::Result<String> {
            self.prompts.push(prompt.to_owned());
            self.passwords
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no password scripted"))
        }

        fn ask(&mut self, prompt: &str) -> io::Result<String> {
            self.prompts.push(prompt.to_owned());
            self.answers
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no answer scripted"))
        }
    }
}
