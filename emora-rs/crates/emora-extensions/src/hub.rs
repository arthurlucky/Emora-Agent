//! Community Hub — port `cli/cmd-community.js` + `tools/emora_hub.js`.
//! Base konsisten CLI (`EMORA_HUB` default
//! https://emora-backend.vercel.app; endpoint /api/... dan POST
//! /post?apikey=) — memperbaiki inkonsistensi /api tool JS.
//! install:tool memasang sebagai plugin (bukan edit core/tools.js).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::util;

pub fn hub_base(vars: &HashMap<String, String>) -> String {
    vars.get("EMORA_HUB")
        .cloned()
        .or_else(|| std::env::var("EMORA_HUB").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://emora-backend.vercel.app".to_string())
        .trim_end_matches('/')
        .to_string()
}

pub struct HubClient {
    pub base: String,
    pub api_key: Option<String>,
}

impl HubClient {
    pub fn new(base: String, api_key: Option<String>) -> Self {
        HubClient {
            base: base.trim_end_matches('/').to_string(),
            api_key,
        }
    }

    pub fn search(&self, kind: &str, query: &str) -> Result<Vec<Value>, String> {
        let endpoint = if kind == "tool" {
            "searchtool"
        } else {
            "searchskill"
        };
        let url = format!("{}/api/{endpoint}?q={}", self.base, util::url_encode(query));
        let resp = util::http_get(&url, &[], 30)?;
        if resp.status >= 400 {
            return Err(format!("Gagal mencari: {}", resp.status));
        }
        let data = resp.json().ok_or("Respon API tidak valid.")?;
        Ok(data
            .get("data")
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub fn popular(&self, kind: &str) -> Result<Vec<Value>, String> {
        let endpoint = if kind == "tool" {
            "getpopulartools"
        } else {
            "getpopularskill"
        };
        let url = format!("{}/api/{endpoint}", self.base);
        let resp = util::http_get(&url, &[], 30)?;
        if resp.status >= 400 {
            return Err(format!("Gagal menghubungi API (Status: {}).", resp.status));
        }
        let data = resp.json().ok_or("Respon API tidak valid.")?;
        Ok(data
            .get("data")
            .and_then(|d| d.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub fn install_info(&self, kind: &str, slug: &str) -> Result<Value, String> {
        let clean = slug.strip_prefix('@').unwrap_or(slug);
        let mut parts = clean.splitn(2, '/');
        let (user, name) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if user.is_empty() || name.is_empty() {
            return Err(format!(
                "Format slug tidak valid: {slug}. Gunakan @user/nama atau user/nama."
            ));
        }
        let endpoint = if kind == "tool" {
            "install/tool"
        } else {
            "install/skill"
        };
        let url = format!("{}/api/{endpoint}/@{user}/{name}", self.base);
        let resp = util::http_get(&url, &[], 30)?;
        if resp.status >= 400 {
            return Err(format!(
                "Gagal mendapatkan info paket: {} - {}",
                resp.status,
                resp.text()
            ));
        }
        let data = resp.json().ok_or("Respon API tidak valid.")?;
        if data.get("success").and_then(|b| b.as_bool()) != Some(true) {
            return Err("Respon API tidak valid.".into());
        }
        data.get("data")
            .cloned()
            .ok_or_else(|| "Respon API tidak valid.".to_string())
    }

    pub fn download(&self, url: &str) -> Result<Vec<u8>, String> {
        let full = if url.starts_with('/') {
            format!("{}{url}", self.base)
        } else {
            url.replace("localhost", "127.0.0.1")
        };
        let resp = util::http_get(&full, &[], 60)?;
        if resp.status >= 400 {
            return Err(format!("Gagal download: {}", resp.status));
        }
        Ok(resp.body)
    }

    /// POST multipart /post?apikey= (paritas API JS).
    pub fn publish(
        &self,
        tipe: &str,
        name: &str,
        description: &str,
        tags: &str,
        zip_name: &str,
        zip_data: &[u8],
    ) -> Result<Value, String> {
        let api_key = self
            .api_key
            .clone()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                "API key hub belum diatur. Jalankan: emora community --setkey=<key>".to_string()
            })?;
        let boundary = format!("----emora{}", util::hex_encode(&util::random_bytes(8)));
        let mut fields = vec![
            ("tipe".to_string(), tipe.to_string()),
            ("description".to_string(), description.to_string()),
            ("tags".to_string(), tags.to_string()),
        ];
        if !name.is_empty() {
            fields.push(("name".to_string(), name.to_string()));
        }
        let body = util::multipart_body(&boundary, &fields, Some(("file", zip_name, zip_data)));
        let url = format!("{}/post?apikey={}", self.base, util::url_encode(&api_key));
        let resp = util::http_sync(util::HttpRequest {
            method: "POST".into(),
            url,
            headers: vec![(
                "Content-Type".into(),
                format!("multipart/form-data; boundary={boundary}"),
            )],
            body: Some(body),
            timeout_secs: 60,
            insecure_tls: false,
        })?;
        if resp.status >= 400 {
            return Err(format!("Upload error {}: {}", resp.status, resp.text()));
        }
        resp.json()
            .ok_or_else(|| "Respon upload bukan JSON valid.".to_string())
    }
}

fn slugify(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Info paket untuk install: slug langsung atau search fallback hasil pertama.
pub fn resolve_package(hub: &HubClient, kind: &str, name: &str) -> Result<Value, String> {
    if name.contains('/') {
        hub.install_info(kind, name)
    } else {
        let items = hub.search(kind, name)?;
        let item = items.first().ok_or_else(|| {
            format!(
                "{} \"{name}\" tidak ditemukan.",
                if kind == "tool" { "Tool" } else { "Skill" }
            )
        })?;
        let author = item.get("author").and_then(|a| a.as_str()).unwrap_or("");
        let slug = item.get("slug").and_then(|a| a.as_str()).unwrap_or("");
        if author.is_empty() || slug.is_empty() {
            // Tanpa author/slug: pakai item search apa adanya bila ada download.
            if item.get("download").is_some() {
                return Ok(item.clone());
            }
            return Err("Respon API tidak valid.".into());
        }
        hub.install_info(kind, &format!("{author}/{slug}"))
    }
}

pub fn install_skill_from_package(
    root: &Path,
    hub: &HubClient,
    pkg: &Value,
    catalog_version: &Arc<AtomicU64>,
) -> Result<PathBuf, String> {
    let download_url = pkg
        .get("download")
        .and_then(|d| d.as_str())
        .ok_or("Paket tidak punya URL download.")?;
    let zip_data = hub.download(download_url)?;
    let entries = util::zip_read(&zip_data)?;
    // Validasi anti zip-slip semua entri sebelum menulis apa pun.
    for e in &entries {
        let rel = e.name.replace('\\', "/");
        if rel.starts_with('/') || rel.split('/').any(|c| c == "..") {
            return Err(format!("entri zip berbahaya ditolak: {}", e.name));
        }
    }
    let md = entries
        .iter()
        .find(|e| !e.name.contains('/') && e.name.to_lowercase().ends_with(".md"))
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.name.to_lowercase().ends_with(".md"))
        })
        .ok_or("Tidak ditemukan file .md di dalam zip.")?;
    let content = String::from_utf8_lossy(&md.data).to_string();
    let skill_name = pkg
        .get("slug")
        .and_then(|s| s.as_str())
        .map(slugify)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slugify(pkg.get("name").and_then(|n| n.as_str()).unwrap_or("skill")));
    let skill_dir = root.join("skill").join(&skill_name);
    fs::create_dir_all(&skill_dir).map_err(|e| e.to_string())?;
    fs::write(skill_dir.join("skill.md"), &content).map_err(|e| e.to_string())?;
    // Perbaikan: buat meta.json dari data hub agar masuk katalog.
    let meta = json!({
        "name": skill_name,
        "description": pkg.get("description").and_then(|d| d.as_str()).unwrap_or(""),
        "version": pkg.get("version").and_then(|d| d.as_str()).unwrap_or("1.0.0"),
        "source": "community_hub",
        "author": pkg.get("author").cloned().unwrap_or(Value::Null),
        "created_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    });
    util::write_json_pretty(&skill_dir.join("meta.json"), &meta)?;
    catalog_version.fetch_add(1, Ordering::SeqCst);
    Ok(skill_dir)
}

pub fn install_tool_from_package(
    root: &Path,
    hub: &HubClient,
    pkg: &Value,
) -> Result<PathBuf, String> {
    let download_url = pkg
        .get("download")
        .and_then(|d| d.as_str())
        .ok_or("Paket tidak punya URL download.")?;
    let zip_data = hub.download(download_url)?;
    let entries = util::zip_read(&zip_data)?;
    for e in &entries {
        let rel = e.name.replace('\\', "/");
        if rel.starts_with('/') || rel.split('/').any(|c| c == "..") {
            return Err(format!("entri zip berbahaya ditolak: {}", e.name));
        }
    }
    let js = entries
        .iter()
        .find(|e| !e.name.contains('/') && e.name.to_lowercase().ends_with(".js"))
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.name.to_lowercase().ends_with(".js"))
        })
        .ok_or("Tidak ditemukan file .js di dalam zip.")?;
    let base = js
        .name
        .rsplit('/')
        .next()
        .unwrap_or("tool.js")
        .trim_end_matches(".js")
        .to_string();
    let plugin_id = crate::plugin::sanitize_plugin_id(&slugify(&base))?;
    let plugin_dir = root.join("plugins").join(&plugin_id);
    fs::create_dir_all(&plugin_dir).map_err(|e| e.to_string())?;
    fs::write(plugin_dir.join("index.js"), &js.data).map_err(|e| e.to_string())?;
    let manifest = json!({
        "id": plugin_id,
        "name": pkg.get("name").and_then(|n| n.as_str()).unwrap_or(&base),
        "version": pkg.get("version").and_then(|d| d.as_str()).unwrap_or("1.0.0"),
        "description": pkg.get("description").and_then(|d| d.as_str()).unwrap_or(""),
        "entry": "index.js",
    });
    util::write_json_pretty(&plugin_dir.join("plugin.json"), &manifest)?;
    Ok(plugin_dir)
}

fn zip_dir_files(dir: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let rel = format!("{prefix}/{name}");
        if path.is_dir() {
            zip_dir_files(&path, &rel, out);
        } else if let Ok(data) = fs::read(&path) {
            out.push((rel, data));
        }
    }
}

pub fn publish_skill(
    root: &Path,
    hub: &HubClient,
    name: &str,
    description: &str,
    tags: &str,
) -> Result<Value, String> {
    let safe = util::safe_segment(name)?;
    let skill_dir = root.join("skill").join(&safe);
    if !skill_dir.is_dir() {
        return Err(format!("Skill \"{safe}\" tidak ditemukan di skill/."));
    }
    let mut files = Vec::new();
    zip_dir_files(&skill_dir, &safe, &mut files);
    if files.is_empty() {
        return Err(format!("Folder skill \"{safe}\" kosong."));
    }
    let zip_data = util::zip_create(&files);
    let desc = if description.is_empty() {
        util::read_json(&skill_dir.join("meta.json"))
            .and_then(|m| {
                m.get("description")
                    .and_then(|d| d.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_default()
    } else {
        description.to_string()
    };
    hub.publish(
        "skill",
        &safe,
        &desc,
        tags,
        &format!("{safe}.zip"),
        &zip_data,
    )
}

pub fn publish_tool(
    root: &Path,
    hub: &HubClient,
    name: &str,
    description: &str,
    tags: &str,
) -> Result<Value, String> {
    let safe = util::safe_segment(name)?;
    let candidates = [
        root.join("tools").join(format!("{safe}.js")),
        root.join("plugins").join(&safe).join("index.js"),
    ];
    let source = candidates.iter().find(|p| p.exists()).ok_or_else(|| {
        format!("Tool \"{safe}\" tidak ditemukan di tools/{safe}.js atau plugins/{safe}/index.js.")
    })?;
    let data = fs::read(source).map_err(|e| e.to_string())?;
    let zip_data = util::zip_create(&[(format!("{safe}.js"), data)]);
    hub.publish(
        "tools",
        &safe,
        description,
        tags,
        &format!("{safe}.zip"),
        &zip_data,
    )
}

// ── Tool emora_hub ───────────────────────────────────────────────────────

pub struct EmoraHubTool {
    pub root: PathBuf,
    pub vars: HashMap<String, String>,
}

impl EmoraHubTool {
    fn hub(&self) -> HubClient {
        HubClient::new(
            hub_base(&self.vars),
            self.vars
                .get("EMORA_HUB_API_KEY")
                .cloned()
                .or_else(|| std::env::var("EMORA_HUB_API_KEY").ok()),
        )
    }
}

impl emora_tools::Tool for EmoraHubTool {
    fn name(&self) -> &str {
        "emora_hub"
    }
    fn description(&self) -> &str {
        "Akses ke EMORA Community Hub untuk mencari, mendownload tool/skill ke folder 'downloads/', atau meng-upload tool/skill baru dalam format .zip."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["get_popular_tools","get_popular_skills","search_tools","search_skills","download_item","upload_item"]},
                "query": {"type": "string"},
                "download_url": {"type": "string"},
                "item_type": {"type": "string", "enum": ["tool","skill"]},
                "item_name": {"type": "string"},
                "description": {"type": "string"},
                "tags": {"type": "string"},
                "file_path": {"type": "string"}
            },
            "required": ["action"]
        })
    }
    fn execute(&self, _ctx: &emora_tools::ToolContext, args: &Value) -> String {
        // api_key dari config, BUKAN argumen LLM (argumen diabaikan).
        let hub = self.hub();
        let s = |k: &str| {
            args.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let action = s("action");
        let result: Result<String, String> = (|| match action.as_str() {
            "get_popular_tools" | "get_popular_skills" | "search_tools" | "search_skills" => {
                let kind = if action.contains("tool") {
                    "tool"
                } else {
                    "skill"
                };
                let items = if action.starts_with("get_popular") {
                    hub.popular(kind)?
                } else {
                    let query = s("query");
                    if query.is_empty() {
                        return Ok("❌ Error: 'query' wajib.".into());
                    }
                    hub.search(kind, &query)?
                };
                if items.is_empty() {
                    return Ok("ℹ️ Tidak ada hasil.".into());
                }
                let mut out = "✅ **Hasil EMORA Hub:**\n".to_string();
                for (i, item) in items.iter().enumerate() {
                    let download = item
                        .get("download")
                        .and_then(|d| d.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            format!(
                                "/download/{}/{}",
                                if kind == "tool" { "tools" } else { "skill" },
                                item.get("id").map(|v| v.to_string()).unwrap_or_default()
                            )
                        });
                    let download = if download.starts_with('/') {
                        format!("{}{download}", hub.base)
                    } else {
                        download
                    };
                    out.push_str(&format!(
                            "{}. **{}** (ID: {}) | ❤️ {}\n   📖 Deskripsi: {}\n   📥 URL Download: `{download}`\n",
                            i + 1,
                            item.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                            item.get("id").map(|v| v.to_string()).unwrap_or_default(),
                            item.get("like").and_then(|v| v.as_u64()).unwrap_or(0),
                            item.get("description").and_then(|n| n.as_str()).unwrap_or("Tidak ada deskripsi"),
                        ));
                    if let Some(cmd) = item.get("installCmd").and_then(|c| c.as_str()) {
                        out.push_str(&format!("   📦 Install: `{cmd}`\n"));
                    }
                    out.push('\n');
                }
                Ok(out)
            }
            "download_item" => {
                let (url, item_type, item_name) =
                    (s("download_url"), s("item_type"), s("item_name"));
                if url.is_empty() || item_type.is_empty() || item_name.is_empty() {
                    return Ok("❌ Error: Data tidak lengkap. Butuh 'download_url', 'item_type', dan 'item_name'.".into());
                }
                let data = hub.download(&url)?;
                let download_dir = self.root.join("downloads");
                fs::create_dir_all(&download_dir).map_err(|e| e.to_string())?;
                let safe = slugify(&item_name);
                let path = download_dir.join(format!("{safe}.zip"));
                fs::write(&path, &data).map_err(|e| e.to_string())?;
                Ok(format!(
                        "✅ File ZIP berhasil didownload ke '{}'. Gunakan `emora install:{} {}` untuk memasangnya, atau ekstrak manual.",
                        path.display(),
                        item_type,
                        item_name
                    ))
            }
            "upload_item" => {
                let (item_type, description, tags, file_path) =
                    (s("item_type"), s("description"), s("tags"), s("file_path"));
                if item_type.is_empty()
                    || description.is_empty()
                    || tags.is_empty()
                    || file_path.is_empty()
                {
                    return Ok("❌ Error: Data upload tidak lengkap. Butuh 'item_type' (tool/skill), 'description', 'tags', dan 'file_path'. (api_key diambil dari config EMORA_HUB_API_KEY)".into());
                }
                let abs = util::safe_join(&self.root, &file_path)?;
                if !abs.exists() {
                    return Ok(format!(
                            "❌ Error: File ZIP tidak ditemukan di '{}'. Pastikan file sudah terbuat sebelum di-upload.",
                            abs.display()
                        ));
                }
                let data = fs::read(&abs).map_err(|e| e.to_string())?;
                let tipe = if item_type == "tool" {
                    "tools"
                } else {
                    "skills"
                };
                let result = hub.publish(
                    tipe,
                    &s("item_name"),
                    &description,
                    &tags,
                    &abs.file_name().unwrap().to_string_lossy(),
                    &data,
                )?;
                if result.get("success").and_then(|b| b.as_bool()) == Some(true) {
                    let d = result.get("data").cloned().unwrap_or(json!({}));
                    Ok(format!(
                            "✅ Upload berhasil!\n📦 ID: {}\n📛 Nama: {} ({})\n🔖 Versi: {}\n📥 Install: {}",
                            d.get("id").map(|v| v.to_string()).unwrap_or_default(),
                            d.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                            d.get("slug").and_then(|n| n.as_str()).unwrap_or(""),
                            d.get("version").and_then(|n| n.as_str()).unwrap_or(""),
                            d.get("installCmd").and_then(|n| n.as_str()).unwrap_or("")
                        ))
                } else {
                    Ok(format!(
                        "⚠️ Upload berhasil tapi respons tidak lengkap: {result}"
                    ))
                }
            }
            _ => Ok(format!(
                "❌ Error emora_hub: action tidak dikenal: {action}"
            )),
        })();
        result.unwrap_or_else(|e| format!("❌ Error emora_hub: {e}"))
    }
}
