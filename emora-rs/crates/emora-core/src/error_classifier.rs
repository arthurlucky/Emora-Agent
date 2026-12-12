//! Port of `core/errorClassifier.js` — LLM API error classification and
//! recovery strategy. Branch order matches the JS exactly (auth before
//! billing before rate-limit, etc.), since several checks overlap.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Retry,
    RetryWithBackoff,
    /// Caller must compress messages before retrying.
    RetryCompacted,
    Abort,
}

impl Recovery {
    pub fn as_str(&self) -> &'static str {
        match self {
            Recovery::Retry => "retry",
            Recovery::RetryWithBackoff => "retry_backoff",
            Recovery::RetryCompacted => "retry_compacted",
            Recovery::Abort => "abort",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Auth,
    Billing,
    RateLimit,
    Overloaded,
    ContextOverflow,
    Timeout,
    MalformedToolCall,
    ToolsRequireJinja,
    ServerError,
    ConnectionRefused,
    Unknown,
}

impl ErrorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ErrorKind::Auth => "auth",
            ErrorKind::Billing => "billing",
            ErrorKind::RateLimit => "rate_limit",
            ErrorKind::Overloaded => "overloaded",
            ErrorKind::ContextOverflow => "context_overflow",
            ErrorKind::Timeout => "timeout",
            ErrorKind::MalformedToolCall => "malformed_tool_call",
            ErrorKind::ToolsRequireJinja => "tools_require_jinja",
            ErrorKind::ServerError => "server_error",
            ErrorKind::ConnectionRefused => "connection_refused",
            ErrorKind::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Classification {
    pub kind: ErrorKind,
    pub recovery: Recovery,
    pub delay_ms: Option<u64>,
}

/// The parts of a JS error object the classifier looks at
/// (`err.status`/`err.response.status`, `err.message`, `err.name`).
#[derive(Debug, Clone, Default)]
pub struct ApiErrorInfo {
    pub status: u16,
    pub message: String,
    pub name: Option<String>,
}

impl ApiErrorInfo {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        ApiErrorInfo {
            status,
            message: message.into(),
            name: None,
        }
    }
}

fn cls(kind: ErrorKind, recovery: Recovery, delay_ms: Option<u64>) -> Classification {
    Classification {
        kind,
        recovery,
        delay_ms,
    }
}

pub fn classify_error(err: &ApiErrorInfo) -> Classification {
    let status = err.status;
    let msg = err.message.to_lowercase();
    let has = |needle: &str| msg.contains(needle);

    if status == 401
        || status == 403
        || has("invalid api key")
        || has("unauthorized")
        || has("invalid_api_key")
    {
        return cls(ErrorKind::Auth, Recovery::Abort, None);
    }
    if status == 402
        || has("insufficient")
        || has("billing")
        || has("credit")
        || has("quota exceeded")
    {
        return cls(ErrorKind::Billing, Recovery::Abort, None);
    }
    if status == 429 || has("rate limit") || has("rate_limit") {
        return cls(ErrorKind::RateLimit, Recovery::RetryWithBackoff, Some(5000));
    }
    if status == 503 || status == 529 || has("overloaded") {
        return cls(
            ErrorKind::Overloaded,
            Recovery::RetryWithBackoff,
            Some(8000),
        );
    }

    const OVERFLOW_HINTS: &[&str] = &[
        "context length",
        "context_length_exceeded",
        "maximum context",
        "too many tokens",
        "token limit",
        "max_tokens",
        "request too large",
        "payload too large",
        "reduce the length",
        "input length exceeds",
    ];
    if status == 413 || OVERFLOW_HINTS.iter().any(|h| has(h)) {
        return cls(ErrorKind::ContextOverflow, Recovery::RetryCompacted, None);
    }

    if err.name.as_deref() == Some("TimeoutError")
        || has("timeout")
        || has("etimedout")
        || has("econnaborted")
    {
        return cls(ErrorKind::Timeout, Recovery::Retry, Some(1000));
    }

    if status == 400 && (has("tool_use") || has("tool call")) {
        return cls(ErrorKind::MalformedToolCall, Recovery::Retry, None);
    }

    // Ollama/llama.cpp without --jinja: server config problem, abort fast.
    if has("--jinja")
        || has("requires jinja")
        || (has("tools param") && has("jinja"))
        || has("does not support tools")
        || has("does not support function")
        || has("tools are not supported")
    {
        return cls(ErrorKind::ToolsRequireJinja, Recovery::Abort, None);
    }

    if (500..600).contains(&status) {
        return cls(
            ErrorKind::ServerError,
            Recovery::RetryWithBackoff,
            Some(3000),
        );
    }

    if has("econnrefused") || has("enotfound") {
        return cls(ErrorKind::ConnectionRefused, Recovery::Abort, None);
    }

    cls(ErrorKind::Unknown, Recovery::Abort, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    // No JS test file exists for errorClassifier; these cover every branch
    // in JS order.
    #[test]
    fn auth_and_billing_abort() {
        assert_eq!(
            classify_error(&ApiErrorInfo::new(401, "")).kind,
            ErrorKind::Auth
        );
        assert_eq!(
            classify_error(&ApiErrorInfo::new(0, "Invalid API key provided")).kind,
            ErrorKind::Auth
        );
        assert_eq!(
            classify_error(&ApiErrorInfo::new(402, "")).recovery,
            Recovery::Abort
        );
        assert_eq!(
            classify_error(&ApiErrorInfo::new(0, "insufficient credit")).kind,
            ErrorKind::Billing
        );
    }

    #[test]
    fn rate_limit_and_overloaded_backoff() {
        let r = classify_error(&ApiErrorInfo::new(429, ""));
        assert_eq!(r.kind, ErrorKind::RateLimit);
        assert_eq!(r.delay_ms, Some(5000));
        let r = classify_error(&ApiErrorInfo::new(529, "overloaded"));
        assert_eq!(r.kind, ErrorKind::Overloaded);
        assert_eq!(r.delay_ms, Some(8000));
    }

    #[test]
    fn context_overflow_compacts() {
        let r = classify_error(&ApiErrorInfo::new(400, "maximum context length exceeded"));
        assert_eq!(r.kind, ErrorKind::ContextOverflow);
        assert_eq!(r.recovery, Recovery::RetryCompacted);
        assert_eq!(
            classify_error(&ApiErrorInfo::new(413, "")).kind,
            ErrorKind::ContextOverflow
        );
    }

    #[test]
    fn timeout_malformed_and_jinja() {
        let mut e = ApiErrorInfo::new(0, "request failed");
        e.name = Some("TimeoutError".to_string());
        assert_eq!(classify_error(&e).kind, ErrorKind::Timeout);
        assert_eq!(
            classify_error(&ApiErrorInfo::new(400, "invalid tool_use block")).kind,
            ErrorKind::MalformedToolCall
        );
        assert_eq!(
            classify_error(&ApiErrorInfo::new(400, "model does not support tools")).kind,
            ErrorKind::ToolsRequireJinja
        );
    }

    #[test]
    fn server_connection_and_unknown() {
        assert_eq!(
            classify_error(&ApiErrorInfo::new(500, "")).kind,
            ErrorKind::ServerError
        );
        assert_eq!(
            classify_error(&ApiErrorInfo::new(
                0,
                "connect ECONNREFUSED 127.0.0.1:11434"
            ))
            .kind,
            ErrorKind::ConnectionRefused
        );
        let r = classify_error(&ApiErrorInfo::new(418, "teapot"));
        assert_eq!(r.kind, ErrorKind::Unknown);
        assert_eq!(r.recovery, Recovery::Abort);
    }
}
