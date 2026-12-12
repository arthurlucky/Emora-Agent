//! Gateway config — port `gateway/config.js`.
//!
//! Format file persis JS: YAML `gateway/config.yml` (override
//! `EMORA_GATEWAY_CONFIG`), legacy `gateway/gateways.config.json`
//! dimigrasi sekali, fallback migrasi dari env. Field spesifik platform
//! dipertahankan apa adanya (spread), field umum dinormalisasi.
//!
//! Divergensi: path default relatif **root EMORA**, bukan cwd proses
//! (konsisten Fase 5/6); `allowedUsers` elemennya di-string-kan saat
//! dibaca lewat [`PlatformConfig::allowed_users`] (JS membandingkan
//! strict, ID numerik di YAML tidak pernah match — bug diperbaiki).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct GatewayConfig {
    pub enabled: bool,
    pub platforms: BTreeMap<String, PlatformConfig>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlatformConfig {
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub token: String,
    pub app_id: String,
    pub allowed_users_raw: Vec<Value>,
    pub max_users: i64,
    pub extra: Map<String, Value>,
    /// Field spesifik platform lain (botToken, baseUrl, accessToken, …).
    pub fields: Map<String, Value>,
}

impl PlatformConfig {
    pub fn new(name: &str) -> Self {
        PlatformConfig {
            name: name.to_string(),
            kind: name.to_string(),
            enabled: false,
            token: String::new(),
            app_id: String::new(),
            allowed_users_raw: Vec::new(),
            max_users: 0,
            extra: Map::new(),
            fields: Map::new(),
        }
    }

    /// Allowlist sebagai string (angka YAML ikut terkonversi).
    pub fn allowed_users(&self) -> Vec<String> {
        self.allowed_users_raw
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect()
    }

    pub fn is_allowed(&self, user_id: &str) -> bool {
        let list = self.allowed_users();
        list.is_empty() || list.iter().any(|u| u == user_id)
    }

    pub fn field(&self, key: &str) -> Option<&str> {
        self.fields.get(key).and_then(|v| v.as_str())
    }

    pub fn extra_str(&self, key: &str) -> Option<&str> {
        self.extra.get(key).and_then(|v| v.as_str())
    }

    fn from_value(name: &str, v: &Value) -> Self {
        let mut p = PlatformConfig::new(name);
        let Some(obj) = v.as_object() else { return p };
        for (k, val) in obj {
            match k.as_str() {
                "type" => {
                    if let Some(s) = val.as_str() {
                        if !s.is_empty() {
                            p.kind = s.to_string();
                        }
                    }
                }
                "enabled" => p.enabled = val.as_bool().unwrap_or(false),
                "token" => p.token = val.as_str().unwrap_or("").to_string(),
                "appId" => p.app_id = val.as_str().unwrap_or("").to_string(),
                "allowedUsers" => {
                    if let Some(arr) = val.as_array() {
                        p.allowed_users_raw = arr.clone();
                    }
                }
                "maxUsers" => {
                    p.max_users = val
                        .as_i64()
                        .or_else(|| val.as_str().and_then(|s| s.parse().ok()))
                        .unwrap_or(0)
                }
                "extra" => {
                    if let Some(e) = val.as_object() {
                        p.extra = e.clone();
                    }
                }
                _ => {
                    p.fields.insert(k.clone(), val.clone());
                }
            }
        }
        p
    }

    fn to_value(&self) -> Value {
        let mut obj = self.fields.clone();
        obj.insert("type".into(), json!(self.kind));
        obj.insert("enabled".into(), json!(self.enabled));
        obj.insert("token".into(), json!(self.token));
        obj.insert("appId".into(), json!(self.app_id));
        obj.insert(
            "allowedUsers".into(),
            Value::Array(self.allowed_users_raw.clone()),
        );
        obj.insert("maxUsers".into(), json!(self.max_users));
        obj.insert("extra".into(), Value::Object(self.extra.clone()));
        Value::Object(obj)
    }

    /// Merge dangkal patch JSON (setPlatformConfig JS).
    pub fn merge_patch(&mut self, patch: &Value) {
        if let Some(obj) = patch.as_object() {
            let mut merged = self.to_value();
            let m = merged.as_object_mut().unwrap();
            for (k, v) in obj {
                if k == "extra" {
                    // extra di-merge dangkal (perilaku setup wizard JS).
                    let mut extra = self.extra.clone();
                    if let Some(e) = v.as_object() {
                        for (ek, ev) in e {
                            extra.insert(ek.clone(), ev.clone());
                        }
                    }
                    m.insert("extra".into(), Value::Object(extra));
                } else {
                    m.insert(k.clone(), v.clone());
                }
            }
            *self = PlatformConfig::from_value(&self.name.clone(), &merged);
        }
    }
}

impl GatewayConfig {
    pub fn empty() -> Self {
        GatewayConfig {
            enabled: false,
            platforms: BTreeMap::new(),
        }
    }

    fn from_value(v: &Value) -> Self {
        let mut cfg = GatewayConfig::empty();
        let Some(obj) = v.as_object() else { return cfg };
        cfg.enabled = obj
            .get("enabled")
            .and_then(|e| e.as_bool())
            .unwrap_or(false);
        if let Some(platforms) = obj.get("platforms").and_then(|p| p.as_object()) {
            for (name, pv) in platforms {
                cfg.platforms
                    .insert(name.clone(), PlatformConfig::from_value(name, pv));
            }
        }
        cfg
    }

    fn to_value(&self) -> Value {
        let mut platforms = Map::new();
        for (name, p) in &self.platforms {
            platforms.insert(name.clone(), p.to_value());
        }
        json!({"enabled": self.enabled, "platforms": platforms})
    }

    pub fn get(&self, name: &str) -> Option<&PlatformConfig> {
        self.platforms.get(name)
    }
}

pub fn config_path(root: &Path) -> PathBuf {
    if let Ok(p) = std::env::var("EMORA_GATEWAY_CONFIG") {
        if !p.is_empty() {
            let pb = PathBuf::from(&p);
            return if pb.is_absolute() { pb } else { root.join(pb) };
        }
    }
    root.join("gateway/config.yml")
}

fn legacy_path(root: &Path) -> PathBuf {
    root.join("gateway/gateways.config.json")
}

fn split_list(raw: Option<&str>) -> Vec<Value> {
    raw.unwrap_or("")
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| json!(s))
        .collect()
}

/// Migrasi dari env (hanya telegram/whatsapp/discord, seperti JS).
/// `get` = pembaca env efektif (config.yml + process env).
pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> GatewayConfig {
    let mut cfg = GatewayConfig::empty();
    if let Some(token) = get("TELEGRAM_TOKEN_BOT").filter(|s| !s.is_empty()) {
        let mut p = PlatformConfig::new("telegram");
        p.enabled = get("TELEGRAM_GATEWAY").as_deref() == Some("true");
        p.token = token;
        p.allowed_users_raw = split_list(get("TELEGRAM_ALLOWED_IDS").as_deref());
        cfg.platforms.insert("telegram".into(), p);
    }
    if let Some(phone) = get("WA_PHONE_NUMBER").filter(|s| !s.is_empty()) {
        let mut p = PlatformConfig::new("whatsapp");
        p.enabled = get("WA_GATEWAY").as_deref() == Some("true");
        p.allowed_users_raw = split_list(get("WA_ALLOWED_NUMBERS").as_deref());
        p.extra.insert("phoneNumber".into(), json!(phone));
        cfg.platforms.insert("whatsapp".into(), p);
    }
    if let Some(token) = get("DISCORD_TOKEN_BOT").filter(|s| !s.is_empty()) {
        let mut p = PlatformConfig::new("discord");
        p.enabled = get("DISCORD_GATEWAY").as_deref() == Some("true");
        p.token = token;
        p.allowed_users_raw = split_list(get("DISCORD_ALLOWED_IDS").as_deref());
        p.max_users = get("DISCORD_MAX_USERS")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        p.extra.insert(
            "guildId".into(),
            json!(get("DISCORD_GUILD_ID").unwrap_or_default()),
        );
        cfg.platforms.insert("discord".into(), p);
    }
    cfg.enabled = cfg.platforms.values().any(|p| p.enabled);
    cfg
}

/// `loadGatewayConfig()`: YAML → legacy JSON (migrasi) → env.
pub fn load(root: &Path, get: &dyn Fn(&str) -> Option<String>) -> GatewayConfig {
    let path = config_path(root);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_yaml::from_str::<Value>(&raw) {
            if v.is_object() {
                return GatewayConfig::from_value(&v);
            }
        }
    }
    let legacy = legacy_path(root);
    if let Ok(raw) = std::fs::read_to_string(&legacy) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if v.is_object() {
                let cfg = GatewayConfig::from_value(&v);
                let _ = save(root, &cfg);
                eprintln!("[config] Dimigrasikan: gateways.config.json → config.yml");
                return cfg;
            }
        }
    }
    from_env(get)
}

/// `saveGatewayConfig()`: YAML lineWidth ~120, mode 0600 file baru.
pub fn save(root: &Path, cfg: &GatewayConfig) -> Result<GatewayConfig, String> {
    let path = config_path(root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let yaml = serde_yaml::to_string(&cfg.to_value()).map_err(|e| e.to_string())?;
    std::fs::write(&path, yaml).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(cfg.clone())
}

/// `setPlatformConfig(name, patch)` → merge + save.
pub fn set_platform(
    root: &Path,
    get: &dyn Fn(&str) -> Option<String>,
    name: &str,
    patch: &Value,
) -> Result<GatewayConfig, String> {
    let mut cfg = load(root, get);
    let entry = cfg
        .platforms
        .entry(name.to_string())
        .or_insert_with(|| PlatformConfig::new(name));
    entry.merge_patch(patch);
    cfg.enabled = cfg.platforms.values().any(|p| p.enabled);
    save(root, &cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "emora-gw-cfg-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn yaml_roundtrip_and_numeric_allowlist() {
        let root = tmp();
        std::fs::create_dir_all(root.join("gateway")).unwrap();
        std::fs::write(
            root.join("gateway/config.yml"),
            "enabled: true\nplatforms:\n  telegram:\n    type: telegram\n    enabled: true\n    token: tok123\n    allowedUsers: [12345, \"678\"]\n    extra: {}\n  slack:\n    enabled: false\n    botToken: xoxb-1\n    appToken: xapp-1\n",
        )
        .unwrap();
        let cfg = load(&root, &|_| None);
        let tg = cfg.get("telegram").unwrap();
        assert!(tg.enabled);
        assert_eq!(tg.token, "tok123");
        assert!(tg.is_allowed("12345")); // numerik YAML tetap match (fix JS)
        assert!(tg.is_allowed("678"));
        assert!(!tg.is_allowed("999"));
        assert_eq!(cfg.get("slack").unwrap().field("botToken"), Some("xoxb-1"));
        save(&root, &cfg).unwrap();
        let cfg2 = load(&root, &|_| None);
        assert_eq!(cfg2.get("slack").unwrap().field("appToken"), Some("xapp-1"));
    }

    #[test]
    fn env_migration_and_legacy_json() {
        let root = tmp();
        let get = |k: &str| match k {
            "TELEGRAM_TOKEN_BOT" => Some("tok".into()),
            "TELEGRAM_GATEWAY" => Some("true".into()),
            "TELEGRAM_ALLOWED_IDS" => Some("1, 2".into()),
            "WA_PHONE_NUMBER" => Some("62812".into()),
            _ => None,
        };
        let cfg = load(&root, &get);
        assert!(cfg.enabled);
        assert_eq!(cfg.get("telegram").unwrap().allowed_users(), vec!["1", "2"]);
        assert_eq!(
            cfg.get("whatsapp").unwrap().extra_str("phoneNumber"),
            Some("62812")
        );
        assert!(!cfg.get("whatsapp").unwrap().enabled);

        std::fs::create_dir_all(root.join("gateway")).unwrap();
        std::fs::write(
            root.join("gateway/gateways.config.json"),
            r#"{"enabled":true,"platforms":{"discord":{"enabled":true,"token":"d"}}}"#,
        )
        .unwrap();
        let cfg = load(&root, &|_| None);
        assert_eq!(cfg.get("discord").unwrap().token, "d");
        assert!(root.join("gateway/config.yml").exists());
    }

    #[test]
    fn set_platform_merges_extra() {
        let root = tmp();
        set_platform(
            &root,
            &|_| None,
            "discord",
            &json!({"enabled": true, "token": "t", "extra": {"guildId": "g1"}}),
        )
        .unwrap();
        let cfg = set_platform(&root, &|_| None, "discord", &json!({"enabled": false})).unwrap();
        let d = cfg.get("discord").unwrap();
        assert!(!d.enabled);
        assert_eq!(d.token, "t");
        assert_eq!(d.extra_str("guildId"), Some("g1"));
    }
}
