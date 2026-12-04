//! Клиент billmgr: сессия с автовходом и выполнение функций панели.
//!
//! Границы безопасности:
//! - пароль уходит только в `func=auth` и только POST-формой, не в query;
//! - сессия живёт в cookie, которую держит cookie-хранилище клиента;
//! - запросы идут только к `base_url`, путь всегда `/billmgr`: произвольные хосты и
//!   пути панели недоступны;
//! - пароль и значение cookie сессии вырезаются из текстов ошибок, чтобы не попасть
//!   в логи и ответы MCP-клиенту.

use std::fmt;
use std::sync::Arc;

use serde_json::Value;

// Трейт нужен, чтобы читать cookie сессии из хранилища для вырезания из ошибок.
use reqwest::cookie::CookieStore;

use crate::credentials::{CredentialStore, VdsCredentials};
use crate::error::{BillmgrError, truncated_body};

/// Лимит тела ответа по умолчанию — 1 МиБ.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Таймаут одного запроса к кабинету по умолчанию.
pub const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Единый путь панели, на который ходит клиент.
const PANEL_PATH: &str = "/billmgr";

/// Код ошибки панели «не авторизован»: повод для одного повторного входа.
const CODE_NOT_AUTHORIZED: i64 = 2;

/// Метод HTTP-запроса к панели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

/// Функция billmgr и её параметры.
///
/// У GET-функций параметры уходят в query, у POST-функций — в тело формы; `func` и
/// `out=json` клиент добавляет к query сам.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncCall {
    /// Имя функции панели, например `vhost` или `auth`.
    pub func: String,
    /// Метод запроса.
    pub method: HttpMethod,
    /// Параметры функции.
    pub params: Vec<(String, String)>,
}

impl FuncCall {
    /// GET-функция без параметров.
    pub fn get(func: impl Into<String>) -> Self {
        Self {
            func: func.into(),
            method: HttpMethod::Get,
            params: Vec::new(),
        }
    }

    /// POST-функция без параметров.
    pub fn post(func: impl Into<String>) -> Self {
        Self {
            func: func.into(),
            method: HttpMethod::Post,
            params: Vec::new(),
        }
    }

    /// Добавляет параметр функции.
    pub fn with_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.params.push((name.into(), value.into()));
        self
    }
}

/// Запрос к панели: функция billmgr или готовый query к `/billmgr`.
enum PanelRequest<'a> {
    Func(&'a FuncCall),
    Path {
        query: &'a [(String, String)],
        method: HttpMethod,
    },
}

/// Клиент кабинета vds.sh (BILLmanager).
///
/// Клиент хранит сессию в cookie между вызовами; при потере сессии (ошибка панели с
/// кодом 2) один раз входит заново и один раз повторяет запрос.
pub struct BillmgrClient {
    http: reqwest::Client,
    /// Тот же cookie-хранилище и заголовки, но без следования редиректам: для
    /// функций-перенаправлений (gotoserver) читается заголовок Location.
    no_redirect: reqwest::Client,
    /// Cookie-хранилище отдельно от HTTP-клиента: по нему читается значение cookie
    /// сессии, чтобы вырезать его из текстов ошибок.
    jar: Arc<reqwest::cookie::Jar>,
    base_url: reqwest::Url,
    store: Arc<dyn CredentialStore>,
    profile: String,
    max_response_bytes: usize,
}

impl BillmgrClient {
    /// Клиент кабинета по адресу `base_url` и учётным данным профиля в `store`.
    ///
    /// `max_response_bytes` — лимит тела ответа (`DEFAULT_MAX_RESPONSE_BYTES` обычно
    /// достаточен); ответ длиннее считается ошибкой [`BillmgrError::TooLarge`].
    pub fn new(
        base_url: reqwest::Url,
        store: Arc<dyn CredentialStore>,
        profile: String,
        max_response_bytes: usize,
    ) -> Result<Self, BillmgrError> {
        Self::with_timeout(
            base_url,
            store,
            profile,
            max_response_bytes,
            DEFAULT_TIMEOUT,
        )
    }

    /// [`BillmgrClient::new`] с таймаутом одного запроса (настройка профиля `timeout`).
    pub fn with_timeout(
        base_url: reqwest::Url,
        store: Arc<dyn CredentialStore>,
        profile: String,
        max_response_bytes: usize,
        timeout: std::time::Duration,
    ) -> Result<Self, BillmgrError> {
        let jar = Arc::new(reqwest::cookie::Jar::default());
        let http = reqwest::Client::builder()
            // Таймаут на весь запрос: панель иногда держит соединение без ответа.
            .timeout(timeout)
            .cookie_provider(jar.clone())
            .user_agent(format!("vds-sh-mcp/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| BillmgrError::Network(err.to_string()))?;
        let no_redirect = reqwest::Client::builder()
            .timeout(timeout)
            .cookie_provider(jar.clone())
            .user_agent(format!("vds-sh-mcp/{}", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| BillmgrError::Network(err.to_string()))?;
        Ok(Self {
            http,
            no_redirect,
            jar,
            base_url,
            store,
            profile,
            max_response_bytes,
        })
    }

    /// URL, на который панель перенаправляет функцию (заголовок Location ответа 3xx):
    /// так работает `func=gotoserver`, выдающий ссылку на VM-панель с токеном.
    /// Вход в кабинет выполняется при необходимости; редиректы не преследуются,
    /// тело ответа не разбирается. Редирект на страницу входа трактуется как
    /// потеря сессии: один повторный вход и один повтор.
    pub async fn redirect_url(&self, call: &FuncCall) -> Result<reqwest::Url, BillmgrError> {
        let credentials = self.credentials()?;
        let mut relogged = false;
        loop {
            let mut query = Vec::with_capacity(call.params.len() + 1);
            query.push(("func".to_owned(), call.func.clone()));
            query.extend(call.params.iter().cloned());
            let request = self
                .no_redirect
                .get(self.panel_url())
                .query(&query)
                .build()
                .map_err(|err| BillmgrError::Network(err.to_string()))?;
            let response = self
                .no_redirect
                .execute(request)
                .await
                .map_err(|err| BillmgrError::Network(err.to_string()))?;
            let status = response.status();
            if !status.is_redirection() {
                let body = self.read_body(response).await?;
                return Err(BillmgrError::Http {
                    status: status.as_u16(),
                    body: truncated_body(&body),
                });
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(BillmgrError::Http {
                    status: status.as_u16(),
                    body: "redirect without a Location header".to_owned(),
                })?;
            let url = self
                .panel_url()
                .join(location)
                .map_err(|err| BillmgrError::Network(format!("bad redirect Location: {err}")))?;
            // Редирект на собственную страницу входа: сессия потеряна.
            let goes_to_logon = url.host_str() == self.base_url.host_str()
                && url
                    .query()
                    .is_some_and(|query| query.contains("func=logon"));
            if goes_to_logon {
                if relogged {
                    return Err(BillmgrError::SessionExpired);
                }
                relogged = true;
                self.login(&credentials).await?;
                continue;
            }
            return Ok(url);
        }
    }

    /// Выполняет функцию billmgr; при потере сессии один раз входит заново и повторяет.
    pub async fn call(&self, call: &FuncCall) -> Result<Value, BillmgrError> {
        self.execute(&PanelRequest::Func(call)).await
    }

    /// Выполняет запрос к панели по пути `/billmgr`; другой путь отклоняется
    /// ([`BillmgrError::InvalidPath`]), произвольных адресов и путей нет.
    pub async fn call_path(
        &self,
        path: &str,
        query: &[(String, String)],
        method: HttpMethod,
    ) -> Result<Value, BillmgrError> {
        if path != PANEL_PATH {
            return Err(BillmgrError::InvalidPath(path.to_owned()));
        }
        self.execute(&PanelRequest::Path { query, method }).await
    }

    async fn execute(&self, request: &PanelRequest<'_>) -> Result<Value, BillmgrError> {
        // Учётные данные нужны для повторного входа; без них работать нечем.
        let credentials = self.credentials()?;
        // Вход до первого запроса: анониму панель отвечает ошибкой доступа
        // («недостаточно прав» с пустым пользователем), а не «не авторизован»,
        // поэтому ждать её как триггера входа нельзя.
        if self.session_cookie().is_none() {
            self.login(&credentials).await?;
        }
        let mut relogged = false;
        loop {
            let (method, query, form) = match request {
                PanelRequest::Func(call) => match call.method {
                    HttpMethod::Get => {
                        let mut query = Vec::with_capacity(call.params.len() + 2);
                        query.push(("func".to_owned(), call.func.clone()));
                        query.push(("out".to_owned(), "json".to_owned()));
                        query.extend(call.params.iter().cloned());
                        (call.method, query, None)
                    }
                    HttpMethod::Post => (
                        call.method,
                        vec![
                            ("func".to_owned(), call.func.clone()),
                            ("out".to_owned(), "json".to_owned()),
                        ],
                        Some(call.params.clone()),
                    ),
                },
                PanelRequest::Path { query, method } => (*method, query.to_vec(), None),
            };

            let request = self.build_request(method, &query, form.as_deref())?;
            let secrets = self.secrets(Some(credentials.password()));
            let response = self
                .http
                .execute(request)
                .await
                .map_err(|err| BillmgrError::Network(err.to_string()))?;
            let status = response.status();
            let body = self.read_body(response).await?;

            // Панель отвечает ошибкой JSON в двух формах — классический
            // `{"error": {...}}` и документный `{"doc": {"error": {...}}}` —
            // и со статусом 200, и с не-2xx.
            let parsed = serde_json::from_slice::<Value>(&body).ok();
            if let Some(value) = &parsed
                && let Some(failure) = panel_failure(value)
            {
                if failure.session_lost {
                    // Потеря сессии: один повторный вход и один повтор запроса.
                    if relogged {
                        return Err(BillmgrError::SessionExpired);
                    }
                    relogged = true;
                    self.login(&credentials).await?;
                    continue;
                }
                let message = self.clean(&secrets, failure.message);
                return Err(BillmgrError::Panel {
                    code: failure.code.unwrap_or(0),
                    message,
                });
            }

            if !status.is_success() {
                return Err(BillmgrError::Http {
                    status: status.as_u16(),
                    body: self.clean(&secrets, truncated_body(&body)),
                });
            }

            let value = parsed.ok_or_else(|| {
                BillmgrError::Json(self.clean(&secrets, "the body is not valid JSON".to_owned()))
            })?;
            return Ok(value);
        }
    }

    /// Вход в кабинет: POST `/billmgr` со всеми параметрами в теле формы —
    /// `func=auth`, `sfrom=ajax`, `out=xjson`, `username`, `password`, `lang`.
    /// Захвачено с живой панели: `func` в query анонимного POST панель молча
    /// игнорирует (отвечает страницей входа), а без `sfrom=ajax` в теле вход
    /// не выполняется. Пароль — только в теле.
    async fn login(&self, credentials: &VdsCredentials) -> Result<(), BillmgrError> {
        let form = vec![
            ("func".to_owned(), "auth".to_owned()),
            ("sfrom".to_owned(), "ajax".to_owned()),
            ("out".to_owned(), "xjson".to_owned()),
            ("username".to_owned(), credentials.login().to_owned()),
            ("password".to_owned(), credentials.password().to_owned()),
            ("lang".to_owned(), "ru".to_owned()),
        ];
        let request = self.build_request(HttpMethod::Post, &[], Some(&form))?;
        let secrets = self.secrets(Some(credentials.password()));
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|err| BillmgrError::Network(err.to_string()))?;
        let status = response.status();
        let final_url = response.url().clone();
        let body = self.read_body(response).await?;

        // Успешный вход панель отвечает редиректом на HTML-страницу кабинета:
        // тело не обязано быть JSON. JSON ищем только ради ошибки; редирект на
        // страницу входа — отклонённые учётные данные.
        let parsed = serde_json::from_slice::<Value>(&body).ok();
        if parsed.as_ref().and_then(panel_failure).is_some() {
            return Err(BillmgrError::AuthRejected);
        }
        if final_url
            .query()
            .is_some_and(|query| query.contains("func=logon"))
        {
            return Err(BillmgrError::AuthRejected);
        }
        if !status.is_success() {
            return Err(BillmgrError::Http {
                status: status.as_u16(),
                body: self.clean(&secrets, truncated_body(&body)),
            });
        }
        Ok(())
    }

    /// Учётные данные профиля из хранилища.
    fn credentials(&self) -> Result<VdsCredentials, BillmgrError> {
        match self.store.load(&self.profile) {
            Ok(Some(credentials)) => Ok(credentials),
            Ok(None) => Err(BillmgrError::NoCredentials {
                profile: self.profile.clone(),
            }),
            Err(err) => Err(BillmgrError::Store(err.to_string())),
        }
    }

    /// HTTP-запрос к панели: метод, query и, для POST-функций, тело формы.
    fn build_request(
        &self,
        method: HttpMethod,
        query: &[(String, String)],
        form: Option<&[(String, String)]>,
    ) -> Result<reqwest::Request, BillmgrError> {
        let mut builder = match method {
            HttpMethod::Get => self.http.get(self.panel_url()),
            HttpMethod::Post => self.http.post(self.panel_url()),
        };
        builder = builder.query(query);
        if let Some(form) = form {
            builder = builder.form(form);
        }
        builder
            .build()
            .map_err(|err| BillmgrError::Network(err.to_string()))
    }

    /// URL панели: путь базы всегда заканчивается на `/`, чтобы `join` добавил сегмент
    /// `/billmgr`, а не заменил последний сегмент пути базы.
    fn panel_url(&self) -> reqwest::Url {
        let mut url = self.base_url.clone();
        if !url.path().ends_with('/') {
            let path = format!("{}/", url.path());
            url.set_path(&path);
        }
        url.join("billmgr").unwrap_or(url)
    }

    /// Cookie-сессия панели, если она уже есть в хранилище клиента: по ней решается,
    /// нужен ли вход до первого запроса.
    fn session_cookie(&self) -> Option<reqwest::header::HeaderValue> {
        self.jar.cookies(&self.panel_url())
    }

    /// Читает тело ответа в пределах `max_response_bytes`; переполнение —
    /// [`BillmgrError::TooLarge`] (тело целиком не скачивается).
    async fn read_body(&self, mut response: reqwest::Response) -> Result<Vec<u8>, BillmgrError> {
        let max = self.max_response_bytes;
        if let Some(len) = response.content_length()
            && len > max as u64
        {
            return Err(BillmgrError::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| BillmgrError::Network(err.to_string()))?
        {
            if body.len() + chunk.len() > max {
                return Err(BillmgrError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Значения, которые не должны попасть агенту: пароль профиля (если его удаётся
    /// прочитать) и cookie сессии панели. Ядро вырезает их из ответов и ошибок как
    /// защиту в глубину: панель могла бы отразить их в ответе.
    pub fn known_secrets(&self) -> Vec<String> {
        let password = self.store.load(&self.profile).ok().flatten();
        let mut secrets = self.secrets(password.as_ref().map(VdsCredentials::password));
        secrets.extend(cookie_values(self.jar.cookies(&self.panel_url())));
        secrets.sort();
        secrets.dedup();
        secrets
    }

    /// Профиль, учётные данные которого использует клиент.
    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// Секреты текущего запроса: пароль и значение cookie сессии. Попадают в тексты
    /// ошибок только в вырезанном виде.
    fn secrets(&self, password: Option<&str>) -> Vec<String> {
        let mut secrets = Vec::new();
        if let Some(password) = password
            && !password.is_empty()
        {
            secrets.push(password.to_owned());
        }
        if let Some(cookie) = self.jar.cookies(&self.panel_url())
            && let Ok(cookie) = cookie.to_str()
            && !cookie.is_empty()
        {
            secrets.push(cookie.to_owned());
        }
        secrets
    }

    /// Заменяет секреты в тексте на `***`.
    fn clean(&self, secrets: &[String], text: impl Into<String>) -> String {
        let mut text = text.into();
        for secret in secrets {
            text = text.replace(secret.as_str(), "***");
        }
        text
    }
}

impl fmt::Debug for BillmgrClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Хранилище и cookie-хранилище в отладочный вывод не попадают.
        f.debug_struct("BillmgrClient")
            .field("base_url", &self.base_url.as_str())
            .field("profile", &self.profile)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

/// Значения отдельных cookie из заголовка `Cookie` (`a=1; b=2` → `1`, `2`). Короткие
/// значения не возвращаются: замена их в тексте задела бы обычные слова и числа.
pub fn cookie_values(header: Option<reqwest::header::HeaderValue>) -> Vec<String> {
    let Some(header) = header else {
        return Vec::new();
    };
    let Ok(text) = header.to_str() else {
        return Vec::new();
    };
    text.split(';')
        .filter_map(|pair| pair.split_once('='))
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| value.len() >= 8)
        .collect()
}

/// Ошибка панели в любом из двух форматов ответа.
///
/// - Классический: `{"error": {"code": 2, "msg": "..."}}` — код числом или строкой,
///   есть и вариант `scode`.
/// - Документный (формы, xjson): `{"doc": {"error": {"$type": "access", "msg":
///   {"$": "..."}, "stack": {"action": {"$user": "", "$level": "0"}}}}}` — кода нет,
///   есть тип ошибки и пользователь, от имени которого пришёл ответ.
#[derive(Debug)]
struct PanelFailure {
    /// Числовой код; в документном формате его нет.
    code: Option<i64>,
    message: String,
    /// Сессии нет: классический код 2 или документная ошибка доступа анонима
    /// (тип `access` с пустым пользователем).
    session_lost: bool,
}

/// Распознаёт ошибку панели в ответе; `None` — ответ не является ошибкой.
fn panel_failure(value: &Value) -> Option<PanelFailure> {
    // Классический формат. `error` без кода и сообщения — не маркер ошибки
    // (так отвечает пустой `{"doc": {}}`-подобный ответ), проверяем и документную.
    if let Some(error) = value.get("error") {
        let code = error
            .get("code")
            .or_else(|| error.get("scode"))
            .and_then(|code| {
                code.as_i64()
                    .or_else(|| code.as_str().and_then(|code| code.parse().ok()))
            });
        let msg = error.get("msg");
        if code.is_none() && msg.is_none() {
            return panel_failure_doc(value);
        }
        let message = match msg {
            Some(Value::String(message)) => message.clone(),
            Some(message) => message.to_string(),
            None => error.to_string(),
        };
        return Some(PanelFailure {
            session_lost: code == Some(CODE_NOT_AUTHORIZED),
            code,
            message,
        });
    }

    panel_failure_doc(value)
}

/// Документный формат: `doc.error` с типом, сообщением и стеком действия.
fn panel_failure_doc(value: &Value) -> Option<PanelFailure> {
    let error = value.get("doc")?.get("error")?;
    let message = match error.get("msg") {
        Some(Value::String(message)) => message.clone(),
        Some(message) => message
            .get("$")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        None => String::new(),
    };
    let error_type = error.get("$type").and_then(Value::as_str).unwrap_or("");
    let user = error
        .get("stack")
        .and_then(|stack| stack.get("action"))
        .and_then(|action| action.get("$user"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Some(PanelFailure {
        code: None,
        message,
        // Доступ анонима: пользователь пуст — значит сессии не было.
        session_lost: error_type == "access" && user.is_empty(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::InMemoryStore;
    use crate::error::MAX_ERROR_BODY_BYTES;
    use serde_json::json;
    use wiremock::matchers::{any, body_string_contains, header, method, path, query_param};
    use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};

    const LOGIN: &str = "tester";
    const PASSWORD: &str = "test-password-LEAKCHECK-1";
    const COOKIE: &str = "mgrsid=test-session-cookie-1";

    /// Клиент с учётными данными профиля `default` в хранилище в памяти.
    fn client(server: &MockServer, max_response_bytes: usize) -> BillmgrClient {
        let store = Arc::new(InMemoryStore::new());
        store
            .save("default", &VdsCredentials::new(LOGIN, PASSWORD))
            .unwrap();
        BillmgrClient::new(
            reqwest::Url::parse(&server.uri()).unwrap(),
            store,
            "default".to_owned(),
            max_response_bytes,
        )
        .unwrap()
    }

    /// Тело запроса содержит все перечисленные фрагменты (форма urlencoded).
    struct BodyContains(&'static [&'static str]);

    impl Match for BodyContains {
        fn matches(&self, request: &Request) -> bool {
            let body = String::from_utf8_lossy(&request.body).into_owned();
            self.0.iter().all(|part| body.contains(part))
        }
    }

    /// Успешный вход: пароль уходит только формой, не в query; сессия — cookie.
    async fn mount_auth(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/billmgr"))
            .and(body_string_contains("func=auth&sfrom=ajax"))
            .and(BodyContains(&[
                "username=tester",
                "password=test-password-LEAKCHECK-1",
            ]))
            .respond_with(|req: &Request| {
                assert!(!req.url.as_str().contains(PASSWORD), "{}", req.url);
                ResponseTemplate::new(200)
                    .set_body_json(json!({"doc": {}}))
                    .append_header("set-cookie", COOKIE)
            })
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn session_cookie_is_carried_to_next_call() {
        let server = MockServer::start().await;
        mount_auth(&server).await;
        // Сессии ещё нет: вход происходит до первого вызова, cookie из входа
        // уходит с запросом сразу.
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .and(query_param("out", "json"))
            .and(header("cookie", COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"vhost": []})))
            .expect(1)
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let result = client.call(&FuncCall::get("vhost")).await.unwrap();
        assert_eq!(result, json!({"vhost": []}));
        // Два запроса: вход, вызов с cookie из входа.
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn call_path_sends_query_and_parses_response() {
        let server = MockServer::start().await;
        mount_auth(&server).await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 2, "msg": "Not authorized"}
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .and(header("cookie", COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .expect(1)
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let query = vec![
            ("func".to_owned(), "vhost".to_owned()),
            ("out".to_owned(), "json".to_owned()),
        ];
        let result = client
            .call_path("/billmgr", &query, HttpMethod::Get)
            .await
            .unwrap();
        assert_eq!(result, json!({"ok": true}));
    }

    #[tokio::test]
    async fn call_path_only_allows_billmgr() {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        for bad in [
            "/v1/other",
            "/billmgr/",
            "/admin",
            "https://evil.example/billmgr",
        ] {
            let err = client
                .call_path(bad, &[], HttpMethod::Get)
                .await
                .unwrap_err();
            assert!(
                matches!(err, BillmgrError::InvalidPath(_)),
                "{bad}: {err:?}"
            );
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn rejected_login_is_auth_rejected_without_password() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("func=auth&sfrom=ajax"))
            .respond_with(|req: &Request| {
                assert!(!req.url.as_str().contains(PASSWORD), "{}", req.url);
                // Панель «отражает» пароль в сообщении ошибки — проверяем вырезание.
                ResponseTemplate::new(200).set_body_json(json!({
                    "error": {
                        "code": 3,
                        "msg": format!("bad login or password: {PASSWORD}"),
                    }
                }))
            })
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 2, "msg": "Not authorized"}
            })))
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        assert!(matches!(err, BillmgrError::AuthRejected), "{err:?}");
        assert!(!err.to_string().contains(PASSWORD), "{err}");
        assert!(!format!("{err:?}").contains(PASSWORD), "{err:?}");
    }

    #[tokio::test]
    async fn session_loss_triggers_single_relogin_and_retry() {
        let server = MockServer::start().await;
        // Первый запрос получает потерю сессии, повтор — успех с cookie.
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .and(query_param("elid", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 2, "msg": "Not authorized"}
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .and(header("cookie", COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"vhost": []})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("func=auth&sfrom=ajax"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"doc": {}}))
                    .append_header("set-cookie", COOKIE),
            )
            // Вход до вызова и повторный после потери сессии.
            .expect(2)
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let call = FuncCall::get("vhost").with_param("elid", "1");
        let result = client.call(&call).await.unwrap();
        assert_eq!(result, json!({"vhost": []}));
        // Ровно четыре запроса: вход до вызова, вызов, повторный вход, один повтор.
        assert_eq!(server.received_requests().await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn session_loss_twice_is_session_expired() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"scode": 2, "msg": "Not authorized"}
            })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("func=auth&sfrom=ajax"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"doc": {}})))
            .expect(2)
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        assert!(matches!(err, BillmgrError::SessionExpired), "{err:?}");
        // Четыре запроса: вход до вызова, вызов, повторный вход, повтор.
        assert_eq!(server.received_requests().await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn missing_credentials_fail_without_request() {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let client = BillmgrClient::new(
            reqwest::Url::parse(&server.uri()).unwrap(),
            Arc::new(InMemoryStore::new()),
            "default".to_owned(),
            1024 * 1024,
        )
        .unwrap();
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        assert!(matches!(err, BillmgrError::NoCredentials { .. }), "{err:?}");
        assert_eq!(server.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn oversized_response_is_too_large() {
        let server = MockServer::start().await;
        mount_auth(&server).await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": "x".repeat(2000)
            })))
            .mount(&server)
            .await;

        let client = client(&server, 1000);
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        assert!(matches!(err, BillmgrError::TooLarge), "{err:?}");
    }

    #[tokio::test]
    async fn http_error_carries_truncated_body() {
        let server = MockServer::start().await;
        mount_auth(&server).await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(502).set_body_string("x".repeat(20000)))
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        match err {
            BillmgrError::Http { status, body } => {
                assert_eq!(status, 502);
                assert!(
                    body.len() <= MAX_ERROR_BODY_BYTES + " (truncated)".len(),
                    "{}",
                    body.len()
                );
                assert!(body.ends_with("(truncated)"));
            }
            other => panic!("ожидалась Http, получено {other:?}"),
        }
    }

    #[tokio::test]
    async fn invalid_json_is_json_error() {
        let server = MockServer::start().await;
        mount_auth(&server).await;
        // Вход отвечает HTML (редирект-страница кабинета) — это успех входа;
        // HTML в ответе данных — ошибка разбора.
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .and(header("cookie", COOKIE))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>gate</html>"))
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        assert!(matches!(err, BillmgrError::Json(_)), "{err:?}");
    }

    #[tokio::test]
    async fn panel_error_carries_code_and_message() {
        let server = MockServer::start().await;
        mount_auth(&server).await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 5, "msg": "No such object"}
            })))
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        assert!(
            matches!(err, BillmgrError::Panel { code: 5, .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("No such object"), "{err}");
    }

    #[tokio::test]
    async fn cookie_is_cut_from_error_text() {
        let server = MockServer::start().await;
        mount_auth(&server).await;
        // Потеря сессии на первом вызове, чтобы вход успел поставить cookie.
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 2, "msg": "Not authorized"}
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        // Панель «отражает» заголовок cookie в теле ошибки — клиент вырезает его.
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(|req: &Request| {
                let cookie = req
                    .headers
                    .get("cookie")
                    .map(|value| value.to_str().unwrap_or_default())
                    .unwrap_or_default();
                ResponseTemplate::new(400).set_body_string(format!("bad request: {cookie}"))
            })
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        let err = client.call(&FuncCall::get("vhost")).await.unwrap_err();
        assert!(matches!(err, BillmgrError::Http { .. }), "{err:?}");
        assert!(!err.to_string().contains(COOKIE), "{err}");
        assert!(!format!("{err:?}").contains(COOKIE), "{err:?}");
        assert!(err.to_string().contains("***"), "{err}");
    }

    #[test]
    fn error_shapes_are_recognized() {
        // Классический формат: код числом, строкой и через scode.
        let classic = json!({"error": {"code": 2, "msg": "Not authorized"}});
        let failure = panel_failure(&classic).expect("классическая ошибка");
        assert!(failure.session_lost);
        assert_eq!(failure.code, Some(2));
        assert_eq!(failure.message, "Not authorized");

        let scode = json!({"error": {"scode": "5", "msg": "denied"}});
        let failure = panel_failure(&scode).expect("классическая ошибка");
        assert!(!failure.session_lost);
        assert_eq!(failure.code, Some(5));

        assert!(panel_failure(&json!({"error": {}})).is_none());

        // Документный формат (реальный ответ панели vds.sh анониму).
        let form = json!({
            "doc": {"error": {
                "$lang": "ru",
                "$object": "function",
                "$type": "access",
                "msg": {"$": "У вас недостаточно прав на выполнение функции 'vds'"},
                "stack": {"action": {"$level": "0", "$user": "", "$": "vds"}}
            }}
        });
        let failure = panel_failure(&form).expect("документная ошибка");
        assert!(
            failure.session_lost,
            "аноним должен распознаваться как потеря сессии"
        );
        assert_eq!(failure.code, None);
        assert!(failure.message.contains("недостаточно прав"));

        // Документная ошибка доступа известного пользователя — не потеря сессии.
        let form_of_user = json!({
            "doc": {"error": {
                "$type": "access",
                "msg": {"$": "недостаточно прав"},
                "stack": {"action": {"$level": "29", "$user": "admin"}}
            }}
        });
        let failure = panel_failure(&form_of_user).expect("документная ошибка");
        assert!(!failure.session_lost);

        assert!(panel_failure(&json!({"doc": {}})).is_none());
        assert!(panel_failure(&json!({"doc": {"elem": []}})).is_none());
    }

    #[tokio::test]
    async fn user_agent_is_sent() {
        let server = MockServer::start().await;
        // Вход требует корректного User-Agent.
        Mock::given(method("POST"))
            .and(body_string_contains("func=auth&sfrom=ajax"))
            .and(header(
                "user-agent",
                concat!("vds-sh-mcp/", env!("CARGO_PKG_VERSION")),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"doc": {}}))
                    .append_header("set-cookie", COOKIE),
            )
            // Вход до вызова и повторный после потери сессии.
            .expect(2..)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 2, "msg": "Not authorized"}
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(query_param("func", "vhost"))
            .and(header(
                "user-agent",
                concat!("vds-sh-mcp/", env!("CARGO_PKG_VERSION")),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"vhost": []})))
            .expect(1)
            .mount(&server)
            .await;

        let client = client(&server, 1024 * 1024);
        client.call(&FuncCall::get("vhost")).await.unwrap();
    }

    #[test]
    fn client_debug_does_not_show_secrets() {
        let client = BillmgrClient::new(
            reqwest::Url::parse("https://vds.sh").unwrap(),
            Arc::new(InMemoryStore::new()),
            "default".to_owned(),
            1024 * 1024,
        )
        .unwrap();
        let debug = format!("{client:?}");
        assert!(!debug.contains("password"), "{debug}");
        assert!(!debug.contains("store"), "{debug}");
    }
}
