//! Port of `provider/resilient.js`: retry with backoff + profile fallback.
//! Policy (per JS header): automatic failover, then report one line —
//! the `[RESILIENT]` log lines go to stderr here (JS used utils/logger).

use std::future::Future;
use std::time::Duration;

use crate::env::Env;
use crate::error::ProviderError;

const RETRYABLE_STATUS: [u16; 5] = [429, 500, 502, 503, 504];
pub const DEFAULT_RETRIES: u32 = 2;

/// Port of `isRetryableError`: status in {429,500,502,503,504}, else the
/// message regex /429|rate.?limit|timeout|timed out|econnreset|enotfound|
/// socket hang up|temporarily|overloaded|503|502|504/i.
pub fn is_retryable_error(err: &ProviderError) -> bool {
    if let Some(status) = err.status {
        if RETRYABLE_STATUS.contains(&status) {
            return true;
        }
    }
    let msg = err.message.to_lowercase();
    const NEEDLES: [&str; 11] = [
        "429",
        "timeout",
        "timed out",
        "econnreset",
        "enotfound",
        "socket hang up",
        "temporarily",
        "overloaded",
        "503",
        "502",
        "504",
    ];
    if NEEDLES.iter().any(|n| msg.contains(n)) {
        return true;
    }
    // rate.?limit — "rate" + optional single char + "limit"
    let bytes = msg.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"rate" {
            let rest = &msg[i + 4..];
            if rest.starts_with("limit") || (rest.len() > 5 && rest[1..].starts_with("limit")) {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[derive(Debug, Clone, Copy)]
pub struct RetryOptions {
    pub retries: u32,
    pub base_delay_ms: u64,
    pub timeout_ms: u64,
}

impl Default for RetryOptions {
    fn default() -> Self {
        RetryOptions {
            retries: DEFAULT_RETRIES,
            base_delay_ms: 500,
            timeout_ms: 60_000,
        }
    }
}

/// Port of `withRetry(fn, opts)`: `fn(attempt)` with a per-attempt timeout
/// (`timeout {ms}ms` error), exponential backoff `base * 2^attempt`,
/// non-retryable errors throw immediately.
pub async fn with_retry<T, F, Fut>(mut f: F, opts: RetryOptions) -> Result<T, ProviderError>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<T, ProviderError>>,
{
    let mut attempt = 0;
    loop {
        let result = tokio::time::timeout(Duration::from_millis(opts.timeout_ms), f(attempt)).await;
        let err = match result {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(e)) => e,
            Err(_) => ProviderError::new(format!("timeout {}ms", opts.timeout_ms)),
        };
        if attempt >= opts.retries || !is_retryable_error(&err) {
            return Err(err);
        }
        let delay = opts.base_delay_ms * 2u64.pow(attempt);
        eprintln!(
            "[RESILIENT] attempt {} gagal ({}). Retry {}ms.",
            attempt + 1,
            err.message,
            delay
        );
        tokio::time::sleep(Duration::from_millis(delay)).await;
        attempt += 1;
    }
}

/// Port of `fallbackList()`: FALLBACK_PROFILES="a,b,c", max 5.
pub fn fallback_list(env: &Env) -> Vec<String> {
    env.raw("FALLBACK_PROFILES")
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .take(5)
        .collect()
}

#[derive(Debug)]
pub struct FallbackOutcome<T> {
    pub profile: String,
    pub result: T,
    pub failed_over: bool,
}

/// Port of `callWithFallback(primary, fallbacks, tryCall)` with explicit
/// retry options (JS hardcodes the defaults; see `call_with_fallback`).
pub async fn call_with_fallback_opts<T, F, Fut>(
    primary: &str,
    fallbacks: &[String],
    retry: RetryOptions,
    mut try_call: F,
) -> Result<FallbackOutcome<T>, ProviderError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<T, ProviderError>>,
{
    let mut order: Vec<String> = vec![primary.to_string()];
    for f in fallbacks {
        if !f.is_empty() && f != primary {
            order.push(f.clone());
        }
    }
    let mut last_err: Option<ProviderError> = None;
    for name in order {
        // withRetry closes over tryCall(name); the closure is FnMut, so
        // hand each attempt a fresh future from a re-borrow.
        let mut call = |_attempt: u32| try_call(name.clone());
        match with_retry(&mut call, retry).await {
            Ok(result) => {
                return Ok(FallbackOutcome {
                    failed_over: name != primary,
                    profile: name,
                    result,
                });
            }
            Err(err) => {
                eprintln!("[RESILIENT] profile '{name}' gagal: {}", err.message);
                last_err = Some(err);
            }
        }
    }
    Err(last_err.expect("order always contains primary"))
}

/// `callWithFallback` with JS default retry options.
pub async fn call_with_fallback<T, F, Fut>(
    primary: &str,
    fallbacks: &[String],
    try_call: F,
) -> Result<FallbackOutcome<T>, ProviderError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<T, ProviderError>>,
{
    call_with_fallback_opts(primary, fallbacks, RetryOptions::default(), try_call).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    fn err(status: Option<u16>, message: &str) -> ProviderError {
        ProviderError {
            message: message.to_string(),
            status,
            code: None,
        }
    }

    #[test]
    fn retryable_classification() {
        // JS test cases.
        assert!(is_retryable_error(&err(Some(429), "")));
        assert!(is_retryable_error(&err(None, "timeout of 30000ms")));
        assert!(!is_retryable_error(&err(Some(400), "bad request")));
        for s in [500, 502, 503, 504] {
            assert!(is_retryable_error(&err(Some(s), "")), "{s}");
        }
        for m in [
            "Rate limit exceeded",
            "rate-limit hit",
            "ratelimit",
            "request timed out",
            "ECONNRESET",
            "getaddrinfo ENOTFOUND api.example.com",
            "socket hang up",
            "temporarily unavailable",
            "Overloaded",
            "got 503 from upstream",
        ] {
            assert!(is_retryable_error(&err(None, m)), "{m}");
        }
        assert!(!is_retryable_error(&err(Some(401), "Invalid API Key")));
        assert!(!is_retryable_error(&err(None, "model not found")));
    }

    #[tokio::test]
    async fn with_retry_succeeds_after_one_failure() {
        let n = Arc::new(AtomicU32::new(0));
        let counter = n.clone();
        let out = with_retry(
            move |_attempt| {
                let counter = counter.clone();
                async move {
                    if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                        Err(err(Some(429), "429 rate limit"))
                    } else {
                        Ok("ok")
                    }
                }
            },
            RetryOptions {
                retries: 2,
                base_delay_ms: 1,
                timeout_ms: 5000,
            },
        )
        .await
        .unwrap();
        assert_eq!(out, "ok");
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn with_retry_no_retry_on_non_retryable() {
        let n = Arc::new(AtomicU32::new(0));
        let counter = n.clone();
        let res: Result<(), _> = with_retry(
            move |_attempt| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Err(err(Some(400), "bad request"))
                }
            },
            RetryOptions {
                retries: 2,
                base_delay_ms: 1,
                timeout_ms: 5000,
            },
        )
        .await;
        assert!(res.is_err());
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn with_retry_timeout_is_retryable() {
        let n = Arc::new(AtomicU32::new(0));
        let counter = n.clone();
        let res: Result<(), _> = with_retry(
            move |_attempt| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    Ok(())
                }
            },
            RetryOptions {
                retries: 1,
                base_delay_ms: 1,
                timeout_ms: 20,
            },
        )
        .await;
        let e = res.unwrap_err();
        assert_eq!(e.message, "timeout 20ms");
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn call_with_fallback_moves_to_backup() {
        let res = call_with_fallback_opts(
            "utama",
            &["cadangan".to_string()],
            RetryOptions {
                retries: 0,
                base_delay_ms: 1,
                timeout_ms: 5000,
            },
            |name| async move {
                if name == "utama" {
                    Err(err(Some(503), "503 overload"))
                } else {
                    Ok(format!("hasil-{name}"))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(res.profile, "cadangan");
        assert!(res.failed_over);
        assert_eq!(res.result, "hasil-cadangan");
    }

    #[test]
    fn fallback_list_parses_env_max_5() {
        let e = Env::from_pairs([("FALLBACK_PROFILES", " a, b ,,c,d,e,f,g ")]);
        assert_eq!(fallback_list(&e), ["a", "b", "c", "d", "e"]);
        assert!(fallback_list(&Env::default()).is_empty());
    }
}
