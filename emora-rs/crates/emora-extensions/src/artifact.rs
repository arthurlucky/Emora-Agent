//! Artifacts — port `core/artifactManager.js` + `tools/artifact_tool.js`.
//! Storage `workspace_dir/.emora_artifacts/<sessionId>/<id>.json`
//! (padanan HOME/bounded JS), sesi dari ToolContext.session_id
//! (perbaikan bug global JS), sanitasi session/id.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::util;

pub const ARTIFACT_TYPES: &[&str] = &[
    "markdown",
    "html",
    "json",
    "mermaid",
    "svg",
    "source_code",
    "sql",
    "documentation",
    "report",
    "config",
];

fn sanitize_id(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!("Id/sesi artifact tidak valid: {raw:?}"));
    }
    Ok(s.to_string())
}

pub struct ArtifactStore {
    pub base: PathBuf,
}

impl ArtifactStore {
    pub fn new(workspace_dir: &Path) -> Self {
        ArtifactStore {
            base: workspace_dir.join(".emora_artifacts"),
        }
    }

    fn session_dir(&self, session_id: &str) -> Result<PathBuf, String> {
        let session = sanitize_id(if session_id.is_empty() {
            "global"
        } else {
            session_id
        })?;
        let dir = self.base.join(session);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    fn path(&self, session_id: &str, id: &str) -> Result<PathBuf, String> {
        Ok(self
            .session_dir(session_id)?
            .join(format!("{}.json", sanitize_id(id)?)))
    }

    pub fn create(
        &self,
        session_id: &str,
        name: &str,
        kind: &str,
        content: &str,
        metadata: Value,
    ) -> Result<Value, String> {
        let id = format!(
            "ART-{}",
            util::hex_encode(&util::random_bytes(3)).to_uppercase()
        );
        let now = chrono::Utc::now().timestamp_millis();
        let artifact = json!({
            "id": id,
            "name": name,
            "type": if kind.is_empty() { "markdown" } else { kind }.to_lowercase(),
            "version": 1,
            "content": content,
            "metadata": metadata,
            "createdAt": now,
            "updatedAt": now,
            "history": [{"version": 1, "content": content, "summary": "Inisialisasi awal artifact", "createdAt": now}],
        });
        let path = self.path(session_id, &id)?;
        fs::write(&path, serde_json::to_string_pretty(&artifact).unwrap())
            .map_err(|e| e.to_string())?;
        Ok(artifact)
    }

    pub fn get(&self, session_id: &str, id: &str) -> Result<Value, String> {
        let path = self.path(session_id, id)?;
        util::read_json(&path)
            .ok_or_else(|| format!("Artifact \"{id}\" tidak ditemukan di sesi ini."))
    }

    pub fn list(&self, session_id: &str) -> Result<Vec<Value>, String> {
        let dir = self.session_dir(session_id)?;
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let path = e.path();
                if path.extension().map(|x| x == "json").unwrap_or(false) {
                    if let Some(a) = util::read_json(&path) {
                        out.push(json!({
                            "id": a.get("id"),
                            "name": a.get("name"),
                            "type": a.get("type"),
                            "version": a.get("version"),
                            "updatedAt": a.get("updatedAt"),
                        }));
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.get("updatedAt")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .cmp(&a.get("updatedAt").and_then(|v| v.as_i64()).unwrap_or(0))
        });
        Ok(out)
    }

    pub fn update(
        &self,
        session_id: &str,
        id: &str,
        new_content: &str,
        summary: &str,
    ) -> Result<Value, String> {
        let mut artifact = self.get(session_id, id)?;
        let now = chrono::Utc::now().timestamp_millis();
        let version = artifact
            .get("version")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            + 1;
        artifact["version"] = json!(version);
        artifact["content"] = json!(new_content);
        artifact["updatedAt"] = json!(now);
        if let Some(history) = artifact.get_mut("history").and_then(|h| h.as_array_mut()) {
            history.push(json!({
                "version": version,
                "content": new_content,
                "summary": if summary.is_empty() { "Update konten" } else { summary },
                "createdAt": now,
            }));
        }
        let path = self.path(session_id, id)?;
        fs::write(&path, serde_json::to_string_pretty(&artifact).unwrap())
            .map_err(|e| e.to_string())?;
        Ok(artifact)
    }

    pub fn delete(&self, session_id: &str, id: &str) -> Result<bool, String> {
        let path = self.path(session_id, id)?;
        if !path.exists() {
            return Err(format!("Artifact \"{id}\" tidak ditemukan di sesi ini."));
        }
        fs::remove_file(&path).map_err(|e| e.to_string())?;
        Ok(true)
    }

    pub fn history(&self, session_id: &str, id: &str) -> Result<Value, String> {
        Ok(self
            .get(session_id, id)?
            .get("history")
            .cloned()
            .unwrap_or_else(|| json!([])))
    }
}

pub struct ArtifactTool;

impl emora_tools::Tool for ArtifactTool {
    fn name(&self) -> &str {
        "artifact"
    }
    fn description(&self) -> &str {
        "Buat, lihat, ubah, atau hapus Artifact — dokumen/kode/konfigurasi terstruktur yang disimpan persisten (punya versioning), cocok untuk output yang akan dipakai/diedit ulang nanti (laporan, kode, config, diagram mermaid, dst), bukan untuk jawaban singkat biasa."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["create","list","get","update","delete","history"]},
                "id": {"type": "string"},
                "name": {"type": "string"},
                "type": {"type": "string", "enum": ARTIFACT_TYPES},
                "content": {"type": "string"},
                "summary": {"type": "string"}
            },
            "required": ["action"]
        })
    }
    fn execute(&self, ctx: &emora_tools::ToolContext, args: &Value) -> String {
        let store = ArtifactStore::new(&ctx.workspace_dir);
        let session = ctx.session_id.as_str();
        let s = |k: &str| {
            args.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let action = s("action");
        let result: Result<String, String> = (|| match action.as_str() {
            "create" => {
                let name = s("name");
                if name.is_empty() || args.get("content").is_none() {
                    return Ok(
                        "❌ 'name' dan 'content' wajib diisi untuk membuat artifact.".into(),
                    );
                }
                let a = store.create(session, &name, &s("type"), &s("content"), json!({}))?;
                Ok(format!(
                    "✅ Artifact dibuat.\nID: {}\nNama: {}\nTipe: {}\nVersi: {}",
                    a["id"].as_str().unwrap_or(""),
                    a["name"].as_str().unwrap_or(""),
                    a["type"].as_str().unwrap_or(""),
                    a["version"]
                ))
            }
            "list" => {
                let list = store.list(session)?;
                if list.is_empty() {
                    return Ok("📭 Belum ada artifact.".into());
                }
                Ok(list
                    .iter()
                    .map(|a| {
                        format!(
                            "• [{}] {} ({}, v{})",
                            a["id"].as_str().unwrap_or(""),
                            a["name"].as_str().unwrap_or(""),
                            a["type"].as_str().unwrap_or(""),
                            a["version"]
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "get" => {
                let id = s("id");
                if id.is_empty() {
                    return Ok("❌ 'id' wajib diisi.".into());
                }
                let a = store.get(session, &id)?;
                Ok(format!(
                    "📄 {} ({}, v{})\n\n{}",
                    a["name"].as_str().unwrap_or(""),
                    a["type"].as_str().unwrap_or(""),
                    a["version"],
                    a["content"].as_str().unwrap_or("")
                ))
            }
            "update" => {
                let id = s("id");
                if id.is_empty() || args.get("content").is_none() {
                    return Ok("❌ 'id' dan 'content' wajib diisi untuk update.".into());
                }
                let a = store.update(session, &id, &s("content"), &s("summary"))?;
                Ok(format!("✅ Artifact diperbarui ke v{}.", a["version"]))
            }
            "delete" => {
                let id = s("id");
                if id.is_empty() {
                    return Ok("❌ 'id' wajib diisi.".into());
                }
                store.delete(session, &id)?;
                Ok(format!("✅ Artifact {id} dihapus."))
            }
            "history" => {
                let id = s("id");
                if id.is_empty() {
                    return Ok("❌ 'id' wajib diisi.".into());
                }
                let history = store.history(session, &id)?;
                let items = history.as_array().cloned().unwrap_or_default();
                Ok(items
                    .iter()
                    .map(|h| {
                        let ts = h.get("createdAt").and_then(|v| v.as_i64()).unwrap_or(0);
                        let dt = chrono::DateTime::from_timestamp_millis(ts)
                            .map(|d| d.format("%d/%m/%Y %H:%M:%S").to_string())
                            .unwrap_or_default();
                        format!(
                            "v{} — {} ({dt})",
                            h["version"],
                            h["summary"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            _ => Ok(format!("❌ Action \"{action}\" tidak dikenal.")),
        })();
        result.unwrap_or_else(|e| format!("❌ Error: {e}"))
    }
}
