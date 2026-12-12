//! Port `tui/wizard.js` — logika murni setup wizard `/setup` di dalam
//! TUI (daftar provider ASLI dari emora-provider, bukan daftar sendiri).
//! Rendering/input ada di `app.rs`; di sini state + transisi langkah
//! supaya bisa di-test tanpa terminal. CLI `setup` memakai state yang
//! sama lewat prompt stdin.
//!
//! Langkah: provider → [apiKey] → [url] → model → confirm.
//! apiKey untuk semua kecuali ollama; url hanya custom/ollama.

use emora_provider::{get_default_model, get_key_url, get_provider_models, Env, PROVIDERS};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub hint: String,
}

pub fn provider_choices() -> Vec<Choice> {
    PROVIDERS
        .iter()
        .map(|m| Choice {
            value: m.key.to_string(),
            label: m.label.to_string(),
            hint: match m.tier {
                "free" => "gratis",
                "paid" => "berbayar",
                _ => "custom",
            }
            .to_string(),
        })
        .collect()
}

pub fn needs_api_key(provider_key: &str) -> bool {
    provider_key != "ollama"
}

pub fn needs_url(provider_key: &str) -> bool {
    provider_key == "custom" || provider_key == "ollama"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    Provider,
    ApiKey,
    Url,
    Model,
    Confirm,
}

impl WizardStep {
    pub fn as_str(&self) -> &'static str {
        match self {
            WizardStep::Provider => "provider",
            WizardStep::ApiKey => "apiKey",
            WizardStep::Url => "url",
            WizardStep::Model => "model",
            WizardStep::Confirm => "confirm",
        }
    }
}

pub fn build_step_sequence(provider_key: &str) -> Vec<WizardStep> {
    let mut seq = vec![WizardStep::Provider];
    if needs_api_key(provider_key) {
        seq.push(WizardStep::ApiKey);
    }
    if needs_url(provider_key) {
        seq.push(WizardStep::Url);
    }
    seq.push(WizardStep::Model);
    seq.push(WizardStep::Confirm);
    seq
}

/// `modelChoicesFor`: live scan + default; selalu ada "Ketik manual...".
/// Divergensi kecil: JS choices value-nya id string mentah dari
/// getProviderModels (yang di JS bisa objek) — di sini id ProviderModel.
pub async fn model_choices_for(
    env: &Env,
    provider_key: &str,
    cache_dir: &std::path::Path,
) -> (Vec<Choice>, String) {
    let models = get_provider_models(env, provider_key, None, cache_dir).await;
    let def = get_default_model(env, provider_key);
    let mut choices: Vec<Choice> = models
        .into_iter()
        .map(|m| Choice {
            value: m.id.clone(),
            label: m.id,
            hint: String::new(),
        })
        .collect();
    if choices.is_empty() && !def.is_empty() {
        choices.push(Choice {
            value: def.clone(),
            label: format!("{def} (default)"),
            hint: String::new(),
        });
    }
    choices.push(Choice {
        value: "__custom__".to_string(),
        label: "Ketik manual...".to_string(),
        hint: String::new(),
    });
    (choices, def)
}

pub fn key_url_for(provider_key: &str) -> Option<&'static str> {
    get_key_url(provider_key)
}

/// Duplikat ringan agentMode.isSmallModel (hindari import cycle di JS;
/// di sini emora-engine::is_small_model ada, tapi wizard.js punya versi
/// sendiri yang sedikit beda — dipertahankan apa adanya).
pub fn is_small_model_name(model_id: &str) -> bool {
    if model_id.is_empty() {
        return false;
    }
    let s = model_id.to_lowercase();
    let bytes: Vec<char> = s.chars().collect();
    // [-_:.](\d+)m\b
    for i in 0..bytes.len() {
        if matches!(bytes[i], '-' | '_' | ':' | '.') {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == 'm' {
                let after_ok = bytes
                    .get(j + 1)
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && *c != '_');
                if after_ok {
                    return true;
                }
            }
            // [-_:.](\d+(\.\d+)?)b\b → <= 1.5
            let mut k = i + 1;
            let mut num = String::new();
            while k < bytes.len() && (bytes[k].is_ascii_digit() || bytes[k] == '.') {
                num.push(bytes[k]);
                k += 1;
            }
            if k < bytes.len() && bytes[k] == 'b' {
                if let Ok(v) = num.parse::<f64>() {
                    if v <= 1.5 {
                        return true;
                    }
                }
            }
        }
    }
    s.contains("mini") || s.contains("tiny") || s.contains("nano") || s.contains("small")
}

#[derive(Debug, Clone, Default)]
pub struct WizardState {
    pub sequence: Vec<WizardStep>,
    pub step_index: usize,
    pub provider: Option<String>,
    pub api_key: String,
    pub url: String,
    pub model: String,
    pub model_choices: Vec<Choice>,
    pub option_index: usize,
    pub text_buffer: String,
    pub key_url: Option<String>,
}

impl WizardState {
    pub fn new() -> Self {
        WizardState {
            sequence: vec![WizardStep::Provider],
            ..Default::default()
        }
    }

    pub fn current_step(&self) -> WizardStep {
        self.sequence[self.step_index.min(self.sequence.len() - 1)]
    }

    /// Pilih provider → sequence diperluas sesuai kebutuhan provider.
    pub fn choose_provider(&mut self, key: &str) {
        self.provider = Some(key.to_string());
        self.sequence = build_step_sequence(key);
        self.key_url = key_url_for(key).map(str::to_string);
        self.option_index = 0;
        self.text_buffer.clear();
    }

    /// Maju satu langkah; `false` bila sudah di langkah terakhir.
    pub fn advance(&mut self) -> bool {
        if self.step_index + 1 >= self.sequence.len() {
            return false;
        }
        self.step_index += 1;
        self.option_index = 0;
        self.text_buffer.clear();
        true
    }

    /// Mundur satu langkah; `false` bila di langkah pertama.
    pub fn back(&mut self) -> bool {
        if self.step_index == 0 {
            return false;
        }
        self.step_index -= 1;
        self.option_index = 0;
        self.text_buffer.clear();
        true
    }

    pub fn is_confirm(&self) -> bool {
        self.current_step() == WizardStep::Confirm
    }

    /// Pasangan config yang ditulis `applyWizardResult` (JS menulis ke
    /// .env via envHelpers; Rust menulis config.yml via emora-core —
    /// divergensi disengaja, satu sumber config). Nilai kosong tidak
    /// ditulis (stale tidak dibersihkan, sama seperti JS). AGENT_MODE=lite
    /// otomatis bila belum diset dan model kecil.
    pub fn config_pairs(&self, agent_mode_already_set: bool) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if let Some(p) = &self.provider {
            pairs.push(("MODEL_PROVIDER".to_string(), p.clone()));
        }
        if !self.api_key.is_empty() {
            pairs.push(("MODEL_API".to_string(), self.api_key.clone()));
        }
        if !self.url.is_empty() {
            pairs.push(("MODEL_URL".to_string(), self.url.clone()));
        }
        if !self.model.is_empty() && self.model != "__custom__" {
            pairs.push(("MODEL_NAME".to_string(), self.model.clone()));
        }
        if !agent_mode_already_set && is_small_model_name(&self.model) {
            pairs.push(("AGENT_MODE".to_string(), "lite".to_string()));
        }
        pairs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_sequences_per_provider() {
        let names = |k: &str| {
            build_step_sequence(k)
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names("groq"),
            vec!["provider", "apiKey", "model", "confirm"]
        );
        assert_eq!(names("ollama"), vec!["provider", "url", "model", "confirm"]);
        assert_eq!(
            names("custom"),
            vec!["provider", "apiKey", "url", "model", "confirm"]
        );
        assert_eq!(provider_choices().len(), 10);
        assert!(provider_choices()
            .iter()
            .any(|c| c.value == "groq" && c.hint == "gratis"));
    }

    #[test]
    fn wizard_flow_and_config_pairs() {
        let mut w = WizardState::new();
        assert_eq!(w.current_step(), WizardStep::Provider);
        w.choose_provider("groq");
        assert!(w.advance());
        assert_eq!(w.current_step(), WizardStep::ApiKey);
        w.api_key = "k".into();
        assert!(w.advance());
        w.model = "llama-3.1-8b-instant".into();
        assert!(w.advance());
        assert!(w.is_confirm());
        assert!(!w.advance());
        let pairs = w.config_pairs(false);
        assert!(pairs.contains(&("MODEL_PROVIDER".into(), "groq".into())));
        assert!(pairs.contains(&("MODEL_API".into(), "k".into())));
        assert!(!pairs.iter().any(|(k, _)| k == "MODEL_URL"));
        assert!(w.back());
        assert_eq!(w.current_step(), WizardStep::Model);
    }

    #[test]
    fn small_model_detection() {
        assert!(is_small_model_name("qwen2.5:0.5b"));
        assert!(is_small_model_name("llama3.2:1b"));
        assert!(is_small_model_name("model-350m"));
        assert!(is_small_model_name("gpt-4o-mini"));
        assert!(!is_small_model_name("llama-3.3-70b-versatile"));
        assert!(!is_small_model_name(""));
        // AGENT_MODE lite hanya bila belum diset
        let mut w = WizardState::new();
        w.choose_provider("ollama");
        w.model = "qwen2.5:0.5b".into();
        assert!(w
            .config_pairs(false)
            .contains(&("AGENT_MODE".into(), "lite".into())));
        assert!(!w.config_pairs(true).iter().any(|(k, _)| k == "AGENT_MODE"));
    }
}
