//! Port `core/modelProfiles.js` — registry provider + model yang pernah
//! di-setup, disimpan di `<root>/.emora/models.json` (mode 0600):
//!
//! ```json
//! { "profiles": { "<nama>": {provider, apiKey, url, model, compat, savedAt} },
//!   "customEndpoints": { "<nama>": {url, apiKey, compat, models:[], savedAt} } }
//! ```
//!
//! `compat` = jenis API compatibility custom endpoint:
//! `"openai"` (default) | `"anthropic"` | `"gemini"` | `"ollama"`.
//!
//! Divergensi: JS membaca `process.env` langsung dan path relatif cwd;
//! di sini root + snapshot env dioper eksplisit (pola crate lain).
//! `fetchCustomModels` (HTTP) ada di `emora-provider` karena butuh
//! reqwest; logika murni + penyimpanannya di sini.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelProfile {
    #[serde(default)]
    pub provider: String,
    #[serde(default, rename = "apiKey")]
    pub api_key: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub compat: String,
    #[serde(default, rename = "savedAt")]
    pub saved_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEndpoint {
    #[serde(default)]
    pub url: String,
    #[serde(default, rename = "apiKey")]
    pub api_key: String,
    #[serde(default = "default_compat")]
    pub compat: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default, rename = "savedAt")]
    pub saved_at: String,
}

fn default_compat() -> String {
    "openai".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfilesData {
    #[serde(default)]
    pub profiles: BTreeMap<String, ModelProfile>,
    #[serde(default, rename = "customEndpoints")]
    pub custom_endpoints: BTreeMap<String, CustomEndpoint>,
}

/// Snapshot env aktif untuk `saveProfile` (JS: `process.env.MODEL_*`).
#[derive(Debug, Clone, Default)]
pub struct ProfileEnv {
    pub provider: String,
    pub api_key: String,
    pub url: String,
    pub model: String,
    pub compat: String,
}

pub struct CompatType {
    pub id: &'static str,
    pub label: &'static str,
}

pub const COMPAT_TYPES: &[CompatType] = &[
    CompatType {
        id: "openai",
        label: "OpenAI-compatible   (LM Studio, vLLM, LocalAI, Together, Fireworks, dll)",
    },
    CompatType {
        id: "anthropic",
        label: "Anthropic-compatible (/v1/messages format)",
    },
    CompatType {
        id: "gemini",
        label: "Google Gemini-compatible (generateContent)",
    },
    CompatType {
        id: "ollama",
        label: "Ollama-native (/api/chat)",
    },
];

fn now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// `assertSafeName`: `/^[A-Za-z0-9 _()./-]{1,80}$/` pada nama ter-trim,
/// plus tolak `..`.
pub fn assert_safe_name(name: &str, label: &str) -> Result<(), String> {
    let t = name.trim();
    let ok = !t.is_empty()
        && t.chars().count() <= 80
        && t.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '(' | ')' | '.' | '/' | '-')
        });
    if !ok {
        return Err(format!(
            "{label} tidak valid. Gunakan huruf/angka/spasi/_()./- saja (1-80 chars)."
        ));
    }
    if name.contains("..") {
        return Err(format!("{label} tidak boleh mengandung '..'."));
    }
    Ok(())
}

pub fn is_blocked_host(hostname: &str) -> bool {
    let h = hostname.to_lowercase();
    if h.is_empty() {
        return true;
    }
    if matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    if h.starts_with("10.") || h.starts_with("192.168.") {
        return true;
    }
    if let Some(rest) = h.strip_prefix("172.") {
        if let Some(octet) = rest.split('.').next().and_then(|s| s.parse::<u32>().ok()) {
            if (16..=31).contains(&octet) {
                return true;
            }
        }
    }
    h.ends_with(".local") || h.ends_with(".internal")
}

/// Hostname dari URL tanpa crate url: `scheme://[user@]host[:port]/...`.
pub fn url_hostname(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next().map(str::to_string);
    }
    let host = authority.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Tolak URL probe ke LAN kecuali eksplisit `ALLOW_LAN_PROBE=true`
/// (dioper sebagai `allow_lan`).
pub fn assert_probe_allowed(url: &str, allow_lan: bool) -> Result<(), String> {
    let host = url_hostname(url).ok_or_else(|| format!("URL tidak valid: '{url}'."))?;
    if is_blocked_host(&host) && !allow_lan {
        return Err(format!(
            "Probe ke '{host}' diblokir (anti-SSRF). Set ALLOW_LAN_PROBE=true untuk endpoint LAN."
        ));
    }
    Ok(())
}

/// Deteksi jenis compat dari URL — dipakai saat user tidak menyebut manual.
pub fn detect_compat(url: &str) -> &'static str {
    let u = url.to_lowercase();
    if u.contains("anthropic.com") {
        return "anthropic";
    }
    if u.contains("generativelanguage.googleapis.com") {
        return "gemini";
    }
    if u.contains(":11434") || u.contains("ollama") {
        return "ollama";
    }
    "openai"
}

/// `formatList(profiles)` — `●` untuk profile yang cocok provider+model aktif.
pub fn format_list(
    profiles: &BTreeMap<String, ModelProfile>,
    active_provider: &str,
    active_model: &str,
) -> String {
    if profiles.is_empty() {
        return "(belum ada profile tersimpan)".to_string();
    }
    profiles
        .iter()
        .map(|(n, p)| {
            let active = p.provider == active_provider && p.model == active_model;
            format!(
                "{} {:<16} {}/{}",
                if active { "●" } else { " " },
                n,
                p.provider,
                p.model
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Penyimpanan `.emora/models.json` di bawah root EMORA.
#[derive(Debug, Clone)]
pub struct ModelProfiles {
    root: PathBuf,
}

impl ModelProfiles {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        ModelProfiles { root: root.into() }
    }

    pub fn file_path(&self) -> PathBuf {
        self.root.join(".emora/models.json")
    }

    /// Format lama (array) dan file rusak → kosong, seperti JS.
    pub fn load(&self) -> ProfilesData {
        let Ok(raw) = fs::read_to_string(self.file_path()) else {
            return ProfilesData::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn save(&self, data: &ProfilesData) -> Result<(), String> {
        let dir = self.root.join(".emora");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let raw = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        let path = self.file_path();
        fs::write(&path, raw).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn list_profiles(&self) -> BTreeMap<String, ModelProfile> {
        self.load().profiles
    }

    /// Simpan config aktif sebagai profile. Juga daftarkan sebagai custom
    /// endpoint bila provider=custom dan ada URL.
    pub fn save_profile(&self, name: &str, env: &ProfileEnv) -> Result<ModelProfile, String> {
        assert_safe_name(name, "Nama profile")?;
        let key = name.trim().to_string();
        let profile = ModelProfile {
            provider: env.provider.clone(),
            api_key: env.api_key.clone(),
            url: env.url.clone(),
            model: env.model.clone(),
            compat: if env.compat.is_empty() {
                detect_compat(&env.url).to_string()
            } else {
                env.compat.clone()
            },
            saved_at: now_iso(),
        };
        let mut data = self.load();
        data.profiles.insert(key.clone(), profile.clone());
        self.save(&data)?;
        if env.provider == "custom" && !env.url.is_empty() {
            let models = if env.model.is_empty() {
                Vec::new()
            } else {
                vec![env.model.clone()]
            };
            self.add_custom_endpoint(&key, &env.url, &env.api_key, "openai", &models)?;
        }
        Ok(profile)
    }

    /// Kembalikan profile + pasangan env yang harus diterapkan pemanggil
    /// (JS `useProfile(name, setEnvFn)`).
    pub fn use_profile(&self, name: &str) -> Result<(ModelProfile, Vec<(String, String)>), String> {
        let data = self.load();
        let p = data.profiles.get(name).ok_or_else(|| {
            let names: Vec<&String> = data.profiles.keys().collect();
            let list = if names.is_empty() {
                "(kosong)".to_string()
            } else {
                names
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            format!("Profile \"{name}\" tidak ada. Tersimpan: {list}")
        })?;
        let pairs = vec![
            ("MODEL_PROVIDER".to_string(), p.provider.clone()),
            ("MODEL_API".to_string(), p.api_key.clone()),
            ("MODEL_URL".to_string(), p.url.clone()),
            ("MODEL_NAME".to_string(), p.model.clone()),
            ("MODEL_COMPAT".to_string(), p.compat.clone()),
        ];
        Ok((p.clone(), pairs))
    }

    pub fn remove_profile(&self, name: &str) -> Result<(), String> {
        let mut data = self.load();
        if data.profiles.remove(name).is_none() {
            return Err(format!("Profile \"{name}\" tidak ada."));
        }
        self.save(&data)
    }

    pub fn list_custom_endpoints(&self) -> BTreeMap<String, CustomEndpoint> {
        self.load().custom_endpoints
    }

    pub fn add_custom_endpoint(
        &self,
        name: &str,
        url: &str,
        api_key: &str,
        compat: &str,
        models: &[String],
    ) -> Result<CustomEndpoint, String> {
        assert_safe_name(name, "Nama endpoint")?;
        if url.is_empty() || url.chars().count() > 500 {
            return Err("URL endpoint tidak valid (1-500 chars).".to_string());
        }
        if url_hostname(url).is_none() {
            return Err(format!(
                "URL tidak valid: '{url}'. Contoh: http://localhost:11434/v1"
            ));
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("URL harus http(s).".to_string());
        }
        if !COMPAT_TYPES.iter().any(|c| c.id == compat) {
            return Err(format!("compat '{compat}' tak dikenal."));
        }
        let mut data = self.load();
        let mut merged: Vec<String> = data
            .custom_endpoints
            .get(name)
            .map(|e| e.models.clone())
            .unwrap_or_default();
        for m in models {
            if !merged.contains(m) {
                merged.push(m.clone());
            }
        }
        let ep = CustomEndpoint {
            url: url.to_string(),
            api_key: api_key.to_string(),
            compat: compat.to_string(),
            models: merged,
            saved_at: now_iso(),
        };
        data.custom_endpoints.insert(name.to_string(), ep.clone());
        self.save(&data)?;
        Ok(ep)
    }

    pub fn remove_custom_endpoint(&self, name: &str) -> Result<(), String> {
        let mut data = self.load();
        if data.custom_endpoints.remove(name).is_none() {
            return Err(format!("Custom endpoint \"{name}\" tidak ada."));
        }
        self.save(&data)
    }

    pub fn get_custom_endpoint(&self, name: &str) -> Option<CustomEndpoint> {
        self.load().custom_endpoints.get(name).cloned()
    }
}

pub fn profiles_file(root: &Path) -> PathBuf {
    root.join(".emora/models.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emora-profiles-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn safe_name_and_compat_and_probe() {
        assert!(assert_safe_name("duzzu(gemini 3.6 flash)", "Nama profile").is_ok());
        assert!(assert_safe_name("a/b-c_d.e", "Nama").is_ok());
        assert!(assert_safe_name("", "Nama").is_err());
        assert!(assert_safe_name("a..b", "Nama").is_err());
        assert!(assert_safe_name("halo; rm -rf", "Nama").is_err());
        assert_eq!(detect_compat("https://api.anthropic.com"), "anthropic");
        assert_eq!(
            detect_compat("https://generativelanguage.googleapis.com/v1"),
            "gemini"
        );
        assert_eq!(detect_compat("http://localhost:11434/v1"), "ollama");
        assert_eq!(detect_compat("https://api.groq.com/openai/v1"), "openai");
        assert!(assert_probe_allowed("http://192.168.1.5:1234/v1", false).is_err());
        assert!(assert_probe_allowed("http://192.168.1.5:1234/v1", true).is_ok());
        assert!(assert_probe_allowed("https://api.groq.com/v1", false).is_ok());
        assert!(assert_probe_allowed("bukan-url", false).is_err());
        assert_eq!(
            url_hostname("http://user:pass@host.example:8080/v1").as_deref(),
            Some("host.example")
        );
    }

    #[test]
    fn profile_round_trip_and_custom_endpoint_merge() {
        let root = temp_root("roundtrip");
        let store = ModelProfiles::new(&root);
        let env = ProfileEnv {
            provider: "custom".into(),
            api_key: "k".into(),
            url: "http://localhost:1234/v1".into(),
            model: "m1".into(),
            compat: String::new(),
        };
        let p = store.save_profile("lokal(m1)", &env).unwrap();
        assert_eq!(p.compat, "openai");
        // custom endpoint ikut terdaftar
        let ep = store.get_custom_endpoint("lokal(m1)").unwrap();
        assert_eq!(ep.models, vec!["m1".to_string()]);
        // merge model
        store
            .add_custom_endpoint(
                "lokal(m1)",
                "http://localhost:1234/v1",
                "k",
                "openai",
                &["m2".into(), "m1".into()],
            )
            .unwrap();
        assert_eq!(
            store.get_custom_endpoint("lokal(m1)").unwrap().models,
            vec!["m1".to_string(), "m2".to_string()]
        );
        // use_profile pairs
        let (p2, pairs) = store.use_profile("lokal(m1)").unwrap();
        assert_eq!(p2.model, "m1");
        assert!(pairs.contains(&("MODEL_PROVIDER".into(), "custom".into())));
        assert!(store.use_profile("tidak-ada").is_err());
        // format_list active marker
        let list = format_list(&store.list_profiles(), "custom", "m1");
        assert!(list.starts_with("● lokal(m1)"));
        assert_eq!(
            format_list(&BTreeMap::new(), "", ""),
            "(belum ada profile tersimpan)"
        );
        // remove
        store.remove_profile("lokal(m1)").unwrap();
        assert!(store.remove_profile("lokal(m1)").is_err());
        store.remove_custom_endpoint("lokal(m1)").unwrap();
        // file JSON shape kompatibel JS
        let raw = fs::read_to_string(store.file_path()).unwrap();
        assert!(raw.contains("\"customEndpoints\""));
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn legacy_array_format_loads_empty() {
        let root = temp_root("legacy");
        fs::create_dir_all(root.join(".emora")).unwrap();
        fs::write(root.join(".emora/models.json"), "[1,2,3]").unwrap();
        let store = ModelProfiles::new(&root);
        assert!(store.list_profiles().is_empty());
        fs::remove_dir_all(root).ok();
    }
}
