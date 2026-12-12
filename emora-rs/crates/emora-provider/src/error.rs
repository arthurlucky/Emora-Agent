//! Provider error type.
//!
//! JS callers (core/chat.js, core/errorClassifier.js, provider/resilient.js)
//! inspect `err.status`, `err.code`, and `err.message`; this struct carries
//! the same three fields so Fase 4 can classify identically.

use std::fmt;

#[derive(Debug, Clone)]
pub struct ProviderError {
    pub message: String,
    /// HTTP status when the failure came from an HTTP response.
    pub status: Option<u16>,
    /// Provider error code (e.g. "invalid_api_key") when reported.
    pub code: Option<String>,
}

impl ProviderError {
    pub fn new(message: impl Into<String>) -> Self {
        ProviderError {
            message: message.into(),
            status: None,
            code: None,
        }
    }

    pub fn http(status: u16, message: impl Into<String>, code: Option<String>) -> Self {
        ProviderError {
            message: message.into(),
            status: Some(status),
            code,
        }
    }

    /// Parse an OpenAI/Anthropic-style error body:
    /// `{"error": {"message": …, "code": …, "type": …}}` (code may be a
    /// number on some gateways). Falls back to the raw body text.
    pub fn from_http_body(status: u16, body: &str) -> Self {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
            let err = v.get("error").unwrap_or(&v);
            let message = err
                .get("message")
                .and_then(|m| m.as_str())
                .map(str::to_string);
            let code = err
                .get("code")
                .and_then(|c| match c {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .or_else(|| err.get("type").and_then(|t| t.as_str()).map(str::to_string));
            if let Some(message) = message {
                return ProviderError::http(status, message, code);
            }
        }
        let trimmed = body.trim();
        let message = if trimmed.is_empty() {
            format!("HTTP {status}")
        } else {
            trimmed.chars().take(500).collect()
        };
        ProviderError::http(status, message, None)
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ProviderError {}

impl From<reqwest::Error> for ProviderError {
    fn from(e: reqwest::Error) -> Self {
        // reqwest messages embed the URL but never headers/keys.
        ProviderError {
            message: e.to_string(),
            status: e.status().map(|s| s.as_u16()),
            code: None,
        }
    }
}

pub type Result<T> = std::result::Result<T, ProviderError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_error_bodies() {
        let e = ProviderError::from_http_body(
            401,
            r#"{"error":{"message":"Invalid API Key","code":"invalid_api_key"}}"#,
        );
        assert_eq!(e.status, Some(401));
        assert_eq!(e.message, "Invalid API Key");
        assert_eq!(e.code.as_deref(), Some("invalid_api_key"));

        // Anthropic shape: code absent, type present.
        let e = ProviderError::from_http_body(
            429,
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#,
        );
        assert_eq!(e.message, "slow down");
        assert_eq!(e.code.as_deref(), Some("rate_limit_error"));

        let e = ProviderError::from_http_body(502, "Bad Gateway");
        assert_eq!(e.message, "Bad Gateway");
        let e = ProviderError::from_http_body(500, "");
        assert_eq!(e.message, "HTTP 500");
    }
}
