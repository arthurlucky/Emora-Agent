//! Port `core/sessionMemory.js` — fakta durable per sesi
//! (`<memory_dir>/<sessionId>.facts.json`, array `[{fact, savedAt}]`)
//! dan pencarian riwayat lintas sesi (keyword scoring + index ringan).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use emora_provider::Message;
use serde::{Deserialize, Serialize};

use crate::llm::ChatLlm;
use crate::session::{now_ms, StoredMessage};

pub const MAX_FACTS_PER_SESSION: usize = 40;

const STOP_WORDS: &[&str] = &[
    "yang", "dan", "ini", "itu", "ada", "untuk", "dengan", "dari", "pada", "tidak", "the", "and",
    "for", "this", "that", "with", "from",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fact {
    pub fact: String,
    pub saved_at: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RememberOutcome {
    pub ok: bool,
    pub deduped: bool,
    pub total: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub session_id: String,
    pub title: String,
    pub score: usize,
    pub role: String,
    pub excerpt: String,
    pub timestamp: Option<serde_json::Value>,
}

fn extract_keywords(text: &str) -> Vec<String> {
    text.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .filter(|w| w.len() > 2 && !STOP_WORDS.contains(w))
        .map(str::to_string)
        .collect()
}

/// Fakta + search index untuk satu direktori memory.
pub struct SessionFacts {
    memory_dir: PathBuf,
    /// keyword → set sessionId; `None` = belum dibangun (lazy, seperti JS).
    search_index: Mutex<Option<HashMap<String, HashSet<String>>>>,
}

impl SessionFacts {
    pub fn new(memory_dir: impl Into<PathBuf>) -> Self {
        SessionFacts {
            memory_dir: memory_dir.into(),
            search_index: Mutex::new(None),
        }
    }

    pub fn memory_dir(&self) -> &Path {
        &self.memory_dir
    }

    fn facts_path(&self, session_id: &str) -> PathBuf {
        self.memory_dir.join(format!("{session_id}.facts.json"))
    }

    fn read_facts(&self, session_id: &str) -> Vec<Fact> {
        std::fs::read_to_string(self.facts_path(session_id))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn write_facts(&self, session_id: &str, facts: &[Fact]) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.memory_dir)?;
        std::fs::write(
            self.facts_path(session_id),
            serde_json::to_string_pretty(facts).unwrap(),
        )
    }

    /// `rememberFact` — dedup exact-match case-insensitive, FIFO maks 40.
    pub fn remember_fact(&self, session_id: &str, fact: &str) -> RememberOutcome {
        let trimmed = fact.trim();
        if trimmed.is_empty() {
            return RememberOutcome {
                ok: false,
                deduped: false,
                total: 0,
                error: Some("Fakta kosong".to_string()),
            };
        }
        let mut facts = self.read_facts(session_id);
        if facts
            .iter()
            .any(|f| f.fact.to_lowercase() == trimmed.to_lowercase())
        {
            return RememberOutcome {
                ok: true,
                deduped: true,
                total: facts.len(),
                error: None,
            };
        }
        facts.push(Fact {
            fact: trimmed.to_string(),
            saved_at: now_ms(),
        });
        while facts.len() > MAX_FACTS_PER_SESSION {
            facts.remove(0);
        }
        let total = facts.len();
        let _ = self.write_facts(session_id, &facts);
        RememberOutcome {
            ok: true,
            deduped: false,
            total,
            error: None,
        }
    }

    pub fn list_facts(&self, session_id: &str) -> Vec<Fact> {
        self.read_facts(session_id)
    }

    /// `forgetFact` — hapus exact-match case-insensitive.
    pub fn forget_fact(&self, session_id: &str, fact_text: &str) -> bool {
        let facts = self.read_facts(session_id);
        let target = fact_text.trim().to_lowercase();
        let filtered: Vec<Fact> = facts
            .iter()
            .filter(|f| f.fact.to_lowercase() != target)
            .cloned()
            .collect();
        let removed = filtered.len() != facts.len();
        if removed {
            let _ = self.write_facts(session_id, &filtered);
        }
        removed
    }

    /// `formatFactsForPrompt` — blok volatile system prompt.
    pub fn format_facts_for_prompt(&self, session_id: &str) -> String {
        let facts = self.list_facts(session_id);
        if facts.is_empty() {
            return String::new();
        }
        let lines: Vec<String> = facts.iter().map(|f| format!("- {}", f.fact)).collect();
        format!("[FAKTA TERSIMPAN — sesi ini]\n{}", lines.join("\n"))
    }

    fn ensure_search_index(&self) -> HashMap<String, HashSet<String>> {
        let mut slot = self.search_index.lock().unwrap();
        if let Some(idx) = slot.as_ref() {
            return idx.clone();
        }
        let mut index: HashMap<String, HashSet<String>> = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(&self.memory_dir) {
            for entry in rd.flatten() {
                let file = entry.file_name().to_string_lossy().to_string();
                if !file.ends_with(".json")
                    || file.ends_with(".facts.json")
                    || file == "sessions.meta.json"
                {
                    continue;
                }
                let session_id = file.trim_end_matches(".json").to_string();
                let Ok(raw) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                let Ok(messages) = serde_json::from_str::<Vec<StoredMessage>>(&raw) else {
                    continue;
                };
                let all_text = messages
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                for kw in extract_keywords(&all_text) {
                    index.entry(kw).or_default().insert(session_id.clone());
                }
            }
        }
        *slot = Some(index.clone());
        index
    }

    /// `updateSearchIndex` — no-op bila index belum dibangun.
    pub fn update_search_index(&self, session_id: &str, messages: &[StoredMessage]) {
        let mut slot = self.search_index.lock().unwrap();
        let Some(index) = slot.as_mut() else {
            return;
        };
        let all_text = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        for kw in extract_keywords(&all_text) {
            index.entry(kw).or_default().insert(session_id.to_string());
        }
    }

    pub fn invalidate_search_index(&self) {
        *self.search_index.lock().unwrap() = None;
    }

    /// `searchHistory` — kandidat dari index, skor = jumlah keyword yang
    /// muncul di pesan terbaik sesi itu.
    pub fn search_history(
        &self,
        query: &str,
        exclude_session_id: Option<&str>,
        limit: usize,
    ) -> Vec<SearchHit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let keywords: Vec<&str> = q.split_whitespace().filter(|w| w.len() > 2).collect();
        if keywords.is_empty() {
            return Vec::new();
        }

        let index = self.ensure_search_index();
        let mut candidates: HashMap<String, usize> = HashMap::new();
        for kw in &keywords {
            if let Some(sessions) = index.get(*kw) {
                for sid in sessions {
                    if exclude_session_id == Some(sid.as_str()) {
                        continue;
                    }
                    *candidates.entry(sid.clone()).or_insert(0) += 1;
                }
            }
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        let mut ranked: Vec<(String, usize)> = candidates.into_iter().collect();
        ranked.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        let top: Vec<String> = ranked
            .into_iter()
            .take(limit * 2)
            .map(|(sid, _)| sid)
            .collect();

        let meta: HashMap<String, serde_json::Value> =
            std::fs::read_to_string(self.memory_dir.join("sessions.meta.json"))
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();

        let mut results = Vec::new();
        for session_id in top {
            let Ok(raw) =
                std::fs::read_to_string(self.memory_dir.join(format!("{session_id}.json")))
            else {
                continue;
            };
            let Ok(messages) = serde_json::from_str::<Vec<StoredMessage>>(&raw) else {
                continue;
            };
            let mut best_score = 0usize;
            let mut best_msg: Option<&StoredMessage> = None;
            for m in &messages {
                let content = m.content.to_lowercase();
                if content.is_empty() {
                    continue;
                }
                let score = keywords.iter().filter(|kw| content.contains(*kw)).count();
                if score > best_score {
                    best_score = score;
                    best_msg = Some(m);
                }
            }
            if let (score, Some(msg)) = (best_score, best_msg) {
                if score == 0 {
                    continue;
                }
                let excerpt = if msg.content.chars().count() > 220 {
                    format!("{}...", msg.content.chars().take(220).collect::<String>())
                } else {
                    msg.content.clone()
                };
                let title = meta
                    .get(&session_id)
                    .and_then(|m| m.get("name"))
                    .and_then(|n| n.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Sesi {}", &session_id[..session_id.len().min(8)]));
                results.push(SearchHit {
                    session_id,
                    title,
                    score,
                    role: msg.role.clone(),
                    excerpt,
                    timestamp: msg.extra.get("timestamp").cloned(),
                });
            }
        }
        results.sort_by_key(|hit| std::cmp::Reverse(hit.score));
        results.truncate(limit);
        results
    }

    /// `extractSemanticFacts` — satu panggilan LLM mengekstrak JSON array
    /// fakta dari pesan lama lalu menyimpannya. Fail-open (error diam).
    /// `messages` adalah pesan kerja chat (system/human/ai/tool).
    pub async fn extract_semantic_facts(
        &self,
        session_id: &str,
        messages: &[Message],
        llm: &Arc<dyn ChatLlm>,
    ) {
        if session_id.is_empty() || messages.len() < 3 {
            return;
        }
        let to_analyze = messages
            .iter()
            .map(|m| {
                let (role, content) = match m {
                    Message::System(c) => ("system", c.to_text()),
                    Message::Human(t) => ("human", t.clone()),
                    Message::Ai(ai) => ("ai", ai.content.clone()),
                    Message::Tool { content, .. } => ("tool", content.clone()),
                };
                format!("{role}: {}", content.chars().take(300).collect::<String>())
            })
            .collect::<Vec<_>>()
            .join("\n");
        let prompt = vec![
            Message::system(
                "Tugas Anda: Ekstrak fakta penting (preferensi user, keputusan teknis, detail proyek, aturan yang disepakati) dari percakapan berikut. Kembalikan HANYA JSON array string, contoh: [\"User suka warna biru\", \"Project menggunakan React\"]. Jika tidak ada fakta baru, kembalikan [].",
            ),
            Message::human(to_analyze.chars().take(15_000).collect::<String>()),
        ];
        let Ok(res) = llm.invoke(&prompt, &[]).await else {
            return;
        };
        // JS: content.match(/\[[\s\S]*\]/) — greedy dari [ pertama ke ] terakhir.
        let content = &res.content;
        let (Some(start), Some(end)) = (content.find('['), content.rfind(']')) else {
            return;
        };
        if end <= start {
            return;
        }
        let Ok(facts) = serde_json::from_str::<Vec<serde_json::Value>>(&content[start..=end])
        else {
            return;
        };
        for fact in facts {
            if let Some(s) = fact.as_str() {
                let trimmed = s.trim();
                if trimmed.chars().count() > 3 {
                    self.remember_fact(session_id, trimmed);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::temp_dir;

    #[test]
    fn remember_dedup_forget_format() {
        let dir = temp_dir("facts");
        let facts = SessionFacts::new(dir.join("memory"));
        assert!(!facts.remember_fact("s1", "  ").ok);
        let out = facts.remember_fact("s1", "User suka warna biru");
        assert!(out.ok && !out.deduped && out.total == 1);
        let dup = facts.remember_fact("s1", "user suka warna BIRU");
        assert!(dup.deduped && dup.total == 1);
        facts.remember_fact("s1", "Project memakai Rust");
        assert_eq!(
            facts.format_facts_for_prompt("s1"),
            "[FAKTA TERSIMPAN — sesi ini]\n- User suka warna biru\n- Project memakai Rust"
        );
        assert_eq!(facts.format_facts_for_prompt("kosong"), "");
        assert!(facts.forget_fact("s1", "User suka warna biru"));
        assert!(!facts.forget_fact("s1", "tidak ada"));
        assert_eq!(facts.list_facts("s1").len(), 1);
    }

    #[test]
    fn fifo_cap_40() {
        let dir = temp_dir("fifo");
        let facts = SessionFacts::new(dir.join("memory"));
        for i in 0..45 {
            facts.remember_fact("s", &format!("fakta nomor {i}"));
        }
        let list = facts.list_facts("s");
        assert_eq!(list.len(), MAX_FACTS_PER_SESSION);
        assert_eq!(list[0].fact, "fakta nomor 5");
    }

    #[test]
    fn search_history_scores_and_excludes() {
        let dir = temp_dir("search");
        let memory = dir.join("memory");
        std::fs::create_dir_all(&memory).unwrap();
        let write = |id: &str, msgs: &[(&str, &str)]| {
            let arr: Vec<StoredMessage> = msgs
                .iter()
                .map(|(r, c)| StoredMessage::new(*r, *c))
                .collect();
            std::fs::write(
                memory.join(format!("{id}.json")),
                serde_json::to_string(&arr).unwrap(),
            )
            .unwrap();
        };
        write(
            "aaaaaaaa-1111-4111-8111-111111111111",
            &[
                ("user", "aku mau deploy aplikasi rust ke server"),
                ("assistant", "siap, deploy rust bisa pakai docker"),
            ],
        );
        write(
            "bbbbbbbb-2222-4222-8222-222222222222",
            &[("user", "resep masakan rendang sapi")],
        );
        let facts = SessionFacts::new(&memory);
        let hits = facts.search_history("deploy rust", None, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].score, 2);
        assert!(hits[0].excerpt.contains("deploy"));
        // exclude sesi yang sedang berjalan
        let hits = facts.search_history(
            "deploy rust",
            Some("aaaaaaaa-1111-4111-8111-111111111111"),
            5,
        );
        assert!(hits.is_empty());
        assert!(facts.search_history("", None, 5).is_empty());
        assert!(facts.search_history("di ke", None, 5).is_empty());
    }
}
