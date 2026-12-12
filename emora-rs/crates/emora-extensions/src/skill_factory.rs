//! Tool skill_factory + read_skill — port `tools/skill_factory.js`
//! dan `tools/skill_reader.js`. Basis path root_dir (JS cwd);
//! projects di workspace_dir/.emora_projects.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::library;
use crate::pattern;
use crate::skill;
use crate::util;

pub fn to_safe_name(name: &str) -> String {
    name.to_lowercase()
        .trim()
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

fn read_skill_md(dir: &Path) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().to_lowercase() == "skill.md" && e.path().is_file() {
            return fs::read_to_string(e.path()).ok();
        }
    }
    None
}

fn projects_dir(workspace: &Path) -> PathBuf {
    workspace.join(".emora_projects")
}

fn read_project(workspace: &Path, name: &str) -> Option<Value> {
    let safe = util::safe_segment(name).ok()?;
    util::read_json(&projects_dir(workspace).join(format!("{safe}.json")))
}

fn write_project(workspace: &Path, name: &str, data: &Value) -> Result<(), String> {
    let safe = util::safe_segment(name)?;
    util::write_json_pretty(&projects_dir(workspace).join(format!("{safe}.json")), data)
}

fn summarize_project(data: &Value) -> Value {
    let tasks = data.get("tasks").and_then(|t| t.as_array());
    let total = tasks.map(|t| t.len()).unwrap_or(0);
    let done = tasks
        .map(|t| {
            t.iter()
                .filter(|x| x.get("status").and_then(|s| s.as_str()) == Some("DONE"))
                .count()
        })
        .unwrap_or(0);
    let skill_generated = data
        .get("skill_generated")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let skipped = data
        .get("skill_skipped")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    json!({
        "project_name": data.get("project_name"),
        "total_tasks": total,
        "completed_tasks": done,
        "is_complete": total > 0 && done == total,
        "skill_generated": skill_generated,
        "skill_name": data.get("skill_name").cloned().unwrap_or(Value::Null),
        "skipped": skipped,
        "skip_reason": data.get("skill_skip_reason").cloned().unwrap_or(Value::Null),
        "ready_for_evaluation": total > 0 && done == total && !skill_generated && !skipped,
    })
}

fn guess_categories(description: &str) -> Vec<&'static str> {
    let desc = description.to_lowercase();
    let map: &[(&str, &str)] = &[
        ("design", r"ui|ux|design|frontend|css|visual|dashboard"),
        ("devops", r"deploy|server|docker|nginx|backup|monitor|log"),
        ("github", r"git|commit|pr|pull request|github"),
        ("note-taking", r"obsidian|catatan|note|knowledge"),
        ("productivity", r"organize|file|rapikan|automasi|workflow"),
        ("research", r"research|cari|analisis|web|scrape"),
    ];
    map.iter()
        .filter(|(_, re)| {
            regex::Regex::new(re)
                .map(|r| r.is_match(&desc))
                .unwrap_or(false)
        })
        .map(|(c, _)| *c)
        .take(2)
        .collect()
}

/// Buat skill (dipakai tool + /learn + community install).
pub fn create_skill_files(
    root: &Path,
    skill_name: &str,
    description: &str,
    content: &str,
    script: Option<&str>,
    pattern_key: Option<&str>,
    catalog_version: &Arc<AtomicU64>,
) -> Result<Value, String> {
    if skill_name.chars().count() > 64 {
        return Err("skill_name >64 chars. Gunakan nama pendek.".into());
    }
    if content.len() > 50 * 1024 {
        return Err("skill_content >50KB. Ringkas dulu.".into());
    }
    if description.chars().count() > 500 {
        return Err("skill_description >500 chars. Satu kalimat saja.".into());
    }
    if script.map(|s| s.len()).unwrap_or(0) > 20 * 1024 {
        return Err("skill_script >20KB ditolak. Simpan sebagai file terpisah.".into());
    }
    let safe_name = to_safe_name(skill_name);
    if safe_name.is_empty() || safe_name.chars().count() > 64 {
        return Err("skill_name tidak valid. Gunakan huruf kecil/angka/_/- saja.".into());
    }
    let skill_dir = root.join("skill").join(&safe_name);
    fs::create_dir_all(&skill_dir).map_err(|e| e.to_string())?;
    let (_, body) = skill::parse_frontmatter(content);
    let body = if content.starts_with("---") {
        body
    } else {
        content.to_string()
    };
    let cats = guess_categories(description);
    let desc = if description.is_empty() {
        "(no description)"
    } else {
        description
    };
    let final_content = format!(
        "---\nname: {safe_name}\ndescription: {desc}\n{}---\n\n{}\n",
        if cats.is_empty() {
            String::new()
        } else {
            format!("categories: {}\n", cats.join(", "))
        },
        body.trim_start()
    );
    fs::write(skill_dir.join("skill.md"), final_content).map_err(|e| e.to_string())?;
    if let Some(script) = script.filter(|s| !s.is_empty()) {
        let script_path = skill_dir.join("run.sh.disabled");
        fs::write(&script_path, script).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o644));
        }
    }
    let meta = json!({
        "name": safe_name,
        "description": desc,
        "source_pattern": pattern_key,
        "source_project": Value::Null,
        "created_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "has_script": script.map(|s| !s.is_empty()).unwrap_or(false),
        "version": "1.0.0",
    });
    util::write_json_pretty(&skill_dir.join("meta.json"), &meta)?;
    if let Some(key) = pattern_key.filter(|k| !k.is_empty()) {
        pattern::mark_skill_created(root, key, &safe_name);
    }
    // Append ke index skill/SKILL.md bila ada.
    let index_path = root.join("skill/SKILL.md");
    if let Ok(mut index) = fs::read_to_string(&index_path) {
        if !index.contains(&safe_name) {
            index.push_str(&format!(
                "\n- **{safe_name}**: {}",
                if description.is_empty() {
                    "Auto-generated skill"
                } else {
                    description
                }
            ));
            let _ = fs::write(&index_path, index);
        }
    }
    catalog_version.fetch_add(1, Ordering::SeqCst);
    Ok(json!({
        "success": true,
        "message": format!("✅ Skill '{safe_name}' berhasil dibuat!{}", if script.map(|s| !s.is_empty()).unwrap_or(false) { " Script tersimpan sebagai run.sh.disabled (non-executable) — review manual sebelum diaktifkan." } else { "" }),
        "path": skill_dir.to_string_lossy(),
        "files": if script.map(|s| !s.is_empty()).unwrap_or(false) { json!(["skill.md", "run.sh.disabled", "meta.json"]) } else { json!(["skill.md", "meta.json"]) },
        "pattern_linked": pattern_key.map(|k| !k.is_empty()).unwrap_or(false),
    }))
}

pub struct SkillFactoryTool {
    pub root: PathBuf,
    pub vars: HashMap<String, String>,
    pub catalog_version: Arc<AtomicU64>,
}

impl emora_tools::Tool for SkillFactoryTool {
    fn name(&self) -> &str {
        "skill_factory"
    }
    fn description(&self) -> &str {
        "Mengelola Skill Factory EMORA: lihat pola tool yang terdeteksi, evaluasi hasil project yang sudah selesai dari project_manager, buat skill otomatis dari pola atau dari project yang hasilnya bagus, dan kelola skill yang sudah ada — list_skills & read_skill mencakup skill/command bawaan MAUPUN yang datang dari plugin (format standar Claude Code/Hermes Agent). Actions: list_patterns, list_projects, read_project, skip_project, create_skill, list_skills, read_skill, delete_pattern, reset_pattern."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list_patterns","list_projects","read_project","skip_project","create_skill","list_skills","read_skill","delete_pattern","reset_pattern"]},
                "pattern_key": {"type": "string"},
                "source_project": {"type": "string"},
                "skill_name": {"type": "string"},
                "skill_description": {"type": "string"},
                "skill_content": {"type": "string"},
                "skill_script": {"type": "string"},
                "skill_name_target": {"type": "string"},
                "project_name": {"type": "string"},
                "skip_reason": {"type": "string"}
            },
            "required": ["action"]
        })
    }
    fn execute(&self, ctx: &emora_tools::ToolContext, args: &Value) -> String {
        let _ = fs::create_dir_all(self.root.join("skill"));
        let _ = fs::create_dir_all(self.root.join("skill_factory"));
        self.run(ctx, args).to_string()
    }
}

impl SkillFactoryTool {
    fn run(&self, ctx: &emora_tools::ToolContext, args: &Value) -> Value {
        let s = |k: &str| {
            args.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let action = s("action");
        match action.as_str() {
            "list_patterns" => {
                let patterns = pattern::get_patterns(&self.root);
                let obj = patterns.as_object().cloned().unwrap_or_default();
                if obj.is_empty() {
                    return json!({
                        "success": true,
                        "message": "Belum ada pola terdeteksi. Pola akan muncul setelah rangkaian tool yang sama digunakan berulang kali.",
                        "patterns": [],
                    });
                }
                let mut list: Vec<Value> = obj
                    .iter()
                    .map(|(key, p)| {
                        let count = p.get("count").and_then(|c| c.as_u64()).unwrap_or(0);
                        let progress = count.min(pattern::SKILL_THRESHOLD) as usize;
                        let bar = format!(
                            "{}{} {count}/{}",
                            "█".repeat(progress),
                            "░".repeat(pattern::SKILL_THRESHOLD as usize - progress),
                            pattern::SKILL_THRESHOLD
                        );
                        let skill_created = p
                            .get("skill_created")
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false);
                        json!({
                            "key": key,
                            "sequence": p.get("sequence"),
                            "count": count,
                            "threshold": pattern::SKILL_THRESHOLD,
                            "progress_bar": bar,
                            "sessions_count": p.get("sessions").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0),
                            "skill_created": skill_created,
                            "skill_name": p.get("skill_name").cloned().unwrap_or(Value::Null),
                            "ready_for_skill": count >= pattern::SKILL_THRESHOLD && !skill_created,
                            "last_seen": p.get("last_seen").and_then(|v| v.as_i64()).map(|ts| {
                                chrono::DateTime::from_timestamp_millis(ts)
                                    .map(|d| d.format("%d/%m/%Y %H:%M:%S").to_string())
                                    .unwrap_or_default()
                            }),
                        })
                    })
                    .collect();
                list.sort_by(|a, b| {
                    let ra = a["ready_for_skill"].as_bool().unwrap_or(false);
                    let rb = b["ready_for_skill"].as_bool().unwrap_or(false);
                    rb.cmp(&ra).then_with(|| {
                        b["count"]
                            .as_u64()
                            .unwrap_or(0)
                            .cmp(&a["count"].as_u64().unwrap_or(0))
                    })
                });
                json!({"success": true, "patterns": list})
            }
            "list_projects" => {
                let dir = projects_dir(&ctx.workspace_dir);
                let files: Vec<PathBuf> = fs::read_dir(&dir)
                    .map(|rd| {
                        rd.flatten()
                            .map(|e| e.path())
                            .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
                            .collect()
                    })
                    .unwrap_or_default();
                if files.is_empty() {
                    return json!({
                        "success": true,
                        "message": "Belum ada project tersimpan dari project_manager.",
                        "projects": [],
                    });
                }
                let mut projects: Vec<Value> = files
                    .iter()
                    .filter_map(|f| util::read_json(f))
                    .map(|d| summarize_project(&d))
                    .collect();
                projects.sort_by(|a, b| {
                    let ra = a["ready_for_evaluation"].as_bool().unwrap_or(false);
                    let rb = b["ready_for_evaluation"].as_bool().unwrap_or(false);
                    rb.cmp(&ra).then_with(|| {
                        b["completed_tasks"]
                            .as_u64()
                            .unwrap_or(0)
                            .cmp(&a["completed_tasks"].as_u64().unwrap_or(0))
                    })
                });
                json!({"success": true, "projects": projects})
            }
            "read_project" => {
                let name = s("project_name");
                if name.is_empty() {
                    return json!({"success": false, "error": "project_name wajib diisi"});
                }
                match read_project(&ctx.workspace_dir, &name) {
                    None => {
                        json!({"success": false, "error": format!("Project '{name}' tidak ditemukan")})
                    }
                    Some(data) => {
                        let mut out = summarize_project(&data);
                        out["success"] = json!(true);
                        out["tasks"] = data.get("tasks").cloned().unwrap_or(json!([]));
                        out
                    }
                }
            }
            "skip_project" => {
                let name = s("project_name");
                if name.is_empty() {
                    return json!({"success": false, "error": "project_name wajib diisi"});
                }
                match read_project(&ctx.workspace_dir, &name) {
                    None => {
                        json!({"success": false, "error": format!("Project '{name}' tidak ditemukan")})
                    }
                    Some(mut data) => {
                        data["skill_skipped"] = json!(true);
                        let reason = s("skip_reason");
                        data["skill_skip_reason"] = json!(if reason.is_empty() {
                            "Tidak dijelaskan"
                        } else {
                            &reason
                        });
                        match write_project(&ctx.workspace_dir, &name, &data) {
                            Ok(()) => json!({
                                "success": true,
                                "message": format!("Project '{name}' ditandai dilewati (tidak dijadikan skill)."),
                            }),
                            Err(e) => json!({"success": false, "error": e}),
                        }
                    }
                }
            }
            "create_skill" => {
                let name = s("skill_name");
                let content = s("skill_content");
                if name.is_empty() || content.is_empty() {
                    return json!({"success": false, "error": "skill_name dan skill_content wajib diisi. Contoh: skill_name='web_research', skill_content='# ...'"});
                }
                let script = s("skill_script");
                let pattern_key = s("pattern_key");
                match create_skill_files(
                    &self.root,
                    &name,
                    &s("skill_description"),
                    &content,
                    if script.is_empty() {
                        None
                    } else {
                        Some(&script)
                    },
                    if pattern_key.is_empty() {
                        None
                    } else {
                        Some(&pattern_key)
                    },
                    &self.catalog_version,
                ) {
                    Ok(mut out) => {
                        let source_project = s("source_project");
                        let mut project_linked = false;
                        if !source_project.is_empty() {
                            if let Some(mut data) =
                                read_project(&ctx.workspace_dir, &source_project)
                            {
                                data["skill_generated"] = json!(true);
                                data["skill_name"] = json!(to_safe_name(&name));
                                project_linked =
                                    write_project(&ctx.workspace_dir, &source_project, &data)
                                        .is_ok();
                            }
                        }
                        out["project_linked"] = json!(project_linked);
                        // meta source_project
                        let meta_path = self
                            .root
                            .join("skill")
                            .join(to_safe_name(&name))
                            .join("meta.json");
                        if let Some(mut meta) = util::read_json(&meta_path) {
                            meta["source_project"] = if source_project.is_empty() {
                                Value::Null
                            } else {
                                json!(source_project)
                            };
                            let _ = util::write_json_pretty(&meta_path, &meta);
                        }
                        out
                    }
                    Err(e) => json!({"success": false, "error": e}),
                }
            }
            "list_skills" => {
                let mut skills: Vec<Value> = Vec::new();
                for base in [self.root.join("skill"), self.root.join("skills")] {
                    let Ok(entries) = fs::read_dir(&base) else {
                        continue;
                    };
                    let mut dirs: Vec<PathBuf> = entries
                        .flatten()
                        .filter(|e| e.path().is_dir())
                        .map(|e| e.path())
                        .collect();
                    dirs.sort();
                    for dir in dirs {
                        let name = dir.file_name().unwrap().to_string_lossy().to_string();
                        if name.ends_with(".disabled") {
                            continue;
                        }
                        if skills.iter().any(|x| x["name"].as_str() == Some(&name)) {
                            continue;
                        }
                        let meta =
                            util::read_json(&dir.join("meta.json")).unwrap_or_else(|| json!({}));
                        let content = read_skill_md(&dir);
                        let first_line = content
                            .as_deref()
                            .and_then(|c| c.lines().find(|l| !l.trim().is_empty()))
                            .map(|l| l.trim().trim_start_matches('#').trim().to_string())
                            .unwrap_or_else(|| name.clone());
                        skills.push(json!({
                            "name": name,
                            "description": meta.get("description").and_then(|d| d.as_str()).unwrap_or(&first_line),
                            "version": meta.get("version").and_then(|d| d.as_str()).unwrap_or("?"),
                            "has_script": meta.get("has_script").and_then(|b| b.as_bool()).unwrap_or(false),
                            "source_pattern": meta.get("source_pattern").cloned().unwrap_or(Value::Null),
                            "created_at": meta.get("created_at").cloned().unwrap_or(Value::Null),
                            "source": "builtin",
                        }));
                    }
                }
                for p in skill::list_all(&self.root) {
                    if p.source == "builtin" {
                        continue;
                    }
                    skills.push(json!({
                        "name": p.slash_name,
                        "description": p.description.unwrap_or_else(|| "(tanpa deskripsi)".into()),
                        "version": "?",
                        "has_script": false,
                        "source_pattern": Value::Null,
                        "created_at": Value::Null,
                        "source": p.source,
                        "kind": if p.kind == skill::SkillKind::Command { "command" } else { "skill" },
                    }));
                }
                json!({"success": true, "total": skills.len(), "skills": skills})
            }
            "read_skill" => {
                let target = s("skill_name_target");
                if target.is_empty() {
                    return json!({"success": false, "error": "skill_name_target wajib diisi"});
                }
                let safe_name = to_safe_name(&target);
                for base in [self.root.join("skill"), self.root.join("skills")] {
                    let dir = base.join(&safe_name);
                    if let Some(content) = read_skill_md(&dir) {
                        let script = fs::read_to_string(dir.join("run.sh")).ok();
                        let lib = library::resolve_knowledge_root(&self.root, &self.vars);
                        let (connected, kn_content, files) =
                            library::read_connected_knowledge(&self.root, &lib, &safe_name, 24_000);
                        let mut out = json!({
                            "success": true,
                            "skill_name": safe_name,
                            "content": content,
                            "script": script,
                        });
                        if connected && !kn_content.is_empty() {
                            out["connected_knowledge"] =
                                json!({"files": files, "content": kn_content});
                        } else if connected {
                            out["connected_knowledge"] = json!({
                                "missing": files,
                                "hint": "Path knowledge tidak ditemukan di library — cek `emora kl install` atau knowledge_library action:write.",
                            });
                        }
                        return out;
                    }
                }
                let candidates = skill::resolve_candidates(&self.root, &target);
                if candidates.len() > 1 {
                    return json!({
                        "success": false,
                        "error": format!(
                            "Nama \"{target}\" ada di lebih dari satu plugin. Panggil ulang read_skill dengan skill_name_target dalam bentuk \"plugin:nama\", pilih salah satu: {}",
                            candidates.iter().map(|c| c.slash_name.clone()).collect::<Vec<_>>().join(", ")
                        ),
                    });
                }
                if let Some(entry) = candidates.first() {
                    match skill::read_content(entry, "") {
                        Ok((content, _)) => {
                            return json!({
                                "success": true,
                                "skill_name": entry.slash_name,
                                "source": entry.source,
                                "content": content,
                                "script": Value::Null,
                            })
                        }
                        Err(e) => return json!({"success": false, "error": e}),
                    }
                }
                json!({
                    "success": false,
                    "error": format!("Skill '{safe_name}' tidak ditemukan (dicek di skill bawaan maupun skill/command plugin)"),
                })
            }
            "delete_pattern" => {
                let key = s("pattern_key");
                if key.is_empty() {
                    return json!({"success": false, "error": "pattern_key wajib diisi"});
                }
                pattern::delete_pattern(&self.root, &key);
                json!({"success": true, "message": format!("Pola '{key}' dihapus dari tracker")})
            }
            "reset_pattern" => {
                let key = s("pattern_key");
                if key.is_empty() {
                    return json!({"success": false, "error": "pattern_key wajib diisi"});
                }
                pattern::reset_pattern(&self.root, &key);
                json!({"success": true, "message": format!("Counter pola '{key}' direset ke 0")})
            }
            _ => json!({"success": false, "error": format!("Action '{action}' tidak dikenal")}),
        }
    }
}

pub struct ReadSkillTool {
    pub root: PathBuf,
}

impl emora_tools::Tool for ReadSkillTool {
    fn name(&self) -> &str {
        "read_skill"
    }
    fn description(&self) -> &str {
        "WAJIB dipanggil pertama kali sebelum memulai coding project. Berguna untuk membaca panduan, pedoman, atau best-practice dari bahasa pemrograman tertentu."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"language": {"type": "string"}},
            "required": ["language"]
        })
    }
    fn execute(&self, _ctx: &emora_tools::ToolContext, args: &Value) -> String {
        let language = args.get("language").and_then(|v| v.as_str()).unwrap_or("");
        let safe = match util::safe_segment(&language.to_lowercase()) {
            Ok(s) => s,
            Err(_) => {
                return format!(
                    "❌ Direktori untuk '{language}' tidak ditemukan. Gunakan pengetahuan umummu."
                )
            }
        };
        let dir = self.root.join("skill").join(&safe);
        if !dir.exists() {
            return format!(
                "❌ Direktori untuk '{language}' tidak ditemukan. Gunakan pengetahuan umummu."
            );
        }
        match read_skill_md(&dir) {
            Some(content) => format!("📚 [PEDOMAN DITEMUKAN: {language}]\n\n{content}"),
            None => format!(
                "❌ File pedoman (skill.md) untuk '{language}' tidak ditemukan. Gunakan pengetahuan umummu."
            ),
        }
    }
}
