//! Клиент кабинета vds.sh.
//!
//! Кабинет — две сущности, описанные одним снимком спецификации:
//! - `client` — биллинг-панель billmgr (`my.vds.sh/billmgr`): сессия с автовходом,
//!   функции `func=...`, выдача ссылки на VM-панель ([`BillmgrClient::redirect_url`]);
//! - `vm` — обёртка VMmanager (`pevek.vds.sh`): питание, rescue, переустановка,
//!   события и метрики машин ([`VmClient`], сессия по ссылке-токену от billmgr);
//! - `credentials` — учётные данные и системное хранилище по профилям;
//! - `spec` — снимок спецификации: функции обеих сущностей описаны каталогом
//!   `spec/catalog.json`, превращение их в MCP-инструменты задано дополнением
//!   `spec/overlay.json`; `build.rs` собирает из них таблицу операций; правила
//!   захвата — `spec/README.md`.

pub mod client;
pub mod credentials;
pub mod error;
pub mod spec;
pub mod vm;

pub use client::{BillmgrClient, FuncCall, HttpMethod};
pub use credentials::{
    CredentialError, CredentialStore, InMemoryStore, KeyringStore, VdsCredentials,
};
pub use error::BillmgrError;
pub use vm::{VmClient, VmError, VmMethod};
