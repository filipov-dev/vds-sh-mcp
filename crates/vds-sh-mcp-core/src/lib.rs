//! MCP-инструменты кабинета vds.sh без привязки к транспорту.
//!
//! - [`registry`] — какие инструменты регистрируются при заданных [`ServerOptions`];
//! - [`request`] — сборка вызова кабинета из аргументов инструмента операции;
//! - [`api_request`], [`api_search`] — инструменты произвольного запроса и поиска операций;
//! - [`clients`] — клиенты обеих панелей и сессии VM-панели;
//! - [`response`] — представление ответа в результате инструмента (`jq`, `save_to`,
//!   предел размера, постраничная выдача);
//! - [`redact`] — вырезание учётных данных из ответов;
//! - [`files`] — политика доступа к локальным файлам;
//! - [`jq`] — фильтр ответа в стиле jq (аргумент `jq`);
//! - [`server`] — обработчик `rmcp` ([`VdsServer`]) и инструкции для агента.
//!
//! Транспорт (stdio) подключается в бинарнике `vds-sh-mcp`.

pub mod api_request;
pub mod api_search;
pub mod clients;
pub mod error;
pub mod files;
pub mod jq;
pub mod redact;
pub mod registry;
pub mod request;
pub mod response;
pub mod server;

pub use clients::ToolClients;
pub use error::ToolError;
pub use files::{FilePolicy, FilePolicyError};
pub use jq::JqRunner;
pub use registry::{RegisteredTool, ToolKind, ToolRegistry};
pub use server::VdsServer;

use vds_sh_api::spec::AccessLevel;

/// Предел ответа агенту по умолчанию, байт (как у mcp-kit `Limits`).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// Настройки MCP-сервера.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// Максимальный разрешённый уровень доступа: инструменты выше него не регистрируются,
    /// запросы `api_request` выше него не выполняются.
    pub max_access: AccessLevel,
    /// Наборы инструментов (`servers`, `billing`, `orders`). `None`, пустой список или `all`
    /// — все наборы.
    pub toolsets: Option<Vec<String>>,
    /// Наибольший размер ответа агенту, байт (после `jq`).
    pub max_response_bytes: usize,
    /// Как выполняются фильтры `jq`. По умолчанию — в потоке этого процесса; `serve`
    /// выполняет их в отдельном процессе.
    pub jq: JqRunner,
    /// Профиль, с которым запущен сервер: подставляется в подсказки агенту.
    pub profile: String,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            max_access: AccessLevel::Read,
            toolsets: None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            jq: JqRunner::default(),
            profile: "default".to_owned(),
        }
    }
}
