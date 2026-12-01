//! Клиент обёртки VMmanager (`pevek.vds.sh`): питание, rescue, переустановка,
//! события и метрики виртуальных машин.
//!
//! Граница безопасности:
//! - запросы идут только к `base_url` и только по путям `/virtual_machines...`;
//! - сессия панели открывается по одноразовой ссылке-токену, которую выдаёт
//!   billmgr ([`crate::client::BillmgrClient::redirect_url`] для `func=gotoserver`);
//!   ссылку клиент получает от вызывающего и нигде не логирует;
//! - ответ панели с 401/403 трактуется как потерянная сессия
//!   ([`VmError::SessionLost`]): вызывающий заново открывает сессию и повторяет.

use serde_json::Value;

use crate::error::truncated_body;

/// Путь функций VM-панели всегда начинается с этого префикса: других путей нет.
const PATH_PREFIX: &str = "/virtual_machines";

/// HTTP-метод запроса к VM-панели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmMethod {
    Get,
    Post,
    Delete,
}

/// Ошибка клиента VM-панели; тексты без секретов.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    /// Сбой сети или HTTP-клиента.
    #[error("network error: {0}")]
    Network(String),

    /// Сессия панели потеряна: нужно снова получить ссылку-токен у billmgr.
    #[error("the VM panel session has expired; it is re-opened automatically on the next call")]
    SessionLost,

    /// Панель ответила не-2xx; тело ошибки не длиннее [`MAX_ERROR_BODY_BYTES`].
    #[error("the VM panel returned HTTP {status}: {body}")]
    Http { status: u16, body: String },

    /// Тело ответа не разбирается как JSON.
    #[error("the VM panel response is not valid JSON: {0}")]
    Json(String),

    /// Тело ответа больше лимита клиента.
    #[error("the VM panel response is too large")]
    TooLarge,
}

/// Клиент VM-панели: cookie-сессия, открытая по ссылке-токену billmgr.
pub struct VmClient {
    http: reqwest::Client,
    base_url: reqwest::Url,
    max_response_bytes: usize,
}

impl VmClient {
    /// Клиент по адресу панели (`apis.vm` каталога снимка).
    pub fn new(base_url: reqwest::Url, max_response_bytes: usize) -> Result<Self, VmError> {
        let http = reqwest::Client::builder()
            // Таймаут на весь запрос: панель иногда держит соединение без ответа.
            .timeout(std::time::Duration::from_secs(60))
            .cookie_provider(Arc::new(reqwest::cookie::Jar::default()))
            .user_agent(format!("vds-sh-mcp/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| VmError::Network(err.to_string()))?;
        Ok(Self {
            http,
            base_url,
            max_response_bytes,
        })
    }

    /// Открывает сессию панели по ссылке-токену от billmgr: следует редиректам,
    /// cookie сессии остаются в хранилище клиента. Ссылка нигде не логируется.
    pub async fn open_session(&self, token_url: &reqwest::Url) -> Result<(), VmError> {
        if token_url.host_str() != self.base_url.host_str() {
            return Err(VmError::Network(format!(
                "the panel link points to another host: {}",
                token_url.host_str().unwrap_or("?")
            )));
        }
        let response = self
            .http
            .get(token_url.clone())
            .send()
            .await
            .map_err(|err| VmError::Network(err.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            let body = read_limited(response, self.max_response_bytes).await?;
            return Err(VmError::Http {
                status: status.as_u16(),
                body: truncated_body(&body),
            });
        }
        // Тело страницы сессии не нужно; cookie уже в хранилище.
        Ok(())
    }

    /// Выполняет вызов API VM-панели. Путь — только внутри `/virtual_machines`;
    /// пустой ответ (204) возвращается как `null`.
    pub async fn call(
        &self,
        method: VmMethod,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value, VmError> {
        if !path.starts_with(PATH_PREFIX) || path.contains("..") {
            return Err(VmError::Network(format!(
                "only {PATH_PREFIX} paths are allowed, got `{path}`"
            )));
        }
        let url = join_path(&self.base_url, path)?;
        let mut request = match method {
            VmMethod::Get => self.http.get(url),
            VmMethod::Post => self.http.post(url),
            VmMethod::Delete => self.http.delete(url),
        };
        if !query.is_empty() {
            request = request.query(query);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let request = request
            .build()
            .map_err(|err| VmError::Network(err.to_string()))?;
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|err| VmError::Network(err.to_string()))?;
        let status = response.status();

        // Потеря сессии: панель отвечает 401/403, вызывающий открывает сессию заново.
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(VmError::SessionLost);
        }

        let payload = read_limited(response, self.max_response_bytes).await?;
        if !status.is_success() {
            return Err(VmError::Http {
                status: status.as_u16(),
                body: truncated_body(&payload),
            });
        }
        if payload.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&payload).map_err(|err| VmError::Json(err.to_string()))
    }
}

use std::sync::Arc;

/// URL панели со слэшем в конце пути, чтобы `join` добавил, а не заменил сегмент.
fn join_path(base: &reqwest::Url, path: &str) -> Result<reqwest::Url, VmError> {
    let mut base = base.clone();
    if !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    // Убираю ведущий слэш: join с ним заменил бы весь путь базы.
    let relative = path.trim_start_matches('/');
    base.join(relative)
        .map_err(|err| VmError::Network(format!("bad panel path `{path}`: {err}")))
}

/// Читает тело ответа с лимитом; превышение — [`VmError::TooLarge`].
async fn read_limited(
    response: reqwest::Response,
    max_response_bytes: usize,
) -> Result<Vec<u8>, VmError> {
    let mut payload = Vec::new();
    let mut stream = response;
    while let Some(chunk) = stream
        .chunk()
        .await
        .map_err(|err| VmError::Network(err.to_string()))?
    {
        if payload.len() + chunk.len() > max_response_bytes {
            return Err(VmError::TooLarge);
        }
        payload.extend_from_slice(&chunk);
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client_at(url: reqwest::Url) -> VmClient {
        VmClient::new(url, 1024 * 1024).unwrap()
    }

    #[tokio::test]
    async fn session_then_call_carries_cookies() {
        let server = MockServer::start().await;
        // Одноразовая ссылка-токен: страница сессии ставит cookie.
        Mock::given(method("GET"))
            .and(path("/"))
            .respond_with(
                ResponseTemplate::new(200).append_header("Set-Cookie", "vm_session=SID1; Path=/"),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/virtual_machines"))
            .respond_with(|req: &wiremock::Request| {
                let has = req.headers.get("cookie").is_some();
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "list": if has { vec![serde_json::json!({})] } else { vec![] }
                }))
            })
            .mount(&server)
            .await;

        let client = client_at(server.uri().parse().unwrap());
        client
            .open_session(&server.uri().parse().unwrap())
            .await
            .unwrap();
        let value = client
            .call(VmMethod::Get, "/virtual_machines", &[], None)
            .await
            .unwrap();
        assert_eq!(value["list"].as_array().unwrap().len(), 1, "{value}");
    }

    #[tokio::test]
    async fn unauthorized_is_session_lost() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/virtual_machines"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let client = client_at(server.uri().parse().unwrap());
        match client
            .call(VmMethod::Get, "/virtual_machines", &[], None)
            .await
        {
            Err(VmError::SessionLost) => {}
            other => panic!("ожидали SessionLost, получено: {other:?}"),
        }
    }

    #[tokio::test]
    async fn other_paths_are_rejected() {
        let server = MockServer::start().await;
        let client = client_at(server.uri().parse().unwrap());
        assert!(
            client
                .call(VmMethod::Get, "/admin", &[], None)
                .await
                .is_err()
        );
        assert!(
            client
                .call(VmMethod::Get, "/virtual_machines/../secret", &[], None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn post_with_body_and_path_params_shape() {
        let server = MockServer::start().await;
        // Путь с подстановкой: /virtual_machines/{uuid}/reinstall
        Mock::given(method("POST"))
            .and(path("/virtual_machines/UUID1/reinstall"))
            .and(query_param("elid", "42"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let client = client_at(server.uri().parse().unwrap());
        let value = client
            .call(
                VmMethod::Post,
                "/virtual_machines/UUID1/reinstall",
                &[("elid".to_owned(), "42".to_owned())],
                Some(&serde_json::json!({ "template": "ubuntu" })),
            )
            .await
            .unwrap();
        assert_eq!(value, Value::Null);
    }
}
