//! Helper bersama Fase 6: path aman component-wise, JSON file, HTTP
//! sinkron (thread sendiri + runtime tokio + reqwest, aman dipanggil
//! dari konteks sinkron Tool::execute / hooks), ZIP aman (store writer +
//! inflate reader, anti zip-slip), base64, random.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

pub fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Normalisasi leksikal (tanpa sentuh disk).
pub fn normalize(path: &Path) -> PathBuf {
    emora_tools::normalize_path(path)
}

/// Gabung `rel` ke `base` dengan guard traversal component-wise:
/// hasil harus tetap di dalam base. `rel` absolut ditolak kecuali
/// sudah di dalam base.
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let base_n = normalize(base);
    let cand = Path::new(rel);
    let joined = if cand.is_absolute() {
        normalize(cand)
    } else {
        normalize(&base_n.join(cand))
    };
    if joined == base_n || joined.starts_with(&base_n) {
        Ok(joined)
    } else {
        Err(format!("Path di luar batas yang diizinkan: {rel}"))
    }
}

/// Satu segmen nama aman (bukan path): tolak /, \, .., kosong.
pub fn safe_segment(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty()
        || n == "."
        || n == ".."
        || n.contains('/')
        || n.contains('\\')
        || n.contains('\0')
    {
        return Err(format!("Nama tidak valid: {name:?}"));
    }
    Ok(n.to_string())
}

pub fn read_json(path: &Path) -> Option<Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

pub fn write_json_pretty(path: &Path, v: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, serde_json::to_string_pretty(v).unwrap()).map_err(|e| e.to_string())
}

/// Tulis atomik tmp+rename (pattern tracker dll).
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, content).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if ft.is_file() {
            fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
        // symlink dilewati (keamanan)
    }
    Ok(())
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    // Fallback xorshift dari waktu+pid (hanya bila /dev/urandom absen).
    let mut state = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e3779b97f4a7c15))
        ^ (std::process::id() as u64).wrapping_mul(0x2545f4914f6cdd1d);
    for b in buf.iter_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *b = (state >> 32) as u8;
    }
    buf
}

const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(B64[(b[0] >> 2) as usize] as char);
        out.push(B64[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut vals = Vec::new();
    for c in s.trim().trim_end_matches('=').chars() {
        let v = B64
            .iter()
            .position(|&x| x as char == c)
            .ok_or_else(|| "base64 tidak valid".to_string())?;
        vals.push(v as u8);
    }
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        if chunk.len() >= 2 {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
        }
        if chunk.len() >= 3 {
            out.push(((chunk[1] & 15) << 4) | (chunk[2] >> 2));
        }
        if chunk.len() >= 4 {
            out.push(((chunk[2] & 3) << 6) | chunk[3]);
        }
    }
    Ok(out)
}

pub fn hex_encode(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

// ── HTTP sinkron ─────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

#[derive(Debug, Clone, Default)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_secs: u64,
    pub insecure_tls: bool,
}

/// HTTP sinkron: dijalankan di thread terpisah dengan runtime tokio
/// sendiri, jadi aman dari konteks sinkron maupun dari dalam runtime
/// async lain (tidak nested block_on).
pub fn http_sync(req: HttpRequest) -> Result<HttpResponse, String> {
    let handle = std::thread::spawn(move || -> Result<HttpResponse, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async move {
            let timeout = if req.timeout_secs == 0 {
                30
            } else {
                req.timeout_secs
            };
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(timeout))
                .danger_accept_invalid_certs(req.insecure_tls)
                .build()
                .map_err(|e| e.to_string())?;
            let method =
                reqwest::Method::from_bytes(req.method.as_bytes()).unwrap_or(reqwest::Method::GET);
            let mut builder = client.request(method, &req.url);
            for (k, v) in &req.headers {
                builder = builder.header(k, v);
            }
            if let Some(body) = req.body {
                builder = builder.body(body);
            }
            let resp = builder.send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let mut headers = HashMap::new();
            for (k, v) in resp.headers() {
                headers.insert(
                    k.as_str().to_lowercase(),
                    v.to_str().unwrap_or("").to_string(),
                );
            }
            let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    });
    handle.join().map_err(|_| "thread HTTP panik".to_string())?
}

pub fn http_get(
    url: &str,
    headers: &[(String, String)],
    timeout_secs: u64,
) -> Result<HttpResponse, String> {
    http_sync(HttpRequest {
        method: "GET".into(),
        url: url.into(),
        headers: headers.to_vec(),
        timeout_secs,
        ..Default::default()
    })
}

pub fn http_post_json(
    url: &str,
    body: &Value,
    headers: &[(String, String)],
    timeout_secs: u64,
) -> Result<HttpResponse, String> {
    let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
    h.extend(headers.iter().cloned());
    http_sync(HttpRequest {
        method: "POST".into(),
        url: url.into(),
        headers: h,
        body: Some(serde_json::to_vec(body).unwrap()),
        timeout_secs,
        ..Default::default()
    })
}

/// Multipart form-data manual (publish hub). fields teks + 1 file.
pub fn multipart_body(
    boundary: &str,
    fields: &[(String, String)],
    file_field: Option<(&str, &str, &[u8])>,
) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in fields {
        out.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    if let Some((field, filename, data)) = file_field {
        out.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Interpolasi ${VAR} dari map (env snapshot) lalu process env.
pub fn interpolate(s: &str, vars: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find('}') {
            Some(end) => {
                let key = &after[..end];
                let val = vars
                    .get(key)
                    .cloned()
                    .or_else(|| std::env::var(key).ok())
                    .unwrap_or_default();
                out.push_str(&val);
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

// ── ZIP (store writer + inflate reader, anti zip-slip) ──────────────────

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb88320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    let mut crc = 0xffffffffu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffffffff
}

/// Buat zip (metode store, tanpa kompresi — valid untuk semua unzip).
pub fn zip_create(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let name_b = name.as_bytes();
        out.extend_from_slice(&0x04034b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method store
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0x21u16.to_le_bytes()); // date 1980-01-01
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(data);

        central.extend_from_slice(&0x02014b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // int attr
        central.extend_from_slice(&0u32.to_le_bytes()); // ext attr
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_b);
    }
    let central_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x06054b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

/// Baca zip: metode store (0) + deflate (8). Nama entri divalidasi
/// anti zip-slip oleh pemanggil saat menulis (safe_join).
pub fn zip_read(data: &[u8]) -> Result<Vec<ZipEntry>, String> {
    let rd16 = |d: &[u8], p: usize| -> Result<u16, String> {
        d.get(p..p + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .ok_or_else(|| "zip terpotong".to_string())
    };
    let rd32 = |d: &[u8], p: usize| -> Result<u32, String> {
        d.get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| "zip terpotong".to_string())
    };
    let decode = |method: u16, comp: &[u8]| -> Result<Vec<u8>, String> {
        match method {
            0 => Ok(comp.to_vec()),
            8 => inflate(comp),
            m => Err(format!("metode kompresi zip {m} tidak didukung")),
        }
    };
    // Jalur utama: central directory (menangani data descriptor flag bit 3
    // di mana ukuran di local header 0 — umum pada zip hasil streaming).
    if data.len() >= 22 {
        let tail_start = data.len().saturating_sub(22 + 65_536);
        let mut eocd = None;
        let mut i = data.len() - 22;
        loop {
            if rd32(data, i)? == 0x06054b50 {
                eocd = Some(i);
                break;
            }
            if i == tail_start {
                break;
            }
            i -= 1;
        }
        if let Some(eocd) = eocd {
            let count = rd16(data, eocd + 10)? as usize;
            let mut pos = rd32(data, eocd + 16)? as usize;
            let mut entries = Vec::new();
            for _ in 0..count {
                if rd32(data, pos)? != 0x02014b50 {
                    return Err("central directory zip rusak".into());
                }
                let method = rd16(data, pos + 10)?;
                let comp_size = rd32(data, pos + 20)? as usize;
                let name_len = rd16(data, pos + 28)? as usize;
                let extra_len = rd16(data, pos + 30)? as usize;
                let comment_len = rd16(data, pos + 32)? as usize;
                let local_off = rd32(data, pos + 42)? as usize;
                let name = String::from_utf8_lossy(
                    data.get(pos + 46..pos + 46 + name_len)
                        .ok_or("zip terpotong")?,
                )
                .to_string();
                if rd32(data, local_off)? != 0x04034b50 {
                    return Err("local header zip rusak".into());
                }
                let l_name = rd16(data, local_off + 26)? as usize;
                let l_extra = rd16(data, local_off + 28)? as usize;
                let data_start = local_off + 30 + l_name + l_extra;
                let comp = data
                    .get(data_start..data_start + comp_size)
                    .ok_or("zip terpotong")?;
                if !name.ends_with('/') {
                    entries.push(ZipEntry {
                        name,
                        data: decode(method, comp)?,
                    });
                }
                pos += 46 + name_len + extra_len + comment_len;
            }
            return Ok(entries);
        }
    }
    // Fallback: scan local header berurutan.
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let sig = rd32(data, pos)?;
        if sig == 0x02014b50 || sig == 0x06054b50 {
            break;
        }
        if sig != 0x04034b50 {
            return Err(format!("signature zip tidak dikenal: {sig:#x}"));
        }
        let method = rd16(data, pos + 8)?;
        let comp_size = rd32(data, pos + 18)? as usize;
        let name_len = rd16(data, pos + 26)? as usize;
        let extra_len = rd16(data, pos + 28)? as usize;
        let name_start = pos + 30;
        let name = String::from_utf8_lossy(
            data.get(name_start..name_start + name_len)
                .ok_or("zip terpotong")?,
        )
        .to_string();
        let data_start = name_start + name_len + extra_len;
        let comp = data
            .get(data_start..data_start + comp_size)
            .ok_or("zip terpotong")?;
        if !name.ends_with('/') {
            entries.push(ZipEntry {
                name,
                data: decode(method, comp)?,
            });
        }
        pos = data_start + comp_size;
    }
    Ok(entries)
}

pub fn zip_extract(data: &[u8], dest: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = zip_read(data)?;
    let mut written = Vec::new();
    for e in entries {
        // Tolak path absolut & traversal.
        let rel = e.name.replace('\\', "/");
        if rel.starts_with('/') || rel.split('/').any(|c| c == "..") {
            return Err(format!("entri zip berbahaya ditolak: {}", e.name));
        }
        let target = safe_join(dest, &rel)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let mut f = fs::File::create(&target).map_err(|err| err.to_string())?;
        f.write_all(&e.data).map_err(|err| err.to_string())?;
        written.push(target);
    }
    Ok(written)
}

// DEFLATE (RFC 1951) inflate — implementasi ringkas.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u32,
}
impl<'a> BitReader<'a> {
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0u32;
        for i in 0..n {
            let byte = *self.data.get(self.pos).ok_or("deflate terpotong")?;
            let b = (byte >> self.bit) & 1;
            v |= (b as u32) << i;
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.pos += 1;
            }
        }
        Ok(v)
    }
    fn align_byte(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.pos += 1;
        }
    }
}

struct Huffman {
    // (code, len) -> symbol via map lookup linear per panjang
    codes: HashMap<(u32, u32), u16>,
    max_len: u32,
}
impl Huffman {
    fn new(lengths: &[u8]) -> Huffman {
        let mut bl_count = [0u32; 16];
        for &l in lengths {
            if l > 0 {
                bl_count[l as usize] += 1;
            }
        }
        let mut code = 0u32;
        let mut next_code = [0u32; 16];
        for bits in 1..16 {
            code = (code + bl_count[bits - 1]) << 1;
            next_code[bits] = code;
        }
        let mut codes = HashMap::new();
        let mut max_len = 0;
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                codes.insert((next_code[l as usize], l as u32), sym as u16);
                next_code[l as usize] += 1;
                max_len = max_len.max(l as u32);
            }
        }
        Huffman { codes, max_len }
    }
    fn decode(&self, br: &mut BitReader) -> Result<u16, String> {
        let mut code = 0u32;
        for len in 1..=self.max_len {
            code = (code << 1) | br.bits(1)?;
            if let Some(&sym) = self.codes.get(&(code, len)) {
                return Ok(sym);
            }
        }
        Err("kode huffman deflate tidak valid".into())
    }
}

const LENGTH_BASE: [u32; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

pub fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut br = BitReader {
        data,
        pos: 0,
        bit: 0,
    };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let bfinal = br.bits(1)?;
        let btype = br.bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = u16::from_le_bytes([
                    *data.get(br.pos).ok_or("deflate terpotong")?,
                    *data.get(br.pos + 1).ok_or("deflate terpotong")?,
                ]) as usize;
                br.pos += 4;
                let chunk = data.get(br.pos..br.pos + len).ok_or("deflate terpotong")?;
                out.extend_from_slice(chunk);
                br.pos += len;
            }
            1 | 2 => {
                let (lit, dist) = if btype == 1 {
                    let mut lit_len = [0u8; 288];
                    for (i, l) in lit_len.iter_mut().enumerate() {
                        *l = match i {
                            0..=143 => 8,
                            144..=255 => 9,
                            256..=279 => 7,
                            _ => 8,
                        };
                    }
                    (Huffman::new(&lit_len), Huffman::new(&[5u8; 30]))
                } else {
                    let hlit = br.bits(5)? as usize + 257;
                    let hdist = br.bits(5)? as usize + 1;
                    let hclen = br.bits(4)? as usize + 4;
                    const ORDER: [usize; 19] = [
                        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                    ];
                    let mut code_len = [0u8; 19];
                    for &idx in ORDER.iter().take(hclen) {
                        code_len[idx] = br.bits(3)? as u8;
                    }
                    let code_huff = Huffman::new(&code_len);
                    let total = hlit + hdist;
                    let mut lengths = vec![0u8; total];
                    let mut i = 0;
                    while i < total {
                        let sym = code_huff.decode(&mut br)?;
                        match sym {
                            0..=15 => {
                                lengths[i] = sym as u8;
                                i += 1;
                            }
                            16 => {
                                let prev = *lengths
                                    .get(i.wrapping_sub(1))
                                    .ok_or("deflate repeat tanpa prev")?;
                                let repeat = 3 + br.bits(2)? as usize;
                                for _ in 0..repeat {
                                    if i >= total {
                                        break;
                                    }
                                    lengths[i] = prev;
                                    i += 1;
                                }
                            }
                            17 => {
                                let repeat = 3 + br.bits(3)? as usize;
                                i = (i + repeat).min(total);
                            }
                            18 => {
                                let repeat = 11 + br.bits(7)? as usize;
                                i = (i + repeat).min(total);
                            }
                            _ => return Err("simbol code-length deflate tidak valid".into()),
                        }
                    }
                    (
                        Huffman::new(&lengths[..hlit]),
                        Huffman::new(&lengths[hlit..]),
                    )
                };
                loop {
                    let sym = lit.decode(&mut br)?;
                    match sym {
                        0..=255 => out.push(sym as u8),
                        256 => break,
                        257..=285 => {
                            let idx = (sym - 257) as usize;
                            if idx >= 29 {
                                return Err("length symbol deflate tidak valid".into());
                            }
                            let length = LENGTH_BASE[idx] + br.bits(LENGTH_EXTRA[idx])?;
                            let dsym = dist.decode(&mut br)? as usize;
                            if dsym >= 30 {
                                return Err("distance symbol deflate tidak valid".into());
                            }
                            let distance = DIST_BASE[dsym] + br.bits(DIST_EXTRA[dsym])?;
                            let start = out
                                .len()
                                .checked_sub(distance as usize)
                                .ok_or("distance deflate melebihi output")?;
                            for j in 0..length as usize {
                                let b = out[start + j];
                                out.push(b);
                            }
                        }
                        _ => return Err("simbol deflate tidak valid".into()),
                    }
                }
            }
            _ => return Err("btype deflate tidak valid".into()),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

pub fn strip_html(html: &str) -> String {
    let mut s = html.to_string();
    for tag in ["script", "style", "noscript"] {
        loop {
            let lower = s.to_lowercase();
            let Some(start) = lower.find(&format!("<{tag}")) else {
                break;
            };
            let Some(end_rel) = lower[start..].find(&format!("</{tag}>")) else {
                break;
            };
            let end = start + end_rel + tag.len() + 3;
            s.replace_range(start..end.min(s.len()), " ");
        }
    }
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push('\n');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    out.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn html_title(html: &str) -> Option<String> {
    let lower = html.to_lowercase();
    let start = lower.find("<title")?;
    let gt = lower[start..].find('>')? + start + 1;
    let end = lower[gt..].find("</title>")? + gt;
    let t = strip_html(&html[gt..end]);
    if t.is_empty() {
        None
    } else {
        Some(t.lines().next().unwrap_or("").trim().to_string())
    }
}

/// Komponen path aman untuk topic/subtopic/filename (tolak traversal).
pub fn guard_component(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() || n.contains('/') || n.contains('\\') || n == ".." || n == "." {
        return Err(format!("Komponen path tidak valid: {name:?}"));
    }
    Ok(n.to_string())
}

pub fn path_components_safe(p: &Path) -> bool {
    p.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}
