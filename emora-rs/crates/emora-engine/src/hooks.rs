//! Interface hook untuk subsistem Fase 6 (skill registry, plugin hooks,
//! knowledge library, pattern tracker, auto skill evaluator).
//!
//! Di JS `core/chat.js` mengimpor `core/skill.js` (→ skillRegistry),
//! `core/hooks.js` (→ pluginHooks) dan library secara dinamis, semuanya
//! fail-open: error diabaikan dan chat tetap jalan. Di Rust engine menerima
//! [`EngineHooks`] dari pemanggil; default [`NoopHooks`] meniru perilaku
//! "tidak ada skill/plugin/library terpasang". Fase 6 tinggal menyediakan
//! implementasi nyatanya tanpa mengubah engine.

use serde_json::Value;

/// Hasil resolusi slash invocation manual (`/<nama>`), padanan return
/// `resolveManualSlashInvocation()` di chat.js.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashOutcome {
    /// Lebih dari satu kandidat — pesan ambiguitas dikembalikan ke user
    /// sebagai jawaban turn ini (JS: `return manualInvocation.message`).
    Ambiguous(String),
    /// Satu kandidat — `directive` menggantikan input efektif.
    Directive { name: String, directive: String },
}

/// Keputusan PreToolUse hook (pluginHooks.runPreToolUseHooks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolDecision {
    Allowed,
    Blocked(String),
}

/// Semua titik colok Fase 6 yang disentuh chat engine. Semua method punya
/// default fail-open/no-op persis perilaku JS saat subsistemnya absen.
pub trait EngineHooks: Send + Sync {
    /// Versi katalog skill/library; berubah saat create/toggle/install
    /// supaya SystemPromptCache menginvalidasi katalog.
    fn catalog_version(&self) -> u64 {
        0
    }

    /// Katalog skill untuk system prompt (`buildSkillCatalog`).
    fn skill_catalog(&self) -> String {
        "(Belum ada skill tersimpan.)".to_string()
    }

    /// Ringkasan knowledge library untuk system prompt
    /// (`buildLibrarySummary`); JS mengembalikan teks ini saat library
    /// gagal dimuat.
    fn library_summary(&self) -> String {
        "(Library tidak tersedia atau belum diinisialisasi.)".to_string()
    }

    /// Konteks plugin hooks per turn (`getHookContextForTurn`:
    /// SessionStart + UserPromptSubmit). `None`/kosong = tidak ditempel.
    fn hook_context_for_turn(&self, _session_id: &str, _prompt: &str) -> Option<String> {
        None
    }

    /// Resolusi `/<nama>` manual. `None` = bukan slash invocation,
    /// perlakukan sebagai chat biasa (termasuk saat registry gagal baca).
    fn resolve_slash_invocation(&self, _input: &str) -> Option<SlashOutcome> {
        None
    }

    /// PreToolUse hook — bisa memblokir tool sebelum dieksekusi.
    fn pre_tool_use(
        &self,
        _session_id: &str,
        _tool_name: &str,
        _tool_input: &Value,
    ) -> PreToolDecision {
        PreToolDecision::Allowed
    }

    /// PostToolUse hook — konteks tambahan ditempel ke hasil tool sebagai
    /// `\n\n[PostToolUse hook]\n{ctx}`.
    fn post_tool_use(
        &self,
        _session_id: &str,
        _tool_name: &str,
        _tool_input: &Value,
        _tool_response: &str,
    ) -> Option<String> {
        None
    }

    /// `recordToolSequence` (utils/patternTracker.js) — non-kritis.
    fn record_tool_sequence(&self, _session_id: &str, _tool_names: &[String]) {}

    /// `evaluateAndExtractSkill` (core/auto_skill_evaluator.js) —
    /// fire-and-forget di JS; implementasi boleh spawn task sendiri.
    fn evaluate_and_extract_skill(
        &self,
        _session_id: &str,
        _input: &str,
        _response: &str,
        _used_tools: &[String],
    ) {
    }
}

/// Implementasi default: tidak ada skill/plugin/library (Fase 6 belum colok).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopHooks;

impl EngineHooks for NoopHooks {}
