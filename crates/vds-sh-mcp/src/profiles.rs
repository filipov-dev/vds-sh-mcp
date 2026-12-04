//! Профили: настройки в `~/.config/vds-sh-mcp/profiles.toml`, учётные данные —
//! в системном хранилище под именем профиля (`vds-sh-api::credentials`).
//!
//! В файле профилей нет секретов: права ([`mcp_kit::ProfileAccess`]: уровень доступа и
//! каталоги `allow_path`), наборы инструментов и пределы сервера. Формат прежних версий
//! (`access` и `toolsets`) читается как есть: новые поля необязательные и не записываются,
//! пока не заданы. Настройки меняет `vds-sh-mcp ui`; `connect` и `auth login` создают профиль
//! с настройками по умолчанию (только чтение) и настройки существующего не трогают.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use mcp_kit::ProfileAccess;
use mcp_kit::settings::{Limits, ProfileConfig};
use serde::{Deserialize, Serialize};

/// Переменная окружения, которая переопределяет каталог конфигурации (нужна для тестов).
pub const CONFIG_DIR_ENV: &str = "VDS_SH_MCP_CONFIG_DIR";

/// Имя файла профилей в каталоге конфигурации.
pub const PROFILES_FILE: &str = "profiles.toml";

/// Профиль по умолчанию.
pub const DEFAULT_PROFILE: &str = "default";

/// Переменная окружения с профилем для `call` (`serve` её не читает).
pub const PROFILE_ENV: &str = "VDS_SH_MCP_PROFILE";

/// Максимальная длина имени профиля.
const MAX_PROFILE_LEN: usize = 64;

/// Каталог конфигурации: переменная окружения или стандартный каталог настроек.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV).filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("vds-sh-mcp")
}

/// Проверяет имя профиля: непустое, короткое, без разделителей пути и пробелов.
pub fn validate_profile_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() {
        bail!("profile name must not be empty");
    }
    if name.len() > MAX_PROFILE_LEN {
        bail!("profile name is too long (max {MAX_PROFILE_LEN} bytes)");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!(
            "profile name may contain ASCII letters, digits, `-` and `_` only: \
             invalid profile `{name}`"
        );
    }
    Ok(())
}

/// Настройки одного профиля. Секретов здесь нет.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    /// MCP-клиент, в котором зарегистрирован профиль (`claude-code`, `codex`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// Права профиля: уровень доступа и каталоги `allow_path`. На macOS права сверх
    /// чтения действуют только после одобрения владельцем.
    pub access: ProfileAccess,
    /// Включённые наборы инструментов; пусто — все.
    pub toolsets: Vec<String>,
    /// Таймаут одного запроса к кабинету, секунды.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Наибольший размер ответа агенту, байты.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<usize>,
    /// Фильтр логов в stderr.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_level: Option<String>,
}

impl Profile {
    /// Настройки сервера в общем формате mcp-kit. Пользовательских инструментов и наборов
    /// по запросу у vds-sh-mcp нет.
    pub fn config(&self) -> ProfileConfig {
        ProfileConfig {
            access: self.access.clone(),
            toolsets: self.toolsets.clone(),
            dynamic_toolsets: false,
            tools_file: Vec::new(),
            limits: Limits {
                timeout: self.timeout,
                max_response_bytes: self.max_response_bytes,
                log_level: self.log_level.clone(),
            },
        }
    }

    /// Записывает настройки сервера. Остальное (`client`) не меняется.
    pub fn set_config(&mut self, config: &ProfileConfig) {
        self.access = config.access.clone();
        self.toolsets = config.toolsets.clone();
        self.timeout = config.limits.timeout;
        self.max_response_bytes = config.limits.max_response_bytes;
        self.log_level = config.limits.log_level.clone();
    }
}

/// Содержимое `profiles.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProfilesDocument {
    profiles: BTreeMap<String, Profile>,
}

/// Файл профилей.
#[derive(Debug, Clone)]
pub struct ProfileRepo {
    dir: PathBuf,
}

impl ProfileRepo {
    /// Файл профилей в каталоге `dir`.
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
        }
    }

    /// Файл профилей в каталоге конфигурации пользователя.
    pub fn open_default() -> Self {
        Self::in_dir(config_dir())
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(PROFILES_FILE)
    }

    fn load(&self) -> anyhow::Result<ProfilesDocument> {
        let path = self.path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProfilesDocument::default());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        toml::from_str(&text).with_context(|| format!("cannot parse {}", path.display()))
    }

    /// Записывает файл: сначала во временный файл рядом, затем переименовывает, чтобы обрыв
    /// не оставил полупустой `profiles.toml`. Комментарии файла не сохраняются.
    fn save(&self, document: &ProfilesDocument) -> anyhow::Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("cannot create {}", self.dir.display()))?;
        let path = self.path();
        let tmp = self.dir.join(format!("{PROFILES_FILE}.tmp"));
        let text = toml::to_string_pretty(document).context("cannot serialize profiles")?;
        fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("cannot write {}", path.display()))
    }

    /// Настройки профиля, если он есть в файле.
    pub fn get(&self, name: &str) -> anyhow::Result<Option<Profile>> {
        validate_profile_name(name)?;
        Ok(self.load()?.profiles.remove(name))
    }

    /// Настройки профиля `name`; профиля нет в файле — настройки по умолчанию (только
    /// чтение, все наборы). Файл при этом не меняется.
    pub fn settings(&self, name: &str) -> anyhow::Result<Profile> {
        Ok(self.get(name)?.unwrap_or_default())
    }

    /// Все профили файла по имени.
    pub fn list(&self) -> anyhow::Result<BTreeMap<String, Profile>> {
        Ok(self.load()?.profiles)
    }

    /// Создаёт или заменяет профиль.
    pub fn upsert(&self, name: &str, profile: Profile) -> anyhow::Result<()> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        document.profiles.insert(name.to_owned(), profile);
        self.save(&document)
    }

    /// Удаляет профиль; `true` — он был.
    pub fn remove(&self, name: &str) -> anyhow::Result<bool> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        let removed = document.profiles.remove(name).is_some();
        if removed {
            self.save(&document)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use mcp_kit::AccessLevel;

    use super::*;

    #[test]
    fn missing_file_means_read_only_default() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let settings = repo.settings(DEFAULT_PROFILE).unwrap();
        assert!(settings.access.is_read_only());
        assert!(settings.toolsets.is_empty());
        assert!(repo.list().unwrap().is_empty());
        assert!(!repo.path().exists());
    }

    #[test]
    fn profile_name_rules() {
        assert!(validate_profile_name("default").is_ok());
        assert!(validate_profile_name("ci-agent").is_ok());
        assert!(validate_profile_name("").is_err());
        assert!(validate_profile_name("../evil").is_err());
        assert!(validate_profile_name("with space").is_err());
        assert!(validate_profile_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn reads_the_format_of_previous_versions() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(PROFILES_FILE),
            "[profiles.default]\ntoolsets = [\"servers\"]\n\n\
             [profiles.default.access]\nlevel = \"write\"\nallow_path = [\"/tmp\"]\n",
        )
        .unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let profile = repo.settings(DEFAULT_PROFILE).unwrap();
        assert_eq!(profile.access.level, AccessLevel::Write);
        assert_eq!(profile.access.allow_path, [PathBuf::from("/tmp")]);
        assert_eq!(profile.toolsets, ["servers"]);
        let config = profile.config();
        assert_eq!(config.limits.timeout_secs(), 60);
        assert!(!config.dynamic_toolsets);
    }

    #[test]
    fn unknown_field_is_rejected() {
        let parsed: Result<ProfilesDocument, _> =
            toml::from_str("[profiles.default]\nunknown_field = 1\n");
        assert!(parsed.is_err());
    }

    #[test]
    fn config_round_trip_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        let mut profile = Profile {
            client: Some("codex".into()),
            ..Profile::default()
        };
        let mut config = profile.config();
        config.access = ProfileAccess::new(AccessLevel::Destructive, Vec::new());
        config.toolsets = vec!["billing".into()];
        config.limits.timeout = Some(30);
        profile.set_config(&config);
        repo.upsert("work", profile).unwrap();
        repo.upsert("aux", Profile::default()).unwrap();

        let work = repo.settings("work").unwrap();
        assert_eq!(work.client.as_deref(), Some("codex"));
        assert_eq!(work.config(), config);
        let text = fs::read_to_string(repo.path()).unwrap();
        assert!(text.contains("level = \"destructive\""), "{text}");
        assert!(!text.contains("max_response_bytes"), "{text}");

        assert!(repo.remove("aux").unwrap());
        assert!(!repo.remove("aux").unwrap());
        assert!(repo.remove("../evil").is_err());
        assert_eq!(repo.list().unwrap().keys().collect::<Vec<_>>(), ["work"]);
        let files: Vec<_> = fs::read_dir(dir.path().join("config"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(files, [std::ffi::OsString::from(PROFILES_FILE)]);
    }
}
