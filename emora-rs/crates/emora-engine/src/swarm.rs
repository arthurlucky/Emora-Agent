//! Port `core/swarmEngine.js` — 3 sub-agent spesialis paralel
//! (researcher/coder/reviewer) via `delegate_to_subagent`, satu ronde,
//! tanpa sintesis LLM (persis JS).

use std::sync::Arc;
use std::time::Instant;

use emora_tools::{ToolContext, ToolRegistry};

use crate::llm::ChatLlm;
use crate::subagent::{delegate_to_subagent, DelegateParams};

struct SwarmRole {
    role: &'static str,
    name: &'static str,
    task: String,
}

/// `runSwarmMesh(taskPrompt)` — tidak pernah error; kegagalan per-agent
/// menjadi teks `Error: ...` di bagiannya.
pub async fn run_swarm_mesh(
    task_prompt: &str,
    llm: &Arc<dyn ChatLlm>,
    tools: &Arc<ToolRegistry>,
    tool_ctx: &ToolContext,
) -> String {
    if task_prompt.trim().is_empty() {
        return "❌ Berikan deskripsi tugas untuk swarm. Contoh: /swarm buatkan REST API auth + docs"
            .to_string();
    }
    let prompt = task_prompt.trim().to_string();
    let subagents = [
        SwarmRole {
            role: "researcher",
            name: "🔍 Agent-Planner",
            task: format!(
                "Rencanakan struktur & kebutuhan teknis untuk tugas berikut: {prompt}. Tuliskan dalam bentuk rincian arsitektur & daftar file."
            ),
        },
        SwarmRole {
            role: "coder",
            name: "⚡ Agent-Developer",
            task: format!(
                "Implementasikan kode utama untuk tugas berikut: {prompt}. Tuliskan kode bersih, lengkap, dan modular."
            ),
        },
        SwarmRole {
            role: "reviewer",
            name: "🧪 Agent-QA",
            task: format!(
                "Tuliskan test plan, rekomendasi penanganan error, dan audit keamanan untuk tugas berikut: {prompt}."
            ),
        },
    ];

    let start = Instant::now();
    // Paralel serentak, urutan hasil = urutan definisi (Promise.all).
    let mut handles = Vec::new();
    for sa in subagents {
        let llm = llm.clone();
        let tools = tools.clone();
        let ctx = tool_ctx.clone();
        let context = prompt.clone();
        handles.push(tokio::spawn(async move {
            let mut params = DelegateParams::new(sa.task);
            params.context = context;
            let res = delegate_to_subagent(&llm, &tools, &ctx, &params).await;
            let result = if res.success {
                res.result
            } else {
                format!("Error: {}", res.error.unwrap_or_default())
            };
            (sa.name, sa.role, result)
        }));
    }
    let mut results = Vec::new();
    for handle in handles {
        match handle.await {
            Ok(r) => results.push(r),
            Err(e) => results.push(("?", "?", format!("Error: {e}"))),
        }
    }
    let duration_sec = start.elapsed().as_secs_f64();

    let separator = "─".repeat(78);
    let mut output = vec![
        format!("🐝 [SWARM PARALLEL MESH COMPLETED — {duration_sec:.1}s]"),
        format!("Tugas Utama: \"{prompt}\""),
        "Status: 3/3 Sub-Agent Paralel Selesai".to_string(),
        separator.clone(),
    ];
    for (name, role, result) in &results {
        output.push(format!("\n### {name} ({role})\n{result}\n"));
    }
    output.push(separator);
    output
        .push("✨ Hasil gabungan dari seluruh Swarm Sub-Agent paralel siap digunakan.".to_string());
    output.join("\n")
}
