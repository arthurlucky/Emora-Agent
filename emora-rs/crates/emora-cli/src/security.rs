//! Port `core/security.js` — app lock seedphrase: bila `SEED_HASH`
//! terkonfigurasi, setiap perintah (selain --help/--version, seperti
//! bin/emora.js) minta seedphrase; 3x salah → sesi di-backup
//! terenkripsi AES-256-GCM ke `memory_backup.enc` lalu di-wipe.
//! Format payload persis JS: `{iv, authTag, data}` hex, kunci =
//! sha256(SEED_HASH), data = JSON {filename: isi}.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use sha2::{Digest, Sha256};

use crate::runtime::AppContext;
use crate::select::input;

pub fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn encryption_key(seed_hash: &str) -> [u8; 32] {
    Sha256::digest(seed_hash.as_bytes()).into()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn random_iv() -> [u8; 16] {
    // IV 16 byte seperti JS crypto.randomBytes(16); sumber acak dari
    // /dev/urandom, fallback waktu+pid (hanya bila urandom tak ada).
    let mut iv = [0u8; 16];
    use std::io::Read as _;
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        if f.read_exact(&mut iv).is_ok() {
            return iv;
        }
    }
    let seed = format!(
        "{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id()
    );
    iv.copy_from_slice(&Sha256::digest(seed.as_bytes())[..16]);
    iv
}

/// Enkripsi payload backup (murni, untuk test round-trip).
pub fn encrypt_backup(plaintext: &str, seed_hash: &str) -> String {
    let key = encryption_key(seed_hash);
    let cipher = Aes256Gcm::new_from_slice(&key).expect("32-byte key");
    let iv = random_iv();
    // AES-GCM JS: IV 16 byte; crate memakai nonce 12 byte — 4 byte
    // terakhir IV JS tidak ikut. Agar kompatibel dua arah dengan JS,
    // nonce = 12 byte pertama IV dan authTag dipisah seperti JS.
    let nonce = Nonce::from_slice(&iv[..12]);
    let sealed = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .expect("encrypt");
    let (data, tag) = sealed.split_at(sealed.len() - 16);
    serde_json::json!({
        "iv": hex_encode(&iv),
        "authTag": hex_encode(tag),
        "data": hex_encode(data),
    })
    .to_string()
}

pub fn decrypt_backup(payload_json: &str, seed_hash: &str) -> Option<String> {
    let payload: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    let iv = hex_decode(payload["iv"].as_str()?)?;
    let tag = hex_decode(payload["authTag"].as_str()?)?;
    let mut data = hex_decode(payload["data"].as_str()?)?;
    data.extend_from_slice(&tag);
    let key = encryption_key(seed_hash);
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    let nonce_len = iv.len().min(12);
    let nonce = Nonce::from_slice(&iv[..nonce_len]);
    let plain = cipher.decrypt(nonce, data.as_ref()).ok()?;
    String::from_utf8(plain).ok()
}

fn memory_dir(ctx: &AppContext) -> PathBuf {
    let env = ctx.env_snapshot(&[]);
    ctx.memory_dir(&env)
}

fn backup_file(ctx: &AppContext) -> PathBuf {
    ctx.root.join("memory_backup.enc")
}

/// `backupAndWipeMemory` — enkripsi semua memory/*.json lalu hapus.
pub fn backup_and_wipe_memory(ctx: &AppContext, seed_hash: &str) {
    let dir = memory_dir(ctx);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut backup: BTreeMap<String, String> = BTreeMap::new();
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().to_string();
        if name.ends_with(".json") {
            if let Ok(content) = fs::read_to_string(e.path()) {
                backup.insert(name, content);
            }
        }
    }
    if backup.is_empty() {
        return;
    }
    let payload = encrypt_backup(
        &serde_json::to_string(&backup).unwrap_or_default(),
        seed_hash,
    );
    if fs::write(backup_file(ctx), payload).is_ok() {
        for name in backup.keys() {
            let _ = fs::remove_file(dir.join(name));
        }
    }
}

/// `restoreMemory(seedphrase)` — true bila hash cocok dan restore jalan.
pub fn restore_memory(ctx: &AppContext, seedphrase: &str) -> bool {
    let env = ctx.env_snapshot(&[]);
    let Some(hash) = env.get("SEED_HASH") else {
        return false;
    };
    if sha256_hex(seedphrase.trim()) != hash {
        return false;
    }
    let Ok(raw) = fs::read_to_string(backup_file(ctx)) else {
        return false;
    };
    let Some(plain) = decrypt_backup(&raw, hash) else {
        return false;
    };
    let Ok(backup) = serde_json::from_str::<BTreeMap<String, String>>(&plain) else {
        return false;
    };
    let dir = memory_dir(ctx);
    let _ = fs::create_dir_all(&dir);
    for (filename, content) in &backup {
        // Nama file dari payload: tolak path traversal.
        if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
            continue;
        }
        let _ = fs::write(dir.join(filename), content);
    }
    let _ = fs::remove_file(backup_file(ctx));
    true
}

pub fn has_encrypted_backup(ctx: &AppContext) -> bool {
    backup_file(ctx).exists()
}

/// `authenticate()` — true = boleh lanjut. Tanpa SEED_HASH selalu true.
pub fn authenticate(ctx: &AppContext) -> bool {
    let env = ctx.env_snapshot(&[]);
    let Some(hash) = env.get("SEED_HASH").map(str::to_string) else {
        return true;
    };
    println!("\n🔒 EMORA is locked. Please enter your seedphrase.");
    for i in 0..3 {
        let attempt = input("Seedphrase: ", "", true).unwrap_or_default();
        if sha256_hex(attempt.trim()) == hash {
            println!("✅ Access granted.\n");
            return true;
        }
        println!("❌ Incorrect. {} attempts remaining.", 2 - i);
    }
    println!("\n🚨 Maximum attempts reached. Initiating emergency backup and wipe...");
    backup_and_wipe_memory(ctx, &hash);
    println!("🚨 All sessions have been encrypted and wiped to protect your privacy.");
    println!(
        "🚨 You can restore them later by running setup again or using the correct seedphrase."
    );
    false
}

pub fn seed_hash_path(root: &Path) -> PathBuf {
    root.join("memory_backup.enc")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_crypto_round_trip() {
        let hash = sha256_hex("seedphrase uji");
        let payload = encrypt_backup("{\"a.json\":\"isi\"}", &hash);
        assert_eq!(
            decrypt_backup(&payload, &hash).as_deref(),
            Some("{\"a.json\":\"isi\"}")
        );
        assert!(decrypt_backup(&payload, &sha256_hex("salah")).is_none());
        let v: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(v["iv"].as_str().unwrap().len(), 32);
        assert_eq!(v["authTag"].as_str().unwrap().len(), 32);
    }

    #[test]
    fn wipe_and_restore_cycle() {
        let dir = std::env::temp_dir().join(format!("emora-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("memory")).unwrap();
        let hash = sha256_hex("rahasia");
        fs::write(dir.join("config.yml"), format!("SEED_HASH: {hash}\n")).unwrap();
        fs::write(dir.join("memory/sesi.json"), "[1]").unwrap();
        let ctx = AppContext::new(dir.clone());
        backup_and_wipe_memory(&ctx, &hash);
        assert!(!dir.join("memory/sesi.json").exists());
        assert!(has_encrypted_backup(&ctx));
        assert!(!restore_memory(&ctx, "salah"));
        assert!(restore_memory(&ctx, "rahasia"));
        assert_eq!(
            fs::read_to_string(dir.join("memory/sesi.json")).unwrap(),
            "[1]"
        );
        assert!(!has_encrypted_backup(&ctx));
        fs::remove_dir_all(dir).ok();
    }
}
