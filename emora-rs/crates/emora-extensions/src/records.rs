//! Records vault — port `core/recordsManager.js`, format PERSIS JS
//! (kompatibel dua arah): `.emora/records.vault` +
//! `.emora/records_key.hash` di root, PBKDF2-HMAC-SHA256 100k,
//! AES-256-GCM salt/iv acak tiap save, store 7 kategori.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::util;

pub const CATEGORIES: &[(&str, &str)] = &[
    ("hobby", "Hobby & Minat"),
    ("writingStyle", "Gaya Menulis & Tone"),
    ("dreams", "Impian & Cita-Cita"),
    ("emotion", "Karakter Emosi & Mood"),
    ("lovedOnes", "Orang yang Dicintai"),
    ("trustedPeople", "Orang Terpercaya"),
    ("friends", "Teman & Sahabat"),
];

fn vault_file(root: &Path) -> PathBuf {
    root.join(".emora/records.vault")
}
fn hash_file(root: &Path) -> PathBuf {
    root.join(".emora/records_key.hash")
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = Sha256::digest(key);
        k[..32].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<_>>());
    inner.update(msg);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<_>>());
    outer.update(inner_hash);
    outer.finalize().into()
}

pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32, dklen: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut block = 1u32;
    while out.len() < dklen {
        let mut msg = salt.to_vec();
        msg.extend_from_slice(&block.to_be_bytes());
        let mut u = hmac_sha256(password, &msg);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha256(password, &u);
            for i in 0..32 {
                t[i] ^= u[i];
            }
        }
        out.extend_from_slice(&t);
        block += 1;
    }
    out.truncate(dklen);
    out
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("hex ganjil".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}

pub fn empty_store() -> Value {
    let mut obj = serde_json::Map::new();
    for (key, _) in CATEGORIES {
        obj.insert(key.to_string(), json!([]));
    }
    obj.insert(
        "lastUpdated".into(),
        json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    );
    Value::Object(obj)
}

pub fn is_initialized(root: &Path) -> bool {
    vault_file(root).exists() && hash_file(root).exists()
}

pub fn set_master_password(root: &Path, password: &str) -> Result<(), String> {
    if password.chars().count() < 4 {
        return Err("Password vault minimal 4 karakter.".into());
    }
    let salt = util::random_bytes(16);
    let hash = pbkdf2_sha256(password.as_bytes(), &salt, 100_000, 32);
    fs::create_dir_all(root.join(".emora")).map_err(|e| e.to_string())?;
    fs::write(
        hash_file(root),
        json!({"salt": util::hex_encode(&salt), "hash": util::hex_encode(&hash)}).to_string(),
    )
    .map_err(|e| e.to_string())?;
    if !vault_file(root).exists() {
        save_vault(root, password, &empty_store())?;
    }
    Ok(())
}

pub fn verify_master_password(root: &Path, password: &str) -> bool {
    let Some(v) = util::read_json(&hash_file(root)) else {
        return false;
    };
    let (Some(salt_hex), Some(hash)) = (
        v.get("salt").and_then(|s| s.as_str()),
        v.get("hash").and_then(|s| s.as_str()),
    ) else {
        return false;
    };
    let Ok(salt) = hex_decode(salt_hex) else {
        return false;
    };
    let test = pbkdf2_sha256(password.as_bytes(), &salt, 100_000, 32);
    util::hex_encode(&test) == hash
}

pub fn save_vault(root: &Path, password: &str, store: &Value) -> Result<(), String> {
    if !verify_master_password(root, password) {
        return Err("Password vault tidak valid.".into());
    }
    let salt = util::random_bytes(16);
    let key_bytes = pbkdf2_sha256(password.as_bytes(), &salt, 100_000, 32);
    let iv = util::random_bytes(12);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    let encrypted = cipher
        .encrypt(Nonce::from_slice(&iv), store.to_string().as_bytes())
        .map_err(|e| e.to_string())?;
    // aes-gcm crate menempelkan auth tag 16 byte di akhir ciphertext;
    // format JS memisahkannya.
    let (data, tag) = encrypted.split_at(encrypted.len() - 16);
    let content = json!({
        "salt": util::hex_encode(&salt),
        "iv": util::hex_encode(&iv),
        "authTag": util::hex_encode(tag),
        "data": util::hex_encode(data),
        "updatedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    });
    fs::create_dir_all(root.join(".emora")).map_err(|e| e.to_string())?;
    fs::write(
        vault_file(root),
        serde_json::to_string_pretty(&content).unwrap(),
    )
    .map_err(|e| e.to_string())
}

pub fn load_vault(root: &Path, password: &str) -> Result<Value, String> {
    if !vault_file(root).exists() {
        return Ok(empty_store());
    }
    if !verify_master_password(root, password) {
        return Err("Password vault tidak valid.".into());
    }
    let v = util::read_json(&vault_file(root))
        .ok_or_else(|| "Gagal membuka vault terenkripsi: format tidak valid".to_string())?;
    let get = |k: &str| {
        v.get(k)
            .and_then(|s| s.as_str())
            .ok_or_else(|| format!("Gagal membuka vault terenkripsi: field {k} hilang"))
            .and_then(hex_decode)
    };
    let salt = get("salt")?;
    let iv = get("iv")?;
    let tag = get("authTag")?;
    let mut data = get("data")?;
    data.extend_from_slice(&tag);
    let key_bytes = pbkdf2_sha256(password.as_bytes(), &salt, 100_000, 32);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    let decrypted = cipher
        .decrypt(Nonce::from_slice(&iv), data.as_slice())
        .map_err(|e| format!("Gagal membuka vault terenkripsi: {e}"))?;
    serde_json::from_slice(&decrypted).map_err(|e| format!("Gagal membuka vault terenkripsi: {e}"))
}

pub fn reset_vault(root: &Path) -> Result<(), String> {
    // Perbaikan dari JS (reset rusak): hapus kedua file.
    for f in [vault_file(root), hash_file(root)] {
        if f.exists() {
            fs::remove_file(&f).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

const HEURISTIC_PATTERNS: &[&str] = &[
    r"\b(hobi|suka|gemar|senang|hobbies|hobby|main|koleksi)\b",
    r"\b(gaya|bahasa|singkatan|diksi|tone|karakter)\b",
    r"\b(cita-cita|impian|target|tujuan|keinginan|ambisi|dream|goal|goals)\b",
    r"\b(marah|sedih|senang|cemas|takut|kesal|benci|bahagia|kecewa|mood)\b",
    r"\b(sayang|cinta|keluarga|orang tua|pacar|istri|suami|anak|ibu|ayah)\b",
    r"\b(percaya|kepercayaan|orang terpercaya|andalan|mentor)\b",
    r"\b(teman|sahabat|kawan|bro|bestie|friend|friends)\b",
];

pub fn has_personality_signals(user_messages: &[String]) -> bool {
    if user_messages.is_empty() {
        return false;
    }
    let text = user_messages.join(" ").to_lowercase();
    HEURISTIC_PATTERNS.iter().any(|p| {
        regex::Regex::new(&format!("(?i){p}"))
            .map(|re| re.is_match(&text))
            .unwrap_or(false)
    })
}

fn apply_qc(item: &Value) -> Option<Value> {
    let fact = item.get("fact")?.as_str()?.trim().to_string();
    let len = fact.chars().count();
    if !(3..=300).contains(&len) {
        return None;
    }
    if regex::Regex::new(r"(?i)^(halo|apa kabar|test|terima kasih|ok|iya|tidak)$")
        .unwrap()
        .is_match(&fact)
    {
        return None;
    }
    let confidence = item
        .get("confidence")
        .and_then(|c| c.as_f64())
        .unwrap_or(0.85);
    if confidence < 0.8 {
        return None;
    }
    Some(json!({
        "fact": fact,
        "confidence": confidence,
        "updatedAt": chrono::Local::now().format("%Y-%m-%d").to_string(),
    }))
}

pub const EXTRACT_SYSTEM: &str = "Kamu adalah Sistem Quality Control EMORA RECORDS. Ekstrak data kepribadian berkeyakinan tinggi dalam format JSON murni.";

pub fn extract_prompt(user_messages: &[String]) -> String {
    format!(
        "Analisis percakapan pengguna berikut dan ekstrak fakta kepribadian pengguna HANYA jika ditemukan fakta berkeyakinan tinggi (confidence >= 0.8).\nKategori kepribadian:\n1. hobby: Hobi & minat\n2. writingStyle: Gaya/tone menulis\n3. dreams: Impian/cita-cita\n4. emotion: Karakter emosi/mood\n5. lovedOnes: Orang yang dicintai\n6. trustedPeople: Orang terpercaya\n7. friends: Teman/sahabat\n\nRespon Wajib dalam format JSON murni berikut (kosongkan array jika tidak ada fakta pasti):\n{{\n  \"hobby\": [{{\"fact\": \"...\", \"confidence\": 0.9}}],\n  \"writingStyle\": [],\n  \"dreams\": [],\n  \"emotion\": [],\n  \"lovedOnes\": [],\n  \"trustedPeople\": [],\n  \"friends\": []\n}}\n\nPesan Pengguna:\n{}",
        user_messages.join("\n---\n")
    )
}

/// Ekstraksi dengan LLM yang diinjeksi (mock di test). `llm` menerima
/// (system, user) -> teks respons.
pub async fn extract_and_record<F, Fut>(
    root: &Path,
    user_messages: &[String],
    password: &str,
    llm: F,
) -> Result<usize, String>
where
    F: FnOnce(String, String) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    if password.is_empty() || !verify_master_password(root, password) {
        return Err("No valid vault password".into());
    }
    if !has_personality_signals(user_messages) {
        return Ok(0);
    }
    let last15: Vec<String> = user_messages.iter().rev().take(15).rev().cloned().collect();
    if last15.is_empty() {
        return Ok(0);
    }
    let mut store = load_vault(root, password)?;
    let response = llm(EXTRACT_SYSTEM.to_string(), extract_prompt(&last15)).await?;
    let json_text = response
        .replace("```json", "")
        .replace("```", "")
        .trim()
        .to_string();
    let parsed: Value = serde_json::from_str(&json_text).map_err(|e| e.to_string())?;
    let mut new_count = 0usize;
    if let Some(obj) = parsed.as_object() {
        for (category, items) in obj {
            if !CATEGORIES.iter().any(|(k, _)| k == category) {
                continue;
            }
            let Some(items) = items.as_array() else {
                continue;
            };
            for item in items {
                if let Some(validated) = apply_qc(item) {
                    let fact_lower = validated["fact"].as_str().unwrap_or("").to_lowercase();
                    let arr = store
                        .get_mut(category)
                        .and_then(|v| v.as_array_mut())
                        .ok_or("store rusak")?;
                    let exists = arr.iter().any(|e| {
                        e.get("fact")
                            .and_then(|f| f.as_str())
                            .map(|f| f.to_lowercase() == fact_lower)
                            .unwrap_or(false)
                    });
                    if !exists {
                        arr.push(validated);
                        new_count += 1;
                    }
                }
            }
        }
    }
    if new_count > 0 {
        store["lastUpdated"] =
            json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        save_vault(root, password, &store)?;
    }
    Ok(new_count)
}

/// LLM produksi dari env snapshot (tanpa tools).
pub fn llm_from_vars(
    vars: &std::collections::HashMap<String, String>,
) -> Result<Arc<dyn emora_engine::ChatLlm>, String> {
    // Hanya bila provider benar-benar terkonfigurasi; tanpa ini
    // detect_provider jatuh ke ollama localhost dan invoke akan
    // mencoba jaringan yang tidak diminta (mis. kl install tanpa LLM).
    const CONFIG_KEYS: &[&str] = &[
        "MODEL_PROVIDER",
        "MODEL_URL",
        "MODEL_API",
        "GROQ_API_KEY",
        "GEMINI_API_KEY",
        "OPENROUTER_API_KEY",
        "NVIDIA_API_KEY",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "DEEPSEEK_API_KEY",
        "HUGGINGFACE_API_KEY",
    ];
    let configured = CONFIG_KEYS
        .iter()
        .any(|k| vars.get(*k).is_some_and(|v| !v.trim().is_empty()));
    if !configured {
        return Err("provider LLM belum terkonfigurasi".into());
    }
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let env = emora_provider::Env::from_pairs(pairs);
    let llm = emora_provider::create_llm(
        &env,
        Vec::new(),
        None,
        &emora_provider::CreateOptions::default(),
    )
    .map_err(|e| e.message)?;
    Ok(Arc::new(llm))
}

pub async fn invoke_llm_text(
    llm: &Arc<dyn emora_engine::ChatLlm>,
    system: &str,
    user: &str,
) -> Result<String, String> {
    let messages = vec![
        emora_provider::Message::system(system.to_string()),
        emora_provider::Message::human(user.to_string()),
    ];
    let resp = llm.invoke(&messages, &[]).await.map_err(|e| e.message)?;
    Ok(resp.content)
}

pub fn format_store(store: &Value) -> String {
    let mut lines = Vec::new();
    for (key, label) in CATEGORIES {
        let items = store.get(key).and_then(|v| v.as_array());
        lines.push(format!("{label} ({key}):"));
        match items {
            Some(items) if !items.is_empty() => {
                for item in items {
                    lines.push(format!(
                        "  - {} (confidence {}, {})",
                        item.get("fact").and_then(|f| f.as_str()).unwrap_or(""),
                        item.get("confidence")
                            .map(|c| c.to_string())
                            .unwrap_or_default(),
                        item.get("updatedAt").and_then(|f| f.as_str()).unwrap_or("")
                    ));
                }
            }
            _ => lines.push("  (kosong)".into()),
        }
    }
    if let Some(u) = store.get("lastUpdated").and_then(|v| v.as_str()) {
        lines.push(format!("Terakhir diperbarui: {u}"));
    }
    lines.join("\n")
}

pub fn store_counts(store: &Value) -> Vec<(String, usize)> {
    CATEGORIES
        .iter()
        .map(|(key, label)| {
            (
                label.to_string(),
                store
                    .get(key)
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0),
            )
        })
        .collect()
}
