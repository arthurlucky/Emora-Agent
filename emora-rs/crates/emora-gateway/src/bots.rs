//! Bot registry + bot mesh — port `core/botRegistry.js` + `tools/bot_mesh.js`.
//! File `.emora/bots.json` di root (JS relatif cwd), default bawaan
//! selalu di-merge di bawah isi file (bot default tidak bisa dihapus
//! permanen — perilaku JS dipertahankan).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use emora_engine::ChatLlm;
use emora_provider::{Message, SystemContent};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Bot {
    pub id: String,
    pub name: String,
    pub role: String,
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(rename = "createdAt", default)]
    pub created_at: String,
}

fn default_color() -> String {
    "#58a6ff".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BotGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "leaderBotId", default)]
    pub leader_bot_id: Option<String>,
    #[serde(rename = "botIds", default)]
    pub bot_ids: Vec<String>,
    #[serde(rename = "createdAt", default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct BotsFile {
    #[serde(default)]
    bots: BTreeMap<String, Bot>,
    #[serde(default)]
    groups: BTreeMap<String, BotGroup>,
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn defaults() -> BotsFile {
    let now = now_iso();
    let bot =
        |id: &str, name: &str, role: &str, color: &str, tools: &[&str], skills: &[&str]| Bot {
            id: id.into(),
            name: name.into(),
            role: role.into(),
            color: color.into(),
            tools: tools.iter().map(|s| s.to_string()).collect(),
            skills: skills.iter().map(|s| s.to_string()).collect(),
            created_at: now.clone(),
        };
    let mut bots = BTreeMap::new();
    for b in [
        bot(
            "devbot",
            "DevBot",
            "Expert Software Engineer & Developer. Fokus menulis kode bersih, refactoring, dan implementasi fitur.",
            "#58a6ff",
            &["read_file", "write_file", "patch", "bash", "verify"],
            &["code-simplification", "test-driven-development"],
        ),
        bot(
            "qabot",
            "QABot",
            "Expert QA, Code Reviewer & Security Auditor. Fokus mencari bug, celah keamanan, dan memastikan kualitas kode.",
            "#3fb950",
            &["read_file", "verify", "bash"],
            &["code-review-and-quality", "security-and-hardening"],
        ),
        bot(
            "researchbot",
            "ResearchBot",
            "Expert Researcher & Analyst. Fokus mencari informasi, dokumentasi, dan menganalisis data dari web.",
            "#a371f7",
            &["search_web", "fetch_page", "search_text", "read_file"],
            &["source-driven-development", "context-engineering"],
        ),
        bot(
            "archbot",
            "ArchBot",
            "Expert System Architect & Project Manager. Fokus merancang arsitektur, memecah tugas, dan mengoordinasikan bot lain.",
            "#d29922",
            &["project_manager", "swarm_delegate", "artifact_tool"],
            &["api-and-interface-design", "planning-and-task-breakdown"],
        ),
    ] {
        bots.insert(b.id.clone(), b);
    }
    let mut groups = BTreeMap::new();
    groups.insert(
        "engineering".to_string(),
        BotGroup {
            id: "engineering".into(),
            name: "Engineering Department".into(),
            description: "Tim engineering perusahaan: arsitek, developer, QA, dan researcher."
                .into(),
            leader_bot_id: Some("archbot".into()),
            bot_ids: vec![
                "archbot".into(),
                "devbot".into(),
                "qabot".into(),
                "researchbot".into(),
            ],
            created_at: now,
        },
    );
    BotsFile { bots, groups }
}

pub struct BotRegistry {
    path: PathBuf,
}

impl BotRegistry {
    pub fn new(root: &Path) -> Self {
        BotRegistry {
            path: root.join(".emora/bots.json"),
        }
    }

    fn load(&self) -> BotsFile {
        let mut merged = defaults();
        if let Ok(raw) = std::fs::read_to_string(&self.path) {
            if let Ok(file) = serde_json::from_str::<BotsFile>(&raw) {
                for (id, bot) in file.bots {
                    merged.bots.insert(id, bot);
                }
                for (id, group) in file.groups {
                    merged.groups.insert(id, group);
                }
            }
        }
        merged
    }

    fn save(&self, data: &BotsFile) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let raw = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, raw).map_err(|e| e.to_string())
    }

    pub fn list_bots(&self) -> Vec<Bot> {
        self.load().bots.into_values().collect()
    }

    pub fn list_groups(&self) -> Vec<BotGroup> {
        self.load().groups.into_values().collect()
    }

    fn key(raw: &str) -> String {
        raw.to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect()
    }

    pub fn get_bot(&self, id_or_name: &str) -> Option<Bot> {
        let data = self.load();
        let key = Self::key(id_or_name);
        if let Some(b) = data.bots.get(&key) {
            return Some(b.clone());
        }
        data.bots
            .values()
            .find(|b| b.name.to_lowercase() == key)
            .cloned()
    }

    pub fn register_bot(
        &self,
        name: &str,
        role: &str,
        color: &str,
        tools: Vec<String>,
        skills: Vec<String>,
    ) -> Result<Bot, String> {
        if name.trim().is_empty() || role.trim().is_empty() {
            return Err("Nama dan Peran bot wajib diisi.".into());
        }
        let mut data = self.load();
        let id = Self::key(name.trim());
        let bot = Bot {
            id: id.clone(),
            name: name.trim().to_string(),
            role: role.trim().to_string(),
            color: if color.trim().is_empty() {
                default_color()
            } else {
                color.trim().to_string()
            },
            tools,
            skills,
            created_at: now_iso(),
        };
        data.bots.insert(id, bot.clone());
        self.save(&data)?;
        Ok(bot)
    }

    pub fn remove_bot(&self, id_or_name: &str) -> Result<(), String> {
        let mut data = self.load();
        let bot = self
            .get_bot(id_or_name)
            .ok_or_else(|| format!("Bot \"{id_or_name}\" tidak ditemukan."))?;
        data.bots.remove(&bot.id);
        for group in data.groups.values_mut() {
            group.bot_ids.retain(|b| b != &bot.id);
        }
        self.save(&data)
    }

    pub fn create_group(
        &self,
        name: &str,
        description: &str,
        leader_bot_id: Option<String>,
        bot_ids: Vec<String>,
    ) -> Result<BotGroup, String> {
        if name.trim().is_empty() {
            return Err("Nama grup bot wajib diisi.".into());
        }
        let mut data = self.load();
        let id = Self::key(name.trim());
        let mut dedup: Vec<String> = Vec::new();
        for b in bot_ids {
            if !dedup.contains(&b) {
                dedup.push(b);
            }
        }
        let group = BotGroup {
            id: id.clone(),
            name: name.trim().to_string(),
            description: description.to_string(),
            leader_bot_id: leader_bot_id.or_else(|| dedup.first().cloned()),
            bot_ids: dedup,
            created_at: now_iso(),
        };
        data.groups.insert(id, group.clone());
        self.save(&data)?;
        Ok(group)
    }
}

/// `bot_mesh` action handler (tools/bot_mesh.js). `llm` untuk delegate.
pub async fn bot_mesh_action(
    registry: &BotRegistry,
    llm: Option<Arc<dyn ChatLlm>>,
    args: &Value,
) -> String {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("");
    match action {
        "list_bots" => {
            let mut out = "🤖 **DAFTAR BOT PERUSAHAAN & PECAHAN AGENT:**\n\n".to_string();
            for b in registry.list_bots() {
                out += &format!("• **{}** (ID: `{}` | Warna: {})\n", b.name, b.id, b.color);
                out += &format!("  Peran: {}\n", b.role);
                out += &format!(
                    "  Tools: {}\n\n",
                    if b.tools.is_empty() {
                        "(semua tool)".to_string()
                    } else {
                        b.tools.join(", ")
                    }
                );
            }
            let groups = registry.list_groups();
            if !groups.is_empty() {
                out += "🏢 **GRUP / DEPARTEMEN BOT:**\n";
                for g in &groups {
                    out += &format!(
                        "• **{}** (Leader: `{}` | Anggota: {})\n",
                        g.name,
                        g.leader_bot_id.as_deref().unwrap_or("-"),
                        g.bot_ids.join(", ")
                    );
                    out += &format!("  Deskripsi: {}\n", g.description);
                }
            }
            out
        }
        "create_bot" => {
            let (name, role) = (s("name"), s("role"));
            if name.is_empty() || role.is_empty() {
                return "❌ Parameter name dan role wajib diisi untuk membuat bot baru.".into();
            }
            let tools = args
                .get("tools")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            match registry.register_bot(name, role, s("color"), tools, vec![]) {
                Ok(b) => format!(
                    "✅ Bot baru berhasil didaftarkan:\n• Nama: **{}** (ID: `{}`)\n• Warna: {}\n• Peran: {}",
                    b.name, b.id, b.color, b.role
                ),
                Err(e) => format!("❌ Gagal memproses Bot Mesh: {e}"),
            }
        }
        "create_group" => {
            let group_name = s("group_name");
            if group_name.is_empty() {
                return "❌ Parameter group_name wajib diisi.".into();
            }
            let all: Vec<String> = registry.list_bots().iter().map(|b| b.id.clone()).collect();
            let desc = if s("role").is_empty() {
                "Grup Kolaborasi Bot"
            } else {
                s("role")
            };
            match registry.create_group(group_name, desc, None, all) {
                Ok(g) => format!(
                    "🏢 Grup Bot **{}** berhasil dibuat dengan {} anggota bot.",
                    g.name,
                    g.bot_ids.len()
                ),
                Err(e) => format!("❌ Gagal memproses Bot Mesh: {e}"),
            }
        }
        "delegate_task" => {
            let (bot_id, task) = (s("bot_id"), s("task"));
            if bot_id.is_empty() || task.is_empty() {
                return "❌ Parameter bot_id dan task wajib diisi untuk mendelegasikan tugas.".into();
            }
            let target = match registry.get_bot(bot_id) {
                Some(b) => b,
                None => match registry.register_bot(
                    bot_id,
                    &format!("Specialist agent for {bot_id}"),
                    "#58a6ff",
                    vec![],
                    vec![],
                ) {
                    Ok(b) => b,
                    Err(e) => return format!("❌ Gagal memproses Bot Mesh: {e}"),
                },
            };
            let Some(llm) = llm else {
                return "❌ Gagal memproses Bot Mesh: LLM tidak tersedia.".into();
            };
            let system = format!(
                "Kamu adalah {}, pecahan agent spesialis dengan peran:\n\"{}\"\n\nSelesaikan tugas yang diberikan pengguna atau bot lain dengan profesional, ringkas, akurat, dan sesuai peranmu.\nFormat jawabanmu dengan diawali tag badge nama bot: [🤖 {}]",
                target.name, target.role, target.name
            );
            let messages = vec![
                Message::System(SystemContent::Text(system)),
                Message::Human(task.to_string()),
            ];
            match llm.invoke(&messages, &[]).await {
                Ok(ai) => format!(
                    "───────────────\n🤖 **HASIL DELEGASI BOT [{}]** (Peran: {})\n───────────────\n\n{}\n",
                    target.name, target.role, ai.content
                ),
                Err(e) => format!("❌ Gagal memproses Bot Mesh: {}", e.message),
            }
        }
        _ => "❌ Action tidak dikenal. Pilihan: list_bots | create_bot | create_group | delegate_task".into(),
    }
}

pub fn bot_mesh_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": ["list_bots", "create_bot", "create_group", "delegate_task"], "description": "Tindakan bot mesh yang mau dijalankan."},
            "bot_id": {"type": "string", "description": "ID atau nama bot target untuk delegate_task (mis. devbot, qabot, researchbot)."},
            "group_name": {"type": "string", "description": "Nama grup/departemen bot yang mau dibuat untuk create_group."},
            "task": {"type": "string", "description": "Deskripsi tugas yang mau didelegasikan ke bot target."},
            "name": {"type": "string", "description": "Nama bot baru untuk create_bot."},
            "role": {"type": "string", "description": "Peran / system prompt spesialis untuk bot baru."},
            "color": {"type": "string", "description": "Kode warna hex untuk bot baru (mis. #58a6ff, #3fb950, #f85149)."},
            "tools": {"type": "array", "items": {"type": "string"}, "description": "Daftar tools yang diizinkan untuk bot baru."}
        },
        "required": ["action"]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_defaults_and_crud() {
        let dir = std::env::temp_dir().join(format!("emora-gw-bots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let reg = BotRegistry::new(&dir);
        assert_eq!(reg.list_bots().len(), 4);
        assert_eq!(reg.list_groups().len(), 1);
        assert_eq!(reg.get_bot("DevBot").unwrap().id, "devbot");
        let b = reg
            .register_bot("SecurityBot", "Auditor", "#f85149", vec![], vec![])
            .unwrap();
        assert_eq!(b.id, "securitybot");
        assert_eq!(reg.list_bots().len(), 5);
        reg.remove_bot("securitybot").unwrap();
        assert_eq!(reg.list_bots().len(), 4);
        // Default tidak bisa dihapus permanen (JS).
        reg.remove_bot("devbot").unwrap();
        assert!(reg.get_bot("devbot").is_some());
        assert!(reg.register_bot("", "x", "", vec![], vec![]).is_err());
    }
}
