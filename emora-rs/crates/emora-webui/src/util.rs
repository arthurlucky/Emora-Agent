//! Helper bersama handler WebUI: respons JSON/error persis kontrak
//! `webui/server.js`, redaksi secret, sanitasi path component-wise,
//! parsing body JSON/urlencoded, dan pemetaan sesi.

use std::path::{Component, Path, PathBuf};

use axum::body::Bytes;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

use emora_engine::SessionInfo;

/// Respons JSON 200 (semua sukses server.js = 200).
pub fn ok(value: Value) -> Response {
    Json(value).into_response()
}

/// Error `{error: msg}` dengan status tertentu (dominan 500 di JS).
pub fn err(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

pub fn err500(message: impl Into<String>) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, message)
}

pub fn err400(message: impl Into<String>) -> Response {
    err(StatusCode::BAD_REQUEST, message)
}

pub fn err404(message: impl Into<String>) -> Response {
    err(StatusCode::NOT_FOUND, message)
}

/// Timestamp ISO-8601 UTC milidetik persis `Date.toISOString()`.
pub fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn iso_of_system_time(t: std::time::SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Utc> = t.into();
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 8 hex acak (multer `crypto.randomBytes(4).toString('hex')`).
pub fn random_hex8() -> String {
    emora_engine::random_uuid()
        .chars()
        .filter(|c| *c != '-')
        .take(8)
        .collect()
}

// ── Redaksi secret ──────────────────────────────────────────────────────────

/// Key yang nilainya dianggap secret (divergensi keamanan dari JS yang
/// membocorkan config mentah termasuk token di GET /api/gateways dan
/// GET /api/swarm/config/:id).
pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_lowercase();
    ["token", "key", "secret", "password", "api"]
        .iter()
        .any(|needle| k.contains(needle))
        // `api` saja terlalu luas (mis. "capital"); batasi pola api yang
        // memang kredensial: model_api, api_key, apikey, api-key.
        && (k.contains("token")
            || k.contains("secret")
            || k.contains("password")
            || k.ends_with("_api")
            || k.contains("api_key")
            || k.contains("apikey")
            || k.contains("api-key")
            || k.ends_with("_key")
            || k == "key")
}

/// Nilai hasil redaksi yang dikirim balik frontend tidak boleh menimpa
/// secret asli saat POST simpan. Kenali pola `redact_key`
/// (`sk-...53b8`, `***`) dan placeholder umum.
pub fn is_redacted_value(value: &str) -> bool {
    let v = value.trim();
    v == "***"
        || v == "<redacted>"
        || v.eq_ignore_ascii_case("redacted")
        || (v.contains("-...") && v.chars().count() <= 16)
        || v.chars().all(|c| c == '*') && !v.is_empty()
}

/// Redaksi rekursif: nilai string di bawah key secret diganti
/// `redact_key` (kosong tetap kosong supaya frontend tahu belum diisi).
pub fn redact_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if is_secret_key(k) {
                    if let Some(s) = v.as_str() {
                        out.insert(k.clone(), json!(emora_core::redact_key(s)));
                        continue;
                    }
                }
                out.insert(k.clone(), redact_value(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        other => other.clone(),
    }
}

// ── Path safety ─────────────────────────────────────────────────────────────

/// Gabung `rel` ke `base` component-wise: tolak `..`, path absolut,
/// prefix, dan separator backslash (divergensi keamanan dari JS yang
/// memakai `path.join` + `startsWith` string).
pub fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    if rel.contains('\\') || rel.contains('\0') {
        return None;
    }
    let mut out = base.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        // Komponen tunggal harus Normal (bukan root/prefix).
        let p = Path::new(part);
        let mut comps = p.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => out.push(part),
            _ => return None,
        }
    }
    Some(out)
}

/// Seperti [`safe_join`], plus target yang ada harus tetap di dalam
/// base setelah canonicalize (symlink keluar ditolak).
pub fn safe_join_existing(base: &Path, rel: &str) -> Option<PathBuf> {
    let joined = safe_join(base, rel)?;
    let canon_base = base.canonicalize().ok()?;
    let canon = joined.canonicalize().ok()?;
    if canon.starts_with(&canon_base) {
        Some(canon)
    } else {
        None
    }
}

/// Nama tunggal aman (skill/project/container): tanpa separator,
/// bukan `.`/`..`, tidak kosong.
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// ID container swarm (sama dengan CLI Fase 5).
pub fn is_valid_container_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// Percent-decode path/query (`%2F` dsb). `+` hanya berarti spasi di
/// query (urlencoded), bukan di path.
pub fn percent_decode(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Ambil satu parameter query dari URI mentah.
pub fn query_param(uri: &axum::http::Uri, name: &str) -> Option<String> {
    let query = uri.query()?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(k, true) == name {
            return Some(percent_decode(v, true));
        }
    }
    None
}

// ── Body parsing ────────────────────────────────────────────────────────────

/// Parse body request seperti express `json` + `urlencoded` (limit
/// ditegakkan layer DefaultBodyLimit). Body kosong → `{}` (req.body
/// express). JSON rusak → Err pesan (JS: error handler 500 {error}).
pub fn parse_body(headers: &HeaderMap, body: &Bytes) -> Result<Value, String> {
    if body.is_empty() {
        return Ok(json!({}));
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if content_type.starts_with("application/x-www-form-urlencoded") {
        let raw = String::from_utf8_lossy(body);
        let mut map = Map::new();
        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            map.insert(percent_decode(k, true), json!(percent_decode(v, true)));
        }
        return Ok(Value::Object(map));
    }
    serde_json::from_slice::<Value>(body).map_err(|e| e.to_string())
}

/// String truthy JS dari field body (`!value` → None): string kosong,
/// null, false, 0, dan field absen semuanya falsy.
pub fn truthy_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

// ── Sesi ────────────────────────────────────────────────────────────────────

/// `{id,name,createdAt,updatedAt,messageCount}` persis sessionStore JS.
pub fn session_json(info: &SessionInfo) -> Value {
    json!({
        "id": info.id,
        "name": info.name,
        "createdAt": info.created_at,
        "updatedAt": info.updated_at,
        "messageCount": info.message_count,
    })
}

/// Sesi + `size` untuk /api/memory: `(messageCount || 1) * 380`.
pub fn memory_json(info: &SessionInfo) -> Value {
    let mut v = session_json(info);
    let count = if info.message_count == 0 {
        1
    } else {
        info.message_count
    };
    v["size"] = json!(count * 380);
    v
}

// ── MIME ────────────────────────────────────────────────────────────────────

pub fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("map") => "application/json; charset=utf-8",
        Some("pdf") => "application/pdf",
        Some("mp3") => "audio/mpeg",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// Ekstensi persis `path.extname`: termasuk titik, kosong untuk
/// dotfile/tanpa ekstensi.
pub fn extname(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match base.rfind('.') {
        Some(0) | None => String::new(),
        Some(i) => base[i..].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_key_detection() {
        assert!(is_secret_key("token"));
        assert!(is_secret_key("botToken"));
        assert!(is_secret_key("model_api"));
        assert!(is_secret_key("telegram_token"));
        assert!(is_secret_key("api_key"));
        assert!(is_secret_key("appToken"));
        assert!(!is_secret_key("phoneNumber"));
        assert!(!is_secret_key("allowedIds"));
        assert!(!is_secret_key("model_name"));
    }

    #[test]
    fn redacted_value_detection() {
        assert!(is_redacted_value("sk-...53b8"));
        assert!(is_redacted_value("***"));
        assert!(is_redacted_value("********"));
        assert!(!is_redacted_value("sk-nyata123456"));
        assert!(!is_redacted_value(""));
    }

    #[test]
    fn safe_join_rejects_traversal() {
        let base = Path::new("/tmp/root");
        assert_eq!(
            safe_join(base, "a/b.txt"),
            Some(PathBuf::from("/tmp/root/a/b.txt"))
        );
        assert_eq!(safe_join(base, "../etc/passwd"), None);
        assert_eq!(safe_join(base, "a/../../b"), None);
        assert_eq!(
            safe_join(base, "/etc/passwd"),
            Some(PathBuf::from("/tmp/root/etc/passwd"))
        );
        assert_eq!(safe_join(base, "a\\b"), None);
    }

    #[test]
    fn redact_recursive() {
        let v = json!({"token": "123456789:abcdef", "extra": {"phoneNumber": "62812"}});
        let r = redact_value(&v);
        assert_ne!(r["token"], "123456789:abcdef");
        assert_eq!(r["extra"]["phoneNumber"], "62812");
    }
}
