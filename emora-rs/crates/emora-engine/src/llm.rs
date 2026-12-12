//! Trait LLM untuk chat engine — padanan objek LangChain chat model yang
//! dioper ke `ask(llm, tools, ...)` di JS. Implementasi produksi adalah
//! [`emora_provider::LlmClient`]; test memakai mock sendiri.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use emora_provider::{AiMessage, LlmClient, Message, ProviderError, ToolDefinition};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Satu model chat yang bisa di-invoke dengan daftar tool eksplisit.
///
/// Di JS tool ter-bind saat `createLLM(tools)` dan `ask()` menerima array
/// tool terpisah untuk eksekusi; di Rust definisi tool dioper per invoke
/// (padanan `LlmClient::invoke_with_tools`), jadi lazy-tool resolution
/// benar-benar berlaku ke panggilan utama — di JS hasil resolusi hanya
/// dipakai saat membangun LLM failover (divergensi disengaja, lebih benar).
pub trait ChatLlm: Send + Sync {
    fn invoke<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [ToolDefinition],
    ) -> BoxFuture<'a, Result<AiMessage, ProviderError>>;

    /// Kunci provider (`detectProvider()` di JS); kosong bila tak dikenal.
    fn provider_key(&self) -> &str {
        ""
    }

    /// ID model aktif (`process.env.MODEL_NAME` di JS).
    fn model(&self) -> &str {
        ""
    }
}

impl ChatLlm for LlmClient {
    fn invoke<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [ToolDefinition],
    ) -> BoxFuture<'a, Result<AiMessage, ProviderError>> {
        Box::pin(async move { self.invoke_with_tools(messages, tools).await })
    }

    fn provider_key(&self) -> &str {
        LlmClient::provider_key(self)
    }

    fn model(&self) -> &str {
        LlmClient::model(self)
    }
}

impl<T: ChatLlm + ?Sized> ChatLlm for Arc<T> {
    fn invoke<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [ToolDefinition],
    ) -> BoxFuture<'a, Result<AiMessage, ProviderError>> {
        (**self).invoke(messages, tools)
    }

    fn provider_key(&self) -> &str {
        (**self).provider_key()
    }

    fn model(&self) -> &str {
        (**self).model()
    }
}

/// Token pembatalan — padanan `AbortSignal` yang dioper ke `ask()`.
/// Membatalkan token membuat loop berhenti di titik cek berikutnya dan
/// invoke yang sedang jalan di-drop (future dibatalkan).
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<std::sync::atomic::AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        CancelToken::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Error yang dilempar `ask()` — padanan `throw err` di JS.
/// `aborted` meniru `err.aborted` (dibatalkan user / approval ditolak),
/// `is_user_abort` meniru `err.isUserAbort`.
#[derive(Debug, Clone)]
pub struct EngineError {
    pub message: String,
    pub status: Option<u16>,
    pub code: Option<String>,
    pub aborted: bool,
    pub is_user_abort: bool,
}

impl EngineError {
    pub fn new(message: impl Into<String>) -> Self {
        EngineError {
            message: message.into(),
            status: None,
            code: None,
            aborted: false,
            is_user_abort: false,
        }
    }

    /// Padanan `abortError()` di chat.js.
    pub fn aborted() -> Self {
        EngineError {
            message: "Dibatalkan oleh user.".to_string(),
            status: None,
            code: None,
            aborted: true,
            is_user_abort: false,
        }
    }

    /// Approval tool ditolak (JS: `err.aborted = true; err.isUserAbort = true`).
    pub fn user_abort(reason: impl Into<String>) -> Self {
        EngineError {
            message: reason.into(),
            status: None,
            code: None,
            aborted: true,
            is_user_abort: true,
        }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for EngineError {}

impl From<ProviderError> for EngineError {
    fn from(e: ProviderError) -> Self {
        EngineError {
            message: e.message,
            status: e.status,
            code: e.code,
            aborted: false,
            is_user_abort: false,
        }
    }
}

pub type EngineResult<T> = Result<T, EngineError>;
