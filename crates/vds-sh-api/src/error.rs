//! Ошибки клиента billmgr.
//!
//! Тексты ошибок адресованы MCP-клиенту и не содержат секретов: пароль, cookie и
//! идентификатор сессии в них не попадают.

/// Предельный размер тела ответа панели, встраиваемого в [`BillmgrError::Http`]:
/// тело не-2xx попадает в ошибку только в пределах 8 КиБ.
pub const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// Ошибка клиента billmgr.
#[derive(Debug, thiserror::Error)]
pub enum BillmgrError {
    /// Сбой сети, соединения или HTTP-клиента; в тексте только диагностика reqwest.
    #[error("network error: {0}")]
    Network(String),

    /// Панель отклонила вход: неверный логин или пароль.
    #[error(
        "vds.sh rejected the login; store the right login and password with `vds-sh-mcp auth login`"
    )]
    AuthRejected,

    /// Сессия потеряна и не восстановилась даже после повторного входа.
    #[error("the billmgr session has expired even after a new login")]
    SessionExpired,

    /// В хранилище нет учётных данных профиля.
    #[error(
        "no credentials are stored for profile `{profile}`; store them with `vds-sh-mcp auth login --profile {profile}`"
    )]
    NoCredentials { profile: String },

    /// Системное хранилище учётных данных недоступно или запись повреждена.
    #[error("credential store error: {0}")]
    Store(String),

    /// Панель ответила не-2xx; тело ошибки не длиннее [`MAX_ERROR_BODY_BYTES`].
    #[error("billmgr returned HTTP {status}: {body}")]
    Http { status: u16, body: String },

    /// Панель вернула ошибку `{"error": {...}}` с кодом, отличным от «не авторизован».
    #[error("billmgr returned error {code}: {message}")]
    Panel { code: i64, message: String },

    /// Тело ответа не разбирается как JSON.
    #[error("billmgr response is not valid JSON: {0}")]
    Json(String),

    /// Тело ответа больше лимита [`crate::client::DEFAULT_MAX_RESPONSE_BYTES`] клиента.
    #[error("the billmgr response is too large; narrow the request or paginate")]
    TooLarge,

    /// Путь запроса вне `/billmgr`: произвольные адреса и пути панели запрещены.
    #[error("only the /billmgr path is allowed, got `{0}`")]
    InvalidPath(String),
}

/// Тело не-2xx в тексте ошибки: не длиннее [`MAX_ERROR_BODY_BYTES`], обрезка идёт по
/// границе символа, чтобы не разорвать многобайтовый символ.
pub(crate) fn truncated_body(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if text.len() <= MAX_ERROR_BODY_BYTES {
        return text.into_owned();
    }
    let mut cut = MAX_ERROR_BODY_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut text = text[..cut].to_owned();
    text.push_str(" (truncated)");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_body_is_truncated_on_char_boundary() {
        // 5000 двухбайтовых символов = 10000 байт: лимит не пройдёт посреди символа.
        let body = "ё".repeat(5000);
        let text = truncated_body(body.as_bytes());
        assert!(
            text.len() <= MAX_ERROR_BODY_BYTES + " (truncated)".len(),
            "{}",
            text.len()
        );
        assert!(text.ends_with("(truncated)"));
        let cut = text.trim_end_matches(" (truncated)");
        assert!(cut.chars().all(|c| c == 'ё'), "символ разорван: {cut:?}");
    }

    #[test]
    fn short_body_stays_as_is() {
        assert_eq!(truncated_body(b"Bad gateway"), "Bad gateway");
        // Недопустимая UTF-8 последовательность заменяется без паники.
        assert_eq!(truncated_body(&[0xFF, 0xFE]), "\u{FFFD}\u{FFFD}");
    }
}
