//! Учётные данные кабинета vds.sh и их хранение по профилям.
//!
//! Один профиль — один аккаунт vds.sh: логин и пароль существуют только в системном
//! хранилище (Keychain на macOS, Credential Manager на Windows, Secret Service на Linux).
//! Их нет ни в переменных окружения, ни в `.env`, ни в аргументах CLI и MCP-инструментов:
//! записывают их только команды `vds-sh-mcp auth login` и `vds-sh-mcp connect` (скрытый
//! ввод в терминале).
//!
//! В одной записи хранилища лежит JSON `{"login": ..., "password": ...}`; учётная запись —
//! `credentials:<профиль>` сервиса [`KEYRING_SERVICE`]. Двоеточий в именах профилей нет,
//! поэтому такая запись не совпадёт с другими записями профиля, которые появятся позже.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// Имя сервиса записей в Keychain / Credential Manager / Secret Service.
pub const KEYRING_SERVICE: &str = "dev.filipov.vds-sh-mcp";

/// Префикс учётной записи с учётными данными профиля: `credentials:<профиль>`.
pub const CREDENTIALS_PREFIX: &str = "credentials:";

/// Учётная запись учётных данных профиля в системном хранилище.
pub fn credentials_account(profile: &str) -> String {
    format!("{CREDENTIALS_PREFIX}{profile}")
}

/// Системное хранилище на этой платформе — Secret Service (D-Bus). На Linux keyring
/// работает только через него, и «хранилище недоступно» там почти всегда означает, что
/// в сессии нет демона Secret Service.
const USES_SECRET_SERVICE: bool = cfg!(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd"
));

/// Подсказка для Linux без Secret Service.
const SECRET_SERVICE_HINT: &str = "no Secret Service (org.freedesktop.secrets) is available \
on the D-Bus session bus. vds-sh-mcp stores credentials only in the system keychain. Run it \
in a desktop session with a keyring daemon (GNOME Keyring, KDE Wallet, KeePassXC with Secret \
Service integration). On a headless machine start a session bus and an unlocked keyring \
first, for example: dbus-run-session -- sh, then inside it gnome-keyring-daemon --unlock \
--components=secrets (reads the keyring password from stdin)";

/// Логин и пароль кабинета vds.sh.
///
/// `Debug` и `Display` не раскрывают значения, чтобы учётные данные не попали в логи
/// и ошибки.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VdsCredentials {
    login: String,
    password: String,
}

impl VdsCredentials {
    pub fn new(login: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            login: login.into(),
            password: password.into(),
        }
    }

    /// Логин кабинета.
    pub fn login(&self) -> &str {
        &self.login
    }

    /// Пароль кабинета. Использовать только для `func=auth` и записи в хранилище.
    pub fn password(&self) -> &str {
        &self.password
    }
}

impl fmt::Debug for VdsCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VdsCredentials(***)")
    }
}

impl fmt::Display for VdsCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Ошибка доступа к хранилищу учётных данных.
///
/// Значения логина и пароля в текстах ошибок не раскрываются: `BadEncoding` содержит
/// байты сохранённой записи, поэтому в текст они не выводятся.
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    /// Запись есть, но не разбирается (её изменили не через vds-sh-mcp).
    #[error(
        "the stored credentials of profile `{profile}` are damaged; store them again \
         with `vds-sh-mcp auth login --profile {profile}`"
    )]
    Damaged { profile: String },
    /// Системное хранилище недоступно (нет демона, сессии или доступа).
    #[error("the system keychain is not available: {0}")]
    Unavailable(String),
    #[error("system keychain error: {0}")]
    Backend(String),
}

/// Хранилище учётных данных по профилям.
pub trait CredentialStore: Send + Sync {
    /// Учётные данные профиля; записи нет — `None`.
    fn load(&self, profile: &str) -> Result<Option<VdsCredentials>, CredentialError>;
    fn save(&self, profile: &str, credentials: &VdsCredentials) -> Result<(), CredentialError>;
    /// Удаление отсутствующей записи — не ошибка.
    fn delete(&self, profile: &str) -> Result<(), CredentialError>;
}

/// Хранилище на базе системного keyring (Keychain на macOS, Credential Manager на Windows,
/// Secret Service на Linux).
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringStore;

impl KeyringStore {
    fn entry(profile: &str) -> Result<keyring::Entry, CredentialError> {
        keyring::Entry::new(KEYRING_SERVICE, &credentials_account(profile))
            .map_err(|err| map_error(profile, err))
    }
}

/// Переводит ошибку keyring в [`CredentialError`].
fn map_error(profile: &str, err: keyring::Error) -> CredentialError {
    map_error_for(profile, err, USES_SECRET_SERVICE)
}

/// [`map_error`] с явной платформой: так подсказку для Secret Service можно проверить
/// в тестах на любой ОС.
fn map_error_for(profile: &str, err: keyring::Error, secret_service: bool) -> CredentialError {
    match err {
        // `BadEncoding` содержит байты сохранённого значения — их не выводим.
        keyring::Error::BadEncoding(_) => CredentialError::Damaged {
            profile: profile.to_owned(),
        },
        // Нет сессионной шины D-Bus, нет демона Secret Service или хранилище заблокировано.
        keyring::Error::NoStorageAccess(details) | keyring::Error::PlatformFailure(details)
            if secret_service =>
        {
            CredentialError::Unavailable(format!("{SECRET_SERVICE_HINT}. Details: {details}"))
        }
        keyring::Error::NoStorageAccess(details) => {
            CredentialError::Unavailable(details.to_string())
        }
        other => CredentialError::Backend(other.to_string()),
    }
}

impl CredentialStore for KeyringStore {
    fn load(&self, profile: &str) -> Result<Option<VdsCredentials>, CredentialError> {
        let stored = match Self::entry(profile)?.get_password() {
            Ok(stored) => stored,
            // Записи нет — учётные данные ещё не заданы в TUI.
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(err) => return Err(map_error(profile, err)),
        };
        // Само значение записи — JSON; в текст ошибки оно не попадает.
        serde_json::from_str(&stored)
            .map(Some)
            .map_err(|_| CredentialError::Damaged {
                profile: profile.to_owned(),
            })
    }

    fn save(&self, profile: &str, credentials: &VdsCredentials) -> Result<(), CredentialError> {
        let stored = serde_json::to_string(credentials)
            .map_err(|_| CredentialError::Backend("the credentials cannot be serialized".into()))?;
        Self::entry(profile)?
            .set_password(&stored)
            .map_err(|err| map_error(profile, err))
    }

    fn delete(&self, profile: &str) -> Result<(), CredentialError> {
        match Self::entry(profile)?.delete_credential() {
            Ok(()) => Ok(()),
            // Удаление отсутствующей записи — не ошибка.
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(map_error(profile, err)),
        }
    }
}

/// Хранилище в памяти для тестов: системный keychain в автотестах не используется.
#[derive(Debug, Default)]
pub struct InMemoryStore {
    entries: Mutex<HashMap<String, VdsCredentials>>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<MutexGuard<'_, HashMap<String, VdsCredentials>>, CredentialError> {
        self.entries.lock().map_err(|_| {
            CredentialError::Backend("the in-memory credential store is poisoned".into())
        })
    }
}

impl CredentialStore for InMemoryStore {
    fn load(&self, profile: &str) -> Result<Option<VdsCredentials>, CredentialError> {
        Ok(self.lock()?.get(profile).cloned())
    }

    fn save(&self, profile: &str, credentials: &VdsCredentials) -> Result<(), CredentialError> {
        self.lock()?.insert(profile.to_owned(), credentials.clone());
        Ok(())
    }

    fn delete(&self, profile: &str) -> Result<(), CredentialError> {
        self.lock()?.remove(profile);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_hide_values() {
        let credentials = VdsCredentials::new("tester", "test-password-LEAKCHECK-1");
        assert_eq!(format!("{credentials:?}"), "VdsCredentials(***)");
        assert_eq!(format!("{credentials}"), "***");
        assert_eq!(credentials.login(), "tester");
        assert_eq!(credentials.password(), "test-password-LEAKCHECK-1");
    }

    #[test]
    fn memory_store_round_trip() {
        let store = InMemoryStore::new();
        assert_eq!(store.load("default").unwrap(), None);

        store
            .save(
                "default",
                &VdsCredentials::new("user-one@example.com", "pw-1"),
            )
            .unwrap();
        store
            .save("work", &VdsCredentials::new("user-two@example.com", "pw-2"))
            .unwrap();
        assert_eq!(store.load("default").unwrap().unwrap().password(), "pw-1");
        assert_eq!(
            store.load("work").unwrap().unwrap().login(),
            "user-two@example.com"
        );

        store
            .save(
                "default",
                &VdsCredentials::new("user-three@example.com", "pw-3"),
            )
            .unwrap();
        assert_eq!(
            store.load("default").unwrap().unwrap().login(),
            "user-three@example.com"
        );

        store.delete("default").unwrap();
        assert_eq!(store.load("default").unwrap(), None);
        // Изоляция профилей: удаление одного профиля не задевает другой.
        assert_eq!(store.load("work").unwrap().unwrap().password(), "pw-2");
        // Удаление отсутствующей записи — не ошибка.
        store.delete("default").unwrap();
    }

    #[test]
    fn stored_record_is_per_profile_json() {
        assert_eq!(credentials_account("default"), "credentials:default");

        // В записи хранилища лежит JSON с логином и паролем, он разбирается обратно.
        let credentials = VdsCredentials::new("tester@example.com", "test-password-LEAKCHECK-2");
        let stored = serde_json::to_string(&credentials).unwrap();
        assert!(stored.contains("tester@example.com"));
        assert!(stored.contains("test-password-LEAKCHECK-2"));
        let parsed: VdsCredentials = serde_json::from_str(&stored).unwrap();
        assert_eq!(parsed, credentials);
    }

    #[test]
    fn keyring_errors_are_mapped_without_values() {
        // Значение записи с битой кодировкой в текст ошибки не попадает.
        let err = map_error_for(
            "p",
            keyring::Error::BadEncoding(b"secret-bytes".to_vec()),
            false,
        );
        assert!(
            matches!(err, CredentialError::Damaged { ref profile } if profile == "p"),
            "{err:?}"
        );
        assert!(!err.to_string().contains("secret"), "{err}");

        // Нет системного хранилища на Secret Service — ошибка с подсказкой.
        let err = map_error_for(
            "p",
            keyring::Error::PlatformFailure("no session bus".into()),
            true,
        );
        assert!(matches!(err, CredentialError::Unavailable(_)), "{err:?}");
        let text = err.to_string();
        assert!(text.contains("Secret Service"), "{text}");
        assert!(text.contains("dbus-run-session"), "{text}");
        assert!(text.contains("no session bus"), "{text}");

        // На macOS и Windows подсказки про D-Bus нет.
        let err = map_error_for("p", keyring::Error::NoStorageAccess("locked".into()), true);
        assert!(matches!(err, CredentialError::Unavailable(_)), "{err:?}");
        assert!(err.to_string().contains("Secret Service"), "{err}");
        let err = map_error_for("p", keyring::Error::PlatformFailure("denied".into()), false);
        assert!(matches!(err, CredentialError::Backend(_)), "{err:?}");
        assert!(!err.to_string().contains("Secret Service"), "{err}");
    }

    /// Проверка с настоящим системным хранилищем: запускать вручную
    /// (`cargo test -p vds-sh-api -- --ignored`).
    #[test]
    #[ignore = "touches the real system keychain"]
    fn keyring_store_round_trip() {
        let store = KeyringStore;
        let profile = "vds-sh-mcp-test-profile";
        let credentials = VdsCredentials::new("tester", "test-password-LEAKCHECK-3");
        store.delete(profile).unwrap();
        assert_eq!(store.load(profile).unwrap(), None);
        store.save(profile, &credentials).unwrap();
        assert_eq!(store.load(profile).unwrap(), Some(credentials));
        store.delete(profile).unwrap();
        assert_eq!(store.load(profile).unwrap(), None);
    }
}
