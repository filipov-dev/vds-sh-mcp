//! Снимок спецификации API кабинета vds.sh.
//!
//! Кабинет состоит из двух сущностей, и обе описаны одним снимком:
//! - `billmgr` — биллинг-панель (`my.vds.sh/billmgr`): серверы как услуги,
//!   платежи, пополнение, заказы; функции `func=...` с параметрами, ответ в
//!   формате `out=json` (панель запрашивает `out=xjson&sfrom=ajax` — это тот
//!   же JSON);
//! - `vm` — обёртка VMmanager (`pevek.vds.sh`), куда ведёт кнопка To panel:
//!   питание, rescue, переустановка, события и метрики машин; чистый REST.
//!
//! Функции описаны каталогом `spec/catalog.json` (по каждой — API, метод,
//! путь-шаблон и параметры, снятые с живой панели), а превращение функций
//! в MCP-инструменты задано дополнением `spec/overlay.json` (наборы, уровни
//! доступа, `confirm`, описания). Типы этого модуля — контракт между снимком,
//! генератором (`build.rs`) и исполнителями запросов. Правила захвата —
//! в `spec/README.md`.
//!
//! Ошибки снимка ловятся сборкой: `build.rs` проверяет, что каждая операция
//! дополнения ссылается на функцию каталога и набор инструментов, поэтому
//! разбор снимка здесь паникует только на JSON, который сборка отследила бы
//! раньше.

use std::collections::BTreeMap;

use serde::Deserialize;

/// Уровень доступа операции.
///
/// Уровни упорядочены: `Read < Write < Destructive`; [`AccessLevel::Internal`] —
/// служебная операция панели, в MCP-инструменты не превращается и в проверке
/// уровней доступа профиля не участвует.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessLevel {
    Read,
    Write,
    Destructive,
    Internal,
}

impl AccessLevel {
    /// Разрешает ли текущий уровень профиля операцию с уровнем `required`.
    pub fn allows(self, required: Self) -> bool {
        required <= self
    }

    /// Строчное имя уровня: `read`, `write`, `destructive` или `internal`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
            Self::Internal => "internal",
        }
    }
}

/// Какая из двух сущностей кабинета выполняет функцию.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// Биллинг-панель billmgr: `my.vds.sh/billmgr`.
    Billmgr,
    /// Обёртка VMmanager: питание и переустановка машин.
    Vm,
}

impl Api {
    /// Ключ базового адреса в каталоге (`apis`).
    pub fn base_key(self) -> &'static str {
        match self {
            Self::Billmgr => "billmgr",
            Self::Vm => "vm",
        }
    }
}

/// Где передаётся параметр функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamLocation {
    /// Строка запроса (после `?` в URL).
    Query,
    /// Тело POST-формы billmgr (`application/x-www-form-urlencoded`); пароль
    /// уходит только здесь, не в query.
    Form,
    /// Подстановка в путь-шаблон функции (`{uuid}` в пути функций `vm`).
    Path,
    /// JSON-тело запроса функций `vm`.
    Body,
}

/// Параметр функции из каталога.
#[derive(Debug, Clone, Deserialize)]
pub struct ParamDef {
    /// Имя параметра в запросе.
    pub name: String,
    pub location: ParamLocation,
    pub required: bool,
    pub description: String,
}

/// Функция кабинета из каталога снимка.
#[derive(Debug, Clone, Deserialize)]
pub struct FuncDef {
    /// Какая сущность выполняет функцию.
    pub api: Api,
    /// Имя функции: для billmgr — значение параметра `func`, для `vm` —
    /// синтетическое имя инструмента (`vm.list`, `vm.restart`, ...).
    pub name: String,
    /// HTTP-метод: `GET`, `POST` или `DELETE`.
    pub method: String,
    /// Путь запроса: `/billmgr` для billmgr, путь-шаблон с `{подстановками}`
    /// для `vm`.
    pub path: String,
    pub params: Vec<ParamDef>,
    pub description: String,
}

impl FuncDef {
    /// Параметр по имени.
    pub fn param(&self, name: &str) -> Option<&ParamDef> {
        self.params.iter().find(|param| param.name == name)
    }
}

/// Набор инструментов из файла-дополнения.
#[derive(Debug, Clone, Deserialize)]
pub struct ToolsetDef {
    /// Короткое имя набора для выбора включённых наборов.
    pub slug: String,
    /// Описание набора (на английском, как тексты для агента).
    pub description: String,
}

/// Операция файла-дополнения: функция кабинета, превращаемая в MCP-инструмент.
#[derive(Debug, Clone, Deserialize)]
pub struct OperationSpec {
    /// Имя функции каталога.
    pub func: String,
    /// Набор инструментов; у внутренних операций (`access = internal`) набора нет.
    pub toolset: Option<String>,
    pub access: AccessLevel,
    /// Разрушающая операция: инструмент требует обязательный логический
    /// аргумент `confirm: true` и без него ничего не выполняет.
    #[serde(default)]
    pub confirm: bool,
    /// Описание MCP-инструмента (на английском).
    pub summary: String,
}

/// Каталог функций кабинета (`spec/catalog.json`).
#[derive(Debug, Clone, Deserialize)]
pub struct Catalog {
    /// Базовые адреса сущностей по ключу [`Api::base_key`].
    pub apis: BTreeMap<String, String>,
    pub funcs: Vec<FuncDef>,
}

impl Catalog {
    /// Базовый адрес сущности. Паника допустима: сборка проверяет, что каждая
    /// функция ссылается на описанный в каталоге API.
    pub fn base_of(&self, api: Api) -> &str {
        self.apis
            .get(api.base_key())
            .expect("apis: базовый адрес API из снимка")
    }
}

/// Файл-дополнение (`spec/overlay.json`): наборы инструментов и операции.
#[derive(Debug, Clone, Deserialize)]
pub struct Overlay {
    pub toolsets: Vec<ToolsetDef>,
    pub operations: Vec<OperationSpec>,
}

const CATALOG_SNAPSHOT: &str = include_str!("../spec/catalog.json");
const OVERLAY_SNAPSHOT: &str = include_str!("../spec/overlay.json");

/// Разбор каталога из текста снимка. Паника допустима: корректность снимка
/// проверяет сборка, до запуска сервера некорректный код не доходит.
pub(crate) fn parse_catalog(raw: &str) -> Catalog {
    serde_json::from_str(raw).expect("spec/catalog.json: некорректный снимок спецификации")
}

/// Разбор файла-дополнения из текста снимка; см. [`parse_catalog`].
pub(crate) fn parse_overlay(raw: &str) -> Overlay {
    serde_json::from_str(raw).expect("spec/overlay.json: некорректный снимок спецификации")
}

/// Каталог функций из снимка спецификации.
pub fn load_catalog() -> Catalog {
    parse_catalog(CATALOG_SNAPSHOT)
}

/// Файл-дополнение из снимка спецификации.
pub fn load_overlay() -> Overlay {
    parse_overlay(OVERLAY_SNAPSHOT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_levels_are_ordered() {
        assert!(AccessLevel::Destructive.allows(AccessLevel::Write));
        assert!(AccessLevel::Write.allows(AccessLevel::Read));
        assert!(!AccessLevel::Read.allows(AccessLevel::Write));
        assert!(!AccessLevel::Write.allows(AccessLevel::Destructive));
        // Внутренние операции ни один уровень доступа профиля не разрешает.
        assert!(!AccessLevel::Destructive.allows(AccessLevel::Internal));
    }

    #[test]
    fn access_level_names() {
        assert_eq!(AccessLevel::Read.as_str(), "read");
        assert_eq!(AccessLevel::Write.as_str(), "write");
        assert_eq!(AccessLevel::Destructive.as_str(), "destructive");
        assert_eq!(AccessLevel::Internal.as_str(), "internal");
    }

    #[test]
    fn snapshot_loads() {
        let catalog = load_catalog();
        assert_eq!(catalog.base_of(Api::Billmgr), "https://my.vds.sh");
        assert_eq!(catalog.base_of(Api::Vm), "https://pevek.vds.sh");
        let logon = catalog
            .funcs
            .iter()
            .find(|func| func.name == "logon")
            .expect("функция logon в снимке");
        assert_eq!(logon.api, Api::Billmgr);
        assert_eq!(
            logon.param("username").map(|param| param.location),
            Some(ParamLocation::Form)
        );
        let restart = catalog
            .funcs
            .iter()
            .find(|func| func.name == "vm.restart")
            .expect("vm.restart в снимке");
        assert_eq!(restart.api, Api::Vm);
        assert_eq!(restart.path, "/virtual_machines/{uuid}/restart");
        assert_eq!(
            restart.param("uuid").map(|param| param.location),
            Some(ParamLocation::Path)
        );

        let overlay = load_overlay();
        assert!(
            overlay
                .toolsets
                .iter()
                .any(|toolset| toolset.slug == "servers")
        );
        // Питание — write, переустановка — destructive с подтверждением.
        let reinstall = overlay
            .operations
            .iter()
            .find(|op| op.func == "vm.reinstall")
            .expect("vm.reinstall в дополнении");
        assert_eq!(reinstall.access, AccessLevel::Destructive);
        assert!(reinstall.confirm);
    }
}
