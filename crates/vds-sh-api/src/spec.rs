//! Снимок спецификации API кабинета vds.sh.
//!
//! Кабинет состоит из двух сущностей, и обе описаны одним снимком:
//! - `billmgr` — биллинг-панель (`my.vds.sh/billmgr`): серверы как услуги,
//!   платежи, пополнение, заказы; функции `func=...` с параметрами, ответ в
//!   формате `out=json`;
//! - `vm` — обёртка VMmanager (`pevek.vds.sh`), куда ведёт кнопка To panel:
//!   питание, rescue, переустановка, события и метрики машин; чистый REST.
//!
//! Функции описаны каталогом `spec/catalog.json` (по каждой — API, метод,
//! путь-шаблон и параметры, снятые с живой панели), а превращение функций
//! в MCP-инструменты задано дополнением `spec/overlay.json` (имя инструмента,
//! набор, уровень доступа, `confirm`, описания на английском и русском). Сборка
//! (`build.rs`) проверяет снимок и генерирует из него статические таблицы
//! [`OPERATIONS`] и [`TOOLSETS`]; правила захвата — в `spec/README.md`.

/// Уровень доступа операции. Уровни упорядочены: `Read < Write < Destructive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccessLevel {
    Read,
    Write,
    Destructive,
}

impl AccessLevel {
    /// Разрешает ли текущий уровень профиля операцию с уровнем `required`.
    pub fn allows(self, required: Self) -> bool {
        required <= self
    }

    /// Строчное имя уровня: `read`, `write` или `destructive`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
        }
    }
}

/// Какая из двух сущностей кабинета выполняет функцию.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Api {
    /// Биллинг-панель billmgr: `my.vds.sh/billmgr`.
    Billmgr,
    /// Обёртка VMmanager: питание и переустановка машин.
    Vm,
}

impl Api {
    /// Базовый адрес сущности из снимка.
    pub fn base_url(self) -> &'static str {
        match self {
            Self::Billmgr => BILLMGR_BASE_URL,
            Self::Vm => VM_BASE_URL,
        }
    }
}

/// Где передаётся параметр функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamLocation {
    /// Строка запроса (после `?` в URL).
    Query,
    /// Тело POST-формы billmgr (`application/x-www-form-urlencoded`).
    Form,
    /// Подстановка в путь-шаблон функции (`{uuid}` в пути функций `vm`).
    Path,
    /// JSON-тело запроса функций `vm`.
    Body,
}

/// Параметр функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamDef {
    /// Имя параметра в запросе и аргумента инструмента.
    pub name: &'static str,
    pub location: ParamLocation,
    pub required: bool,
    pub description: &'static str,
}

/// Операция снимка: функция кабинета, которая становится MCP-инструментом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationDef {
    /// Имя MCP-инструмента (snake_case).
    pub tool_name: &'static str,
    /// Имя функции: для billmgr — значение параметра `func`, для `vm` —
    /// синтетическое имя (`vm.list`, `vm.restart`, ...).
    pub func: &'static str,
    pub api: Api,
    /// HTTP-метод: `GET`, `POST` или `DELETE`.
    pub method: &'static str,
    /// Путь запроса: `/billmgr` для billmgr, путь-шаблон с `{подстановками}` для `vm`.
    pub path: &'static str,
    /// Набор инструментов.
    pub toolset: &'static str,
    pub access: AccessLevel,
    /// Инструмент требует аргумент `confirm: true` и без него ничего не выполняет.
    pub confirm: bool,
    /// Краткое описание на английском.
    pub summary: &'static str,
    /// Краткое описание на русском (для поиска `api_search`).
    pub summary_ru: &'static str,
    /// Подробности о функции из каталога (на английском).
    pub description: &'static str,
    pub params: &'static [ParamDef],
}

impl OperationDef {
    /// Параметр по имени.
    pub fn param(&self, name: &str) -> Option<&'static ParamDef> {
        self.params.iter().find(|param| param.name == name)
    }
}

/// Набор инструментов.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolsetDef {
    pub slug: &'static str,
    /// Описание на английском.
    pub description: &'static str,
    /// Описание на русском.
    pub description_ru: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/operations.rs"));

/// Все операции-инструменты снимка.
pub fn operations() -> &'static [OperationDef] {
    OPERATIONS
}

/// Все наборы инструментов.
pub fn toolsets() -> &'static [ToolsetDef] {
    TOOLSETS
}

/// Операция по имени инструмента или имени функции (`list_servers` или `vds`).
pub fn find(name: &str) -> Option<&'static OperationDef> {
    OPERATIONS
        .iter()
        .find(|op| op.tool_name == name || op.func == name)
}

/// Операция по имени, которое инструмент носил до версии 0.3: имя функции с точкой,
/// заменённой на дефис (`vm-restart`, `vds-delete`).
pub fn find_legacy(name: &str) -> Option<&'static OperationDef> {
    OPERATIONS
        .iter()
        .find(|op| op.func.replace('.', "-") == name)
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
        assert_eq!(AccessLevel::Destructive.as_str(), "destructive");
    }

    #[test]
    fn snapshot_tables() {
        assert_eq!(Api::Billmgr.base_url(), "https://my.vds.sh");
        assert_eq!(Api::Vm.base_url(), "https://pevek.vds.sh");
        let restart = find("restart_vm").expect("restart_vm");
        assert_eq!(restart.func, "vm.restart");
        assert_eq!(restart.api, Api::Vm);
        assert_eq!(restart.path, "/virtual_machines/{uuid}/restart");
        assert_eq!(
            restart.param("uuid").map(|param| param.location),
            Some(ParamLocation::Path)
        );
        assert_eq!(find("vm.restart"), Some(restart));
        assert_eq!(find_legacy("vm-restart"), Some(restart));
        assert!(find("logon").is_none(), "внутренняя операция не инструмент");
        let reinstall = find("reinstall_vm").expect("reinstall_vm");
        assert_eq!(reinstall.access, AccessLevel::Destructive);
        assert!(reinstall.confirm);
        assert!(toolsets().iter().any(|toolset| toolset.slug == "servers"));
    }
}
