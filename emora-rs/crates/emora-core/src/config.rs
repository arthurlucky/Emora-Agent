//! Port of `core/config.js`.
//!
//! Behaviour kept compatible with the JS version:
//! - `config.yml` in the EMORA root is the source of truth.
//! - If it is missing/unparseable, values fall back to a legacy `.env`
//!   (plus `gateway/config.yml` nested under `GATEWAY_CONFIG`) and the same
//!   defaults the JS auto-migration used.
//! - `get` prefers the process environment over the file, like JS
//!   `getConfig`.
//! - Same validation ranges and the same API-key redaction format.
//! - Saved files get the same warning header and `0600` permissions (Unix).
//!
//! Intentional divergence: loading is read-only. The JS module writes
//! `config.yml` and renames `.env` to `.env.bak` as an import side effect;
//! the Rust port only writes when `save`/`set`/`delete` is called
//! explicitly, so merely starting the binary never mutates user files.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde_yaml::{Mapping, Value};

pub const CONFIG_FILE: &str = "config.yml";
pub const ENV_FILE: &str = ".env";
const GATEWAY_CONFIG_FILE: &str = "gateway/config.yml";
const HEADER: &str = "# 🌟 EMORA Configuration File (config.yml)\n\
# Dikelola otomatis oleh EMORA CLI & Setup Wizard\n\
# PERHATIAN: JANGAN UPLOAD FILE INI KE GITHUB KARENA BERISI API KEYS!\n\n";

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Yaml(serde_yaml::Error),
    InvalidKey(String),
    ValueTooLong(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "config I/O error: {e}"),
            ConfigError::Yaml(e) => write!(f, "config YAML error: {e}"),
            ConfigError::InvalidKey(k) => write!(f, "Config key tidak valid: '{k}'."),
            ConfigError::ValueTooLong(k) => {
                write!(f, "Nilai config '{k}' >5000 chars, ditolak.")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<std::io::Error> for ConfigError {
    fn from(e: std::io::Error) -> Self {
        ConfigError::Io(e)
    }
}

impl From<serde_yaml::Error> for ConfigError {
    fn from(e: serde_yaml::Error) -> Self {
        ConfigError::Yaml(e)
    }
}

/// Defaults applied by the JS auto-migration when keys are absent.
fn defaults() -> Vec<(&'static str, Value)> {
    vec![
        ("MODEL_PROVIDER", Value::from("groq")),
        ("MODEL_NAME", Value::from("llama-3.3-70b-versatile")),
        ("NAME", Value::from("Emora")),
        ("DEFAULT_MODE", Value::from("autonomous")),
        ("AGENT_MODE", Value::from("full")),
        ("MAX_CONTEXT_MESSAGES", Value::from(20)),
        ("LINK_BUDGET", Value::from(200_000)),
    ]
}

/// Parse a dotenv file the way `core/config.js` does: supports
/// `export KEY=`, single/double/backtick quotes, full-line and trailing
/// comments (a `#` inside quotes is part of the value).
pub fn parse_dotenv(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let mut t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some(rest) = t.strip_prefix("export ") {
            t = rest.trim();
        }
        let Some(eq) = t.find('=') else { continue };
        let key = t[..eq].trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            continue;
        }
        let mut value = t[eq + 1..].trim().to_string();
        let quoted = value.starts_with('"') || value.starts_with('\'') || value.starts_with('`');
        if !quoted {
            if let Some(hash) = value.find('#') {
                value.truncate(hash);
                value = value.trim().to_string();
            }
        }
        // Strip one matching pair of surrounding quotes.
        let bytes = value.as_bytes();
        if bytes.len() >= 2
            && matches!(bytes[0], b'"' | b'\'' | b'`')
            && bytes[bytes.len() - 1] == bytes[0]
        {
            value = value[1..value.len() - 1].trim().to_string();
        }
        out.insert(key.to_string(), value);
    }
    out
}

/// Redact an API key for logs: `sk-or-v1-ab...53b8` → `sk-...53b8`.
/// Same format as JS `redactKey`.
pub fn redact_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        return if key.is_empty() {
            String::new()
        } else {
            "***".to_string()
        };
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}-...{tail}")
}

fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        // Sequences/mappings have no scalar form; JS returned
        // "[object Object]" here, which no caller can usefully consume.
        Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    map: Mapping,
    /// Where the values came from: "config.yml", ".env", or "defaults".
    pub source: &'static str,
}

impl Config {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load from an EMORA root directory (the folder holding `config.yml`).
    pub fn load(root: &Path) -> Config {
        let yml_path = root.join(CONFIG_FILE);
        if let Ok(raw) = fs::read_to_string(&yml_path) {
            if let Ok(Value::Mapping(map)) = serde_yaml::from_str::<Value>(&raw) {
                return Config {
                    map,
                    source: "config.yml",
                };
            }
            if raw.trim().is_empty() {
                return Config {
                    map: Mapping::new(),
                    source: "config.yml",
                };
            }
            // Unparseable config.yml: fall through to the .env fallback,
            // mirroring the JS catch branch.
        }
        Self::from_env_fallback(root)
    }

    fn from_env_fallback(root: &Path) -> Config {
        let mut map = Mapping::new();
        let mut source = "defaults";
        if let Ok(raw) = fs::read_to_string(root.join(ENV_FILE)) {
            source = ".env";
            for (k, v) in parse_dotenv(&raw) {
                map.insert(Value::from(k), Value::from(v));
            }
            if let Ok(gw_raw) = fs::read_to_string(root.join(GATEWAY_CONFIG_FILE)) {
                if let Ok(gw) = serde_yaml::from_str::<Value>(&gw_raw) {
                    if !gw.is_null() {
                        map.insert(Value::from("GATEWAY_CONFIG"), gw);
                    }
                }
            }
        }
        for (k, v) in defaults() {
            let key = Value::from(k);
            let missing = match map.get(&key) {
                None => true,
                Some(existing) => value_to_string(existing)
                    .map(|s| s.is_empty())
                    .unwrap_or(false),
            };
            if missing {
                map.insert(key, v);
            }
        }
        Config { map, source }
    }

    /// Raw scalar value from the file only (no environment override).
    pub fn get_raw(&self, key: &str) -> Option<String> {
        self.map
            .get(Value::from(key))
            .and_then(value_to_string)
            .filter(|s| !s.is_empty())
    }

    /// Like JS `getConfig`: process environment wins, then the file,
    /// then `default`.
    pub fn get(&self, key: &str, default: &str) -> String {
        if let Ok(v) = std::env::var(key) {
            if !v.is_empty() {
                return v;
            }
        }
        self.get_raw(key).unwrap_or_else(|| default.to_string())
    }

    pub fn keys(&self) -> Vec<String> {
        self.map
            .keys()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect()
    }

    pub fn set(&mut self, root: &Path, key: &str, value: &str) -> Result<(), ConfigError> {
        if key.is_empty()
            || key.len() > 64
            || !key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
        {
            return Err(ConfigError::InvalidKey(key.to_string()));
        }
        if value.chars().count() > 5000 {
            return Err(ConfigError::ValueTooLong(key.to_string()));
        }
        self.map
            .insert(Value::from(key), Value::from(value.to_string()));
        self.save(root)
    }

    pub fn delete(&mut self, root: &Path, key: &str) -> Result<(), ConfigError> {
        self.map.remove(Value::from(key));
        self.save(root)
    }

    pub fn save(&self, root: &Path) -> Result<(), ConfigError> {
        let yaml = serde_yaml::to_string(&Value::Mapping(self.map.clone()))?;
        let path: PathBuf = root.join(CONFIG_FILE);
        fs::write(&path, format!("{HEADER}{yaml}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Same checks/ranges as JS `validateConfig`. Returns error messages;
    /// empty means valid.
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(url) = self.get_raw("MODEL_URL") {
            let ok = (url.starts_with("http://") || url.starts_with("https://"))
                && url.len() > "https://".len() + 2
                && url.len() <= 500 + "https://".len();
            if !ok {
                errors.push("MODEL_URL harus http(s)://... (3-500 chars).".to_string());
            }
        }
        if let Some(name) = self.get_raw("MODEL_NAME") {
            if name.chars().count() > 200 {
                errors.push("MODEL_NAME >200 chars.".to_string());
            }
        }
        if let Some(lb) = self.get_raw("LINK_BUDGET") {
            match lb.parse::<f64>() {
                Ok(n) if (1000.0..=2_000_000.0).contains(&n) => {}
                _ => errors.push("LINK_BUDGET harus 1000-2000000.".to_string()),
            }
        }
        if let Some(mc) = self.get_raw("MAX_CONTEXT_MESSAGES") {
            match mc.parse::<f64>() {
                Ok(n) if (1.0..=200.0).contains(&n) => {}
                _ => errors.push("MAX_CONTEXT_MESSAGES harus 1-200.".to_string()),
            }
        }
        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_root(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-rs-test-{}-{}-{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dotenv_parsing_matches_js() {
        let parsed = parse_dotenv(
            "# komentar\nexport GROQ_API_KEY=\"sk-abc # bukan komentar\"\n\
             NAME=Emora # trailing\nMODEL_NAME='llama-3.3'\nEMPTY=\nBAD LINE\n",
        );
        assert_eq!(parsed["GROQ_API_KEY"], "sk-abc # bukan komentar");
        assert_eq!(parsed["NAME"], "Emora");
        assert_eq!(parsed["MODEL_NAME"], "llama-3.3");
        assert_eq!(parsed["EMPTY"], "");
        assert!(!parsed.contains_key("BAD"));
    }

    #[test]
    fn redact_matches_js() {
        assert_eq!(redact_key(""), "");
        assert_eq!(redact_key("short"), "***");
        // JS: `${s.slice(0, 3)}-...${s.slice(-4)}` → "sk-" + "-..." (double dash).
        assert_eq!(redact_key("sk-or-v1-abcdef53b8"), "sk--...53b8");
    }

    #[test]
    fn defaults_applied_without_files() {
        let root = temp_root("defaults");
        let cfg = Config::load(&root);
        assert_eq!(cfg.source, "defaults");
        assert_eq!(cfg.get_raw("MODEL_PROVIDER").unwrap(), "groq");
        assert_eq!(cfg.get_raw("LINK_BUDGET").unwrap(), "200000");
        assert!(cfg.validate().is_empty());
        // Loading must not write anything.
        assert!(!root.join(CONFIG_FILE).exists());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn yaml_config_round_trip_and_validation() {
        let root = temp_root("yaml");
        fs::write(
            root.join(CONFIG_FILE),
            "MODEL_PROVIDER: openrouter\nMODEL_NAME: test-model\nLINK_BUDGET: 50\n",
        )
        .unwrap();
        let mut cfg = Config::load(&root);
        assert_eq!(cfg.source, "config.yml");
        assert_eq!(cfg.get_raw("MODEL_PROVIDER").unwrap(), "openrouter");
        assert_eq!(cfg.validate(), vec!["LINK_BUDGET harus 1000-2000000."]);

        cfg.set(&root, "LINK_BUDGET", "200000").unwrap();
        let reloaded = Config::load(&root);
        assert_eq!(reloaded.get_raw("LINK_BUDGET").unwrap(), "200000");
        assert!(reloaded.validate().is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(root.join(CONFIG_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn env_file_fallback_with_defaults() {
        let root = temp_root("env");
        fs::write(root.join(ENV_FILE), "MODEL_PROVIDER=gemini\nNAME=Kira\n").unwrap();
        let cfg = Config::load(&root);
        assert_eq!(cfg.source, ".env");
        assert_eq!(cfg.get_raw("MODEL_PROVIDER").unwrap(), "gemini");
        assert_eq!(cfg.get_raw("NAME").unwrap(), "Kira");
        assert_eq!(cfg.get_raw("AGENT_MODE").unwrap(), "full");
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn set_rejects_invalid_key_and_long_value() {
        let root = temp_root("reject");
        let mut cfg = Config::load(&root);
        assert!(cfg.set(&root, "lowercase", "x").is_err());
        assert!(cfg.set(&root, "OK_KEY", &"x".repeat(5001)).is_err());
        fs::remove_dir_all(root).ok();
    }
}
