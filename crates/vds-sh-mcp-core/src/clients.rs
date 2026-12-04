//! Оба клиента кабинета и открытые сессии VM-панели.
//!
//! Сессия VM-панели открывается по ссылке-токену, которую выдаёт billmgr
//! (`func=gotoserver&elid=...`): при первом вызове VM-инструмента с этим `elid` и один раз
//! заново при потере сессии.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use vds_sh_api::client::{BillmgrClient, FuncCall, HttpMethod};
use vds_sh_api::vm::{VmClient, VmError, VmMethod};

use crate::redact::Secrets;

/// Клиенты кабинета для инструментов.
pub struct ToolClients {
    pub billmgr: Arc<BillmgrClient>,
    pub vm: Arc<VmClient>,
    /// Элиды, для которых сессия VM-панели уже открыта.
    vm_sessions: Mutex<HashSet<String>>,
}

impl std::fmt::Debug for ToolClients {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolClients")
            .field("billmgr", &self.billmgr)
            .finish_non_exhaustive()
    }
}

impl ToolClients {
    pub fn new(billmgr: Arc<BillmgrClient>, vm: Arc<VmClient>) -> Self {
        Self {
            billmgr,
            vm,
            vm_sessions: Mutex::new(HashSet::new()),
        }
    }

    /// Значения, которые не должны попасть агенту: пароль профиля и cookie обеих панелей.
    pub fn secrets(&self) -> Secrets {
        Secrets::new(
            self.billmgr
                .known_secrets()
                .into_iter()
                .chain(self.vm.known_secrets()),
        )
    }

    /// Функция billmgr.
    pub async fn billmgr_call(&self, call: &FuncCall) -> Result<Value, String> {
        self.billmgr
            .call(call)
            .await
            .map_err(|error| error.to_string())
    }

    /// Запрос к `/billmgr` с готовым query (`api_request`).
    pub async fn billmgr_path(
        &self,
        path: &str,
        query: &[(String, String)],
        method: HttpMethod,
    ) -> Result<Value, String> {
        self.billmgr
            .call_path(path, query, method)
            .await
            .map_err(|error| error.to_string())
    }

    /// Открывает сессию VM-панели для услуги, если она ещё не открыта.
    async fn ensure_vm_session(&self, elid: &str) -> Result<(), String> {
        let already = self
            .vm_sessions
            .lock()
            .map(|sessions| sessions.contains(elid))
            .map_err(|_| "the VM session registry is poisoned".to_owned())?;
        if already {
            return Ok(());
        }
        let call = FuncCall::get("gotoserver")
            .with_param("elid", elid)
            .with_param("newwindow", "yes");
        let token_url = self
            .billmgr
            .redirect_url(&call)
            .await
            .map_err(|error| error.to_string())?;
        // Ссылка перехода несёт токен сессии: на время запроса она и её параметры — секреты,
        // чтобы не попасть агенту в тексте ошибки.
        let token_secrets = Secrets::new(
            std::iter::once(token_url.to_string())
                .chain(token_url.query_pairs().map(|(_, value)| value.into_owned())),
        );
        self.vm
            .open_session(&token_url)
            .await
            .map_err(|error| token_secrets.scrubbed(&error.to_string()))?;
        if let Ok(mut sessions) = self.vm_sessions.lock() {
            sessions.insert(elid.to_owned());
        }
        Ok(())
    }

    fn invalidate_vm_session(&self, elid: &str) {
        if let Ok(mut sessions) = self.vm_sessions.lock() {
            sessions.remove(elid);
        }
    }

    /// Вызов VM-панели: открывает сессию по `elid`, при потере сессии один раз переоткрывает
    /// её и повторяет запрос.
    pub async fn vm_call(
        &self,
        elid: &str,
        method: VmMethod,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value, String> {
        self.ensure_vm_session(elid).await?;
        match self.vm.call(method, path, query, body).await {
            Err(VmError::SessionLost) => {
                self.invalidate_vm_session(elid);
                self.ensure_vm_session(elid).await?;
                self.vm
                    .call(method, path, query, body)
                    .await
                    .map_err(|error| error.to_string())
            }
            other => other.map_err(|error| error.to_string()),
        }
    }
}
