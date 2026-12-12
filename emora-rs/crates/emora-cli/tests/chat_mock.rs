//! Chat end-to-end offline: ChatEngine + mock ChatLlm + registry tool
//! terfilter toolset, sesi tersimpan ke disk format JS.

use std::sync::Arc;

use emora_cli::runtime::{filtered_registry, AppContext};
use emora_engine::{AskOptions, BoxFuture, ChatConfig, ChatEngine, ChatLlm};
use emora_provider::{AiMessage, Message, ProviderError, ToolDefinition};
use emora_tools::ToolContext;

struct MockLlm;

impl ChatLlm for MockLlm {
    fn invoke<'a>(
        &'a self,
        messages: &'a [Message],
        _tools: &'a [ToolDefinition],
    ) -> BoxFuture<'a, Result<AiMessage, ProviderError>> {
        Box::pin(async move {
            let last_user = messages
                .iter()
                .rev()
                .find_map(|m| match m {
                    Message::Human(text) => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            Ok(AiMessage::text(format!("echo: {last_user}")))
        })
    }
    fn provider_key(&self) -> &str {
        "mock"
    }
    fn model(&self) -> &str {
        "mock-1"
    }
}

#[tokio::test]
async fn ask_with_mock_llm_saves_session() {
    let dir = std::env::temp_dir().join(format!("emora-chat-mock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let registry = Arc::new(filtered_registry(&dir));
    assert!(registry.names().len() >= 15, "{:?}", registry.names());
    assert!(registry.get("knowledge_library").is_some());
    assert!(registry.get("skill_factory").is_some());
    let mut cfg = ChatConfig::new(dir.clone());
    cfg.memory_dir = dir.join("memory");
    cfg.model_name = "mock-1".into();
    cfg.provider = "mock".into();
    let mut tool_ctx = ToolContext::new(dir.clone());
    tool_ctx.session_id = "sesi-mock".into();
    let engine = ChatEngine::new(cfg, Arc::new(MockLlm), registry, tool_ctx);
    let answer = engine
        .ask("sesi-mock", "halo emora", AskOptions::default())
        .await
        .unwrap();
    assert!(answer.contains("halo emora"), "{answer}");
    let saved = std::fs::read_to_string(dir.join("memory/sesi-mock.json")).unwrap();
    assert!(saved.contains("halo emora"));
    // AppContext env snapshot tidak menyentuh config asli repo.
    let ctx = AppContext::new(dir.clone());
    assert_eq!(ctx.root, dir);
    std::fs::remove_dir_all(dir).ok();
}
