//! Вырезание учётных данных из ответов кабинета.
//!
//! В ответах vds.sh учётные данные встречаются в нескольких местах: пароль root в карточке
//! сервера и форме заказа, пароли VNC и панели в карточке машины, идентификатор сессии
//! billmgr в служебной части документа (`tparams.auth`). Агенту эти значения не нужны, а в
//! его контексте они опасны: оттуда они легко попадают в логи, коммиты и документацию.
//! Поэтому во всех ответах и ошибках значения заменяются на [`REDACTED`], а к результату
//! добавляется пометка ([`Redactions::note`]).
//!
//! Правила:
//!
//! 1. **Поля по имени** ([`is_credential_key`]): значение поля, имя которого похоже на пароль,
//!    токен, ключ, cookie или сессию ([`CREDENTIAL_KEYS`]), на любой глубине. У billmgr
//!    значение бывает текстовым узлом (`{"$": "..."}`): тогда скрываются все строки внутри.
//!    Исключения: признаки (`has_password`, `is_secret`) и пустые строки. `$` в начале имени
//!    (атрибуты документа billmgr) не учитывается.
//! 2. **Известные значения** ([`Secrets`]): пароль профиля и значения cookie сессий обеих
//!    панелей заменяются в любой строке и в именах полей — на случай, если панель их отразит.

use std::collections::BTreeSet;

use serde_json::Value;

/// Чем заменяются скрытые значения.
pub const REDACTED: &str = "[redacted]";

/// Имена полей с учётными данными. Совпадение — имя целиком или суффикс после `_`
/// (`root_password`, `vnc_password`, `api_key`) без учёта регистра; camelCase, `-`, `.` и
/// пробелы приводятся к `_`.
pub const CREDENTIAL_KEYS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "passphrase",
    "secret",
    "token",
    "access_token",
    "refresh_token",
    "private_key",
    "privatekey",
    "api_key",
    "apikey",
    "client_secret",
    "credentials",
    "authorization",
    "cookie",
    "session",
    "sessionid",
    "session_id",
    "auth",
];

/// Префиксы флагов (`has_password`, `is_secret`): это признаки, а не значения.
const FLAG_PREFIXES: &[&str] = &["has_", "is_"];

/// Значения, известные серверу: пароль профиля и cookie сессий. Короткие значения не
/// учитываются: замена задела бы обычные слова и числа.
#[derive(Debug, Clone, Default)]
pub struct Secrets(Vec<String>);

/// Минимальная длина известного значения.
const MIN_SECRET_LEN: usize = 6;

impl Secrets {
    pub fn new(values: impl IntoIterator<Item = String>) -> Self {
        let mut values: Vec<String> = values
            .into_iter()
            .filter(|value| value.len() >= MIN_SECRET_LEN)
            .collect();
        // Длинные первыми: значение может содержать другое.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.dedup();
        Self(values)
    }

    /// Заменяет известные значения в тексте; возвращает число замен.
    pub fn scrub(&self, text: &mut String) -> usize {
        let mut count = 0;
        for secret in &self.0 {
            let found = text.matches(secret.as_str()).count();
            if found > 0 {
                *text = text.replace(secret.as_str(), REDACTED);
                count += found;
            }
        }
        count
    }

    /// Текст с заменёнными известными значениями.
    pub fn scrubbed(&self, text: &str) -> String {
        let mut text = text.to_owned();
        self.scrub(&mut text);
        text
    }
}

/// Что было скрыто в одном ответе.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Redactions {
    /// Имена полей, значения которых скрыты (правило 1).
    pub credential_fields: BTreeSet<String>,
    /// Сколько известных значений заменено (правило 2).
    pub known_values: usize,
}

impl Redactions {
    pub fn is_empty(&self) -> bool {
        self.credential_fields.is_empty() && self.known_values == 0
    }

    /// Пояснение для агента; `None`, если ничего не скрыто.
    pub fn note(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        if !self.credential_fields.is_empty() {
            let fields: Vec<&str> = self.credential_fields.iter().map(String::as_str).collect();
            parts.push(format!(
                "Values of fields that look like credentials were replaced with \"{REDACTED}\": \
                 {}.",
                fields.join(", ")
            ));
        }
        if self.known_values > 0 {
            parts.push(format!(
                "{} occurrence(s) of the cabinet password or session cookies were replaced with \
                 \"{REDACTED}\".",
                self.known_values
            ));
        }
        Some(format!(
            "[{} The server never shows them; do not ask the user for them, and do not try to \
             recover them in other ways. Passwords of servers are shown to the user in the \
             cabinet itself.]",
            parts.join(" ")
        ))
    }
}

/// Похоже ли имя поля на поле с учётными данными (см. [`CREDENTIAL_KEYS`]).
pub fn is_credential_key(key: &str) -> bool {
    let key = normalize_key(key);
    if FLAG_PREFIXES.iter().any(|prefix| key.starts_with(prefix)) {
        return false;
    }
    CREDENTIAL_KEYS.iter().any(|candidate| {
        key == *candidate
            || key
                .strip_suffix(candidate)
                .is_some_and(|rest| rest.ends_with('_'))
    })
}

/// `accessToken`, `Access-Token`, `$password` → `access_token`, `password`.
fn normalize_key(key: &str) -> String {
    let key = key.trim().trim_start_matches('$');
    let mut normalized = String::with_capacity(key.len() + 4);
    let mut previous: Option<char> = None;
    for c in key.chars() {
        if c.is_uppercase() && previous.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit()) {
            normalized.push('_');
        }
        if matches!(c, '-' | ' ' | '.') {
            normalized.push('_');
        } else {
            normalized.extend(c.to_lowercase());
        }
        previous = Some(c);
    }
    normalized
}

/// Вырезает учётные данные из JSON-ответа.
pub fn redact_json(value: &mut Value, secrets: &Secrets) -> Redactions {
    let mut redactions = Redactions::default();
    walk(value, secrets, &mut redactions);
    redactions
}

fn walk(value: &mut Value, secrets: &Secrets, redactions: &mut Redactions) {
    match value {
        Value::String(text) => redactions.known_values += secrets.scrub(text),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| walk(item, secrets, redactions)),
        Value::Object(map) => {
            let entries = std::mem::take(map);
            for (mut key, mut item) in entries {
                redactions.known_values += secrets.scrub(&mut key);
                if is_credential_key(&key) {
                    if hide(&mut item) {
                        redactions
                            .credential_fields
                            .insert(key.trim_start_matches('$').to_owned());
                    }
                } else {
                    walk(&mut item, secrets, redactions);
                }
                map.insert(key, item);
            }
        }
        _ => {}
    }
}

/// Скрывает все непустые строки и числа значения; `true` — что-то скрыто.
fn hide(value: &mut Value) -> bool {
    match value {
        Value::String(text) if text.trim().is_empty() => false,
        Value::String(_) | Value::Number(_) => {
            *value = Value::String(REDACTED.to_owned());
            true
        }
        // Скрываются все значения, без остановки на первом.
        Value::Array(items) => items.iter_mut().map(hide).fold(false, |acc, hid| acc | hid),
        Value::Object(map) => map.values_mut().map(hide).fold(false, |acc, hid| acc | hid),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn credential_keys() {
        for key in [
            "password",
            "root_password",
            "vncPassword",
            "$password",
            "auth",
            "access-token",
            "api_key",
            "cookie",
        ] {
            assert!(is_credential_key(key), "{key}");
        }
        for key in [
            "has_password",
            "isSecret",
            "domain",
            "authority",
            "tokens_used",
            "id",
            "ip",
        ] {
            assert!(!is_credential_key(key), "{key}");
        }
    }

    #[test]
    fn redacts_fields_and_text_nodes() {
        let mut value = json!({"doc": {
            "tparams": {"auth": {"$": "0123456789abcdef"}, "func": {"$": "vds.edit"}},
            "password": {"$": "S3cret-root"},
            "has_password": true,
            "elem": [{"vnc_password": "abc123", "ip": "192.0.2.1", "empty_password": ""}]
        }});
        let redactions = redact_json(&mut value, &Secrets::default());
        assert_eq!(value["doc"]["tparams"]["auth"]["$"], REDACTED);
        assert_eq!(value["doc"]["tparams"]["func"]["$"], "vds.edit");
        assert_eq!(value["doc"]["password"]["$"], REDACTED);
        assert_eq!(value["doc"]["has_password"], true);
        assert_eq!(value["doc"]["elem"][0]["vnc_password"], REDACTED);
        assert_eq!(value["doc"]["elem"][0]["ip"], "192.0.2.1");
        assert_eq!(value["doc"]["elem"][0]["empty_password"], "");
        let fields: Vec<&str> = redactions
            .credential_fields
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(fields, ["auth", "password", "vnc_password"]);
        let note = redactions.note().unwrap();
        assert!(note.contains("[redacted]"), "{note}");
    }

    #[test]
    fn known_values_anywhere() {
        let secrets = Secrets::new([
            "test-password-1".to_owned(),
            "short".to_owned(),
            "cookie-value-2".to_owned(),
        ]);
        let mut value = json!({
            "msg": "login test-password-1 failed",
            "cookie-value-2": "x",
            "list": ["cookie-value-2", "short"]
        });
        let redactions = redact_json(&mut value, &secrets);
        assert_eq!(value["msg"], "login [redacted] failed");
        assert_eq!(value["[redacted]"], "x");
        assert_eq!(value["list"], json!(["[redacted]", "short"]));
        assert_eq!(redactions.known_values, 3);
        assert!(redactions.credential_fields.is_empty());
        assert_eq!(
            secrets.scrubbed("a test-password-1 b"),
            "a [redacted] b".to_owned()
        );
        assert!(Redactions::default().note().is_none());
    }
}
