//! Tool gateway yang didaftarkan ke registry agent: `group_manager`
//! (tools/group_manager.js), `scheduler` (tools/scheduler.js, background
//! task interval persisten), `bot_mesh` (tools/bot_mesh.js).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use emora_tools::{Tool, ToolContext, ToolRegistry};

use crate::bots::{bot_mesh_action, bot_mesh_schema, BotRegistry};
use crate::hub::{GatewayDeps, Hub};

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

fn block_on<F: std::future::Future>(handle: &tokio::runtime::Handle, fut: F) -> F::Output {
    // Tool execute berjalan di spawn_blocking engine; block_on aman di sana.
    handle.block_on(fut)
}

// ── group_manager ───────────────────────────────────────────────────────────

pub struct GroupManagerTool {
    hub: Arc<Hub>,
    handle: tokio::runtime::Handle,
}

impl Tool for GroupManagerTool {
    fn name(&self) -> &str {
        "group_manager"
    }

    fn description(&self) -> &str {
        "Kelola grup Telegram/WhatsApp tempat user SEDANG chat saat ini (bukan grup lain). Action yang didukung:\n- groupStatus: cek apakah EMORA dan/atau pengirim pesan adalah admin grup ini.\n- groupListAdmins: daftar admin grup.\n- groupListMembers: daftar member (di Telegram cuma admin + total count, Bot API gak izinkan list semua member; di WhatsApp daftar lengkap).\n- groupKick (butuh userId): keluarkan member dari grup.\n- groupAdd (butuh userId, KHUSUS WhatsApp): tambah member ke grup.\n- groupPromote (butuh userId): angkat member jadi admin.\n- groupDemote (butuh userId): turunkan admin jadi member biasa.\n- groupDeleteMessage (Telegram butuh messageId; WhatsApp butuh user me-reply pesan yang mau dihapus): hapus pesan.\n- groupInviteLink (KHUSUS Telegram): generate link undangan grup (pengganti add member, karena bot Telegram gak bisa nambah member langsung).\nSemua action ini cuma berlaku di chat grup, gak bisa dipakai di chat personal. Semua action moderasi (kick/promote/demote/delete/add) butuh EMORA berstatus admin di grup tsb."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["groupStatus", "groupListAdmins", "groupListMembers", "groupKick", "groupAdd", "groupPromote", "groupDemote", "groupDeleteMessage", "groupInviteLink"]},
                "session_id": {"type": "string", "description": "WAJIB. Session ID aktif user ini, dari blok [INFO SYSTEM] di system prompt."},
                "userId": {"type": "string", "description": "ID (Telegram) atau nomor (WhatsApp) user target. Wajib untuk groupKick/groupAdd/groupPromote/groupDemote."},
                "messageId": {"type": "string", "description": "ID pesan yang mau dihapus. Cuma dipakai di Telegram untuk groupDeleteMessage."}
            },
            "required": ["action", "session_id"]
        })
    }

    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        let Some(session_id) = arg_str(args, "session_id").filter(|s| !s.is_empty()) else {
            return "❌ Parameter session_id wajib diisi (ambil dari blok [INFO SYSTEM] di system prompt).".into();
        };
        let action = arg_str(args, "action").unwrap_or("");
        let mut command = action.to_string();
        if let Some(user_id) = arg_str(args, "userId") {
            command += &format!(" --userId=\"{user_id}\"");
        }
        if let Some(message_id) = arg_str(args, "messageId") {
            command += &format!(" --messageId=\"{message_id}\"");
        }
        let hub = self.hub.clone();
        let session_id = session_id.to_string();
        block_on(&self.handle, async move {
            hub.handle_group_command(&session_id, &command).await
        })
    }
}

// ── scheduler (background interval jobs) ────────────────────────────────────

const MAX_JOBS: usize = 20;
const MAX_PROMPT_CHARS: usize = 4000;

#[derive(Clone)]
struct SchedJob {
    session_id: String,
    interval_seconds: u64,
    remaining: u64,
    prompt: String,
    created_at: u64,
    task: Option<tokio::task::AbortHandle>,
}

pub struct SchedulerTool {
    hub: Arc<Hub>,
    deps: Arc<GatewayDeps>,
    jobs_file: PathBuf,
    jobs: Arc<Mutex<HashMap<String, SchedJob>>>,
    handle: tokio::runtime::Handle,
}

impl SchedulerTool {
    pub fn new(hub: Arc<Hub>, deps: Arc<GatewayDeps>, handle: tokio::runtime::Handle) -> Arc<Self> {
        let jobs_file = std::env::var("EMORA_CRON_FILE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| deps.memory_dir.join("scheduler_jobs.json"));
        let tool = Arc::new(SchedulerTool {
            hub,
            deps,
            jobs_file,
            jobs: Arc::new(Mutex::new(HashMap::new())),
            handle,
        });
        tool.recover();
        tool
    }

    fn persist(&self) {
        let jobs = self.jobs.lock().unwrap();
        let mut data = serde_json::Map::new();
        for (id, job) in jobs.iter() {
            data.insert(
                id.clone(),
                json!({
                    "job_id": id,
                    "session_id": job.session_id,
                    "interval_seconds": job.interval_seconds,
                    "remainingCount": job.remaining,
                    "prompt": job.prompt.chars().take(MAX_PROMPT_CHARS).collect::<String>(),
                    "createdAt": job.created_at,
                }),
            );
        }
        if let Some(dir) = self.jobs_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.jobs_file.with_extension("json.tmp");
        if std::fs::write(
            &tmp,
            serde_json::to_string_pretty(&Value::Object(data)).unwrap(),
        )
        .is_ok()
        {
            let _ = std::fs::rename(&tmp, &self.jobs_file);
        }
    }

    fn recover(&self) {
        let Ok(raw) = std::fs::read_to_string(&self.jobs_file) else {
            return;
        };
        let Ok(data) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        let Some(obj) = data.as_object() else { return };
        let mut recovered = 0;
        for (id, job) in obj {
            if !valid_job_id(id) || recovered >= MAX_JOBS {
                continue;
            }
            let remaining = job
                .get("remainingCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if remaining == 0 {
                continue;
            }
            self.schedule(
                id,
                job.get("session_id").and_then(|v| v.as_str()).unwrap_or(""),
                job.get("interval_seconds")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(10),
                remaining,
                job.get("prompt").and_then(|v| v.as_str()).unwrap_or(""),
            );
            recovered += 1;
        }
        if recovered > 0 {
            eprintln!("[SCHEDULER] Recovered {recovered} persisted job(s).");
        }
    }

    fn schedule(
        &self,
        job_id: &str,
        session_id: &str,
        interval_seconds: u64,
        count: u64,
        prompt: &str,
    ) -> u64 {
        let sec = interval_seconds.clamp(10, 86400);
        let remaining = count.clamp(1, 1000);
        let hub = self.hub.clone();
        let deps = self.deps.clone();
        let jobs = self.jobs.clone();
        let jobs_file = self.jobs_file.clone();
        let id = job_id.to_string();
        let session = session_id.to_string();
        let prompt_owned = prompt.chars().take(MAX_PROMPT_CHARS).collect::<String>();
        let task = self.handle.spawn(async move {
            let mut left = remaining;
            loop {
                tokio::time::sleep(Duration::from_secs(sec)).await;
                hub.execute_bg_task(&deps, &id, &session, &prompt_owned);
                left -= 1;
                let done = {
                    let mut map = jobs.lock().unwrap();
                    if let Some(job) = map.get_mut(&id) {
                        job.remaining = left;
                    }
                    if left == 0 {
                        map.remove(&id);
                        true
                    } else {
                        false
                    }
                };
                persist_jobs(&jobs_file, &jobs);
                if done {
                    eprintln!("[SCHEDULER] Job '{id}' otomatis berhenti (count habis).");
                    break;
                }
            }
        });
        self.jobs.lock().unwrap().insert(
            job_id.to_string(),
            SchedJob {
                session_id: session_id.to_string(),
                interval_seconds: sec,
                remaining,
                prompt: prompt.chars().take(MAX_PROMPT_CHARS).collect(),
                created_at: crate::session::now_ms(),
                task: Some(task.abort_handle()),
            },
        );
        self.persist();
        sec
    }
}

fn persist_jobs(path: &PathBuf, jobs: &Arc<Mutex<HashMap<String, SchedJob>>>) {
    let map = jobs.lock().unwrap();
    let mut data = serde_json::Map::new();
    for (id, job) in map.iter() {
        data.insert(
            id.clone(),
            json!({
                "job_id": id,
                "session_id": job.session_id,
                "interval_seconds": job.interval_seconds,
                "remainingCount": job.remaining,
                "prompt": job.prompt,
                "createdAt": job.created_at,
            }),
        );
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(
        path,
        serde_json::to_string_pretty(&Value::Object(data)).unwrap(),
    );
}

fn valid_job_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

impl Tool for SchedulerTool {
    fn name(&self) -> &str {
        "scheduler"
    }

    fn description(&self) -> &str {
        "Tugas AI latar belakang berulang (interval ≥10s, max 20 job). Persistent setelah restart. Wajib detik."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["start_job", "stop_job", "list_jobs"]},
                "job_id": {"type": "string", "description": "ID unik [A-Za-z0-9_-] max 64, misal: 'monitor_workspaces'"},
                "session_id": {"type": "string", "description": "Session ID milik user"},
                "interval_seconds": {"type": "number", "description": "Detik tiap eksekusi (10-86400)"},
                "count": {"type": "number", "description": "Maks eksekusi (1-1000, default 1)"},
                "prompt": {"type": "string", "description": "Instruksi. Akhiri: 'Jika kondisi tidak terpenuhi, balas HANYA SILENT_ABORT'"}
            },
            "required": ["action", "job_id"]
        })
    }

    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        let action = arg_str(args, "action").unwrap_or("");
        let job_id = arg_str(args, "job_id").unwrap_or("");
        if action == "list_jobs" {
            let jobs = self.jobs.lock().unwrap();
            if jobs.is_empty() {
                return "📋 Tidak ada job yang aktif.".into();
            }
            let mut lines = vec![format!("📋 **{}/{MAX_JOBS} Job Aktif:**", jobs.len())];
            for (id, job) in jobs.iter() {
                lines.push(format!(
                    "• **{id}** — tiap {}s, sisa {}x",
                    job.interval_seconds, job.remaining
                ));
            }
            return lines.join("\n");
        }
        if !valid_job_id(job_id) {
            return format!("❌ job_id tidak valid: '{job_id}'. Gunakan huruf/angka/_/- saja (1-64 chars). Contoh: 'monitor_workspaces'.");
        }
        if action == "stop_job" {
            let removed = self.jobs.lock().unwrap().remove(job_id);
            return match removed {
                Some(job) => {
                    if let Some(task) = job.task {
                        task.abort();
                    }
                    self.persist();
                    format!("✅ Job '{job_id}' dimatikan.")
                }
                None => {
                    format!("❌ Job '{job_id}' tidak ditemukan atau sudah mati. Cek list_jobs.")
                }
            };
        }
        // start_job
        if self.jobs.lock().unwrap().contains_key(job_id) {
            return format!("❌ Job '{job_id}' sudah berjalan. stop_job dulu untuk mengganti.");
        }
        if self.jobs.lock().unwrap().len() >= MAX_JOBS {
            return format!("❌ Batas {MAX_JOBS} job tercapai. stop_job yang lama dulu.");
        }
        let Some(session_id) = arg_str(args, "session_id").filter(|s| !s.is_empty()) else {
            return "❌ session_id wajib untuk start_job.".into();
        };
        let Some(prompt) = arg_str(args, "prompt").filter(|s| !s.trim().is_empty()) else {
            return "❌ prompt wajib untuk start_job.".into();
        };
        if prompt.chars().count() > MAX_PROMPT_CHARS {
            return format!("❌ prompt >{MAX_PROMPT_CHARS} chars. Ringkas dulu.");
        }
        let interval = args
            .get("interval_seconds")
            .and_then(|v| v.as_u64())
            .unwrap_or(10);
        let count = args.get("count").and_then(|v| v.as_u64()).unwrap_or(1);
        let sec = self.schedule(job_id, session_id, interval, count, prompt);
        format!(
            "✅ Job '{job_id}' tiap {sec}s (maks {}x). Persistent — lanjut otomatis setelah restart.",
            count.clamp(1, 1000)
        )
    }
}

// ── bot_mesh ────────────────────────────────────────────────────────────────

pub struct BotMeshTool {
    registry: BotRegistry,
    llm: Option<Arc<dyn emora_engine::ChatLlm>>,
    handle: tokio::runtime::Handle,
}

impl Tool for BotMeshTool {
    fn name(&self) -> &str {
        "bot_mesh"
    }

    fn description(&self) -> &str {
        "Kelola & delegasikan tugas ke Bot Perusahaan (pecahan agent spesialis). Bot memiliki nama, peran, dan warna tersendiri. Bot dapat saling menugaskan task dan berkolaborasi dalam grup."
    }

    fn schema(&self) -> Value {
        bot_mesh_schema()
    }

    fn execute(&self, _ctx: &ToolContext, args: &Value) -> String {
        let args = args.clone();
        block_on(
            &self.handle,
            bot_mesh_action(&self.registry, self.llm.clone(), &args),
        )
    }
}

/// Daftarkan tool gateway ke registry agent (group_manager, scheduler,
/// bot_mesh). SchedulerTool di-return supaya job-nya hidup selama proses.
pub fn register_gateway_tools(
    registry: &mut ToolRegistry,
    hub: Arc<Hub>,
    deps: Arc<GatewayDeps>,
    handle: tokio::runtime::Handle,
) -> Arc<SchedulerTool> {
    registry.replace(Box::new(GroupManagerTool {
        hub: hub.clone(),
        handle: handle.clone(),
    }));
    // Satu SchedulerTool per root per proses: recovery job persisten
    // tidak boleh dobel saat engine dibangun berkali-kali.
    static SCHEDULERS: Mutex<Option<HashMap<PathBuf, Arc<SchedulerTool>>>> = Mutex::new(None);
    let scheduler = {
        let mut map = SCHEDULERS.lock().unwrap();
        let map = map.get_or_insert_with(HashMap::new);
        map.entry(deps.root.clone())
            .or_insert_with(|| SchedulerTool::new(hub, deps.clone(), handle.clone()))
            .clone()
    };
    registry.replace(Box::new(SchedulerToolRef(scheduler.clone())));
    registry.replace(Box::new(BotMeshTool {
        registry: BotRegistry::new(&deps.root),
        llm: deps.llm.clone(),
        handle,
    }));
    scheduler
}

struct SchedulerToolRef(Arc<SchedulerTool>);

impl Tool for SchedulerToolRef {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn description(&self) -> &str {
        self.0.description()
    }
    fn schema(&self) -> Value {
        self.0.schema()
    }
    fn execute(&self, ctx: &ToolContext, args: &Value) -> String {
        self.0.execute(ctx, args)
    }
}
