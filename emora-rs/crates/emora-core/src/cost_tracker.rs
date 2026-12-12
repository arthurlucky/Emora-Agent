//! Port of `core/costTracker.js` — per-session and global token usage.
//!
//! Records live in `.emora/cost/<sessionId>.json` plus `_global.json`,
//! in the exact JSON shape the JS writes (camelCase keys), so both
//! implementations can read each other's files during the migration.
//!
//! Divergences: the root directory is a constructor parameter instead of
//! cwd-relative (tests and the future daemon need that), and session ids
//! are sanitised before becoming file names (JS interpolates them raw).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CostRecord {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub calls: u64,
    pub by_model: BTreeMap<String, u64>,
    pub updated_at: Option<String>,
}

/// Extract token counts from an LLM response JSON, supporting both
/// shapes providers use: `usage_metadata` (Anthropic/OpenAI-native) and
/// `response_metadata.tokenUsage` (other LangChain providers).
pub fn extract_usage(response: &Value) -> Option<Usage> {
    if let Some(um) = response.get("usage_metadata").filter(|v| !v.is_null()) {
        let input = um["input_tokens"].as_u64().unwrap_or(0);
        let output = um["output_tokens"].as_u64().unwrap_or(0);
        return Some(Usage {
            input_tokens: input,
            output_tokens: output,
            total_tokens: um["total_tokens"].as_u64().unwrap_or(input + output),
        });
    }
    if let Some(tu) = response
        .pointer("/response_metadata/tokenUsage")
        .filter(|v| !v.is_null())
    {
        let input = tu["promptTokens"].as_u64().unwrap_or(0);
        let output = tu["completionTokens"].as_u64().unwrap_or(0);
        return Some(Usage {
            input_tokens: input,
            output_tokens: output,
            total_tokens: tu["totalTokens"].as_u64().unwrap_or(input + output),
        });
    }
    None
}

/// ISO-8601 UTC timestamp, same format as JS `Date.toISOString()`.
fn now_iso8601() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let millis = now.subsec_millis();
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}.{millis:03}Z")
}

pub struct CostTracker {
    root: PathBuf,
}

impl CostTracker {
    /// `root` is the cost directory itself (JS: `.emora/cost` under cwd).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        CostTracker { root: root.into() }
    }

    pub fn default_root() -> PathBuf {
        Path::new(".emora").join("cost")
    }

    fn session_file(&self, session_id: Option<&str>) -> PathBuf {
        let raw = session_id.filter(|s| !s.is_empty()).unwrap_or("_default");
        let safe: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe = if safe == ".." || safe == "." {
            "_default".to_string()
        } else {
            safe
        };
        self.root.join(format!("{safe}.json"))
    }

    fn global_file(&self) -> PathBuf {
        self.root.join("_global.json")
    }

    fn read_record(&self, path: &Path) -> CostRecord {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn add_usage(&self, path: &Path, usage: &Usage, model: Option<&str>) -> io::Result<CostRecord> {
        let mut rec = self.read_record(path);
        rec.input_tokens += usage.input_tokens;
        rec.output_tokens += usage.output_tokens;
        rec.total_tokens += usage.total_tokens;
        rec.calls += 1;
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            *rec.by_model.entry(model.to_string()).or_insert(0) += usage.total_tokens;
        }
        rec.updated_at = Some(now_iso8601());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&rec).expect("record serialises");
        fs::write(path, json)?;
        Ok(rec)
    }

    /// Record one LLM call. Returns `None` when the provider reported no
    /// usage (nothing recorded), mirroring JS `recordUsage`.
    pub fn record_usage(
        &self,
        session_id: Option<&str>,
        response: &Value,
        model: Option<&str>,
    ) -> io::Result<Option<Usage>> {
        let Some(usage) = extract_usage(response) else {
            return Ok(None);
        };
        self.add_usage(&self.session_file(session_id), &usage, model)?;
        self.add_usage(&self.global_file(), &usage, model)?;
        Ok(Some(usage))
    }

    pub fn session_cost(&self, session_id: Option<&str>) -> CostRecord {
        self.read_record(&self.session_file(session_id))
    }

    pub fn global_cost(&self) -> CostRecord {
        self.read_record(&self.global_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_tracker() -> (CostTracker, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "emora-cost-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        (CostTracker::new(dir.join(".emora/cost")), dir)
    }

    // Ported from core/__tests__/costTracker.test.js
    #[test]
    fn extract_usage_metadata_shape() {
        let r = extract_usage(&json!({
            "usage_metadata": {"input_tokens": 100, "output_tokens": 50, "total_tokens": 150}
        }))
        .unwrap();
        assert_eq!(
            r,
            Usage {
                input_tokens: 100,
                output_tokens: 50,
                total_tokens: 150
            }
        );
    }

    #[test]
    fn extract_token_usage_shape() {
        let r = extract_usage(&json!({
            "response_metadata": {"tokenUsage": {"promptTokens": 20, "completionTokens": 10, "totalTokens": 30}}
        }))
        .unwrap();
        assert_eq!(
            r,
            Usage {
                input_tokens: 20,
                output_tokens: 10,
                total_tokens: 30
            }
        );
    }

    #[test]
    fn extract_none_without_usage() {
        assert_eq!(extract_usage(&json!({})), None);
    }

    #[test]
    fn record_accumulates_per_session_global_and_model() {
        let (tracker, dir) = temp_tracker();
        let resp = |i: u64, o: u64, t: u64| json!({"usage_metadata": {"input_tokens": i, "output_tokens": o, "total_tokens": t}});
        tracker
            .record_usage(Some("s1"), &resp(10, 5, 15), Some("gpt-4o-mini"))
            .unwrap();
        tracker
            .record_usage(Some("s1"), &resp(20, 10, 30), Some("gpt-4o-mini"))
            .unwrap();
        tracker
            .record_usage(Some("s2"), &resp(1, 1, 2), Some("claude-sonnet"))
            .unwrap();

        let s1 = tracker.session_cost(Some("s1"));
        assert_eq!(s1.total_tokens, 45);
        assert_eq!(s1.calls, 2);
        assert_eq!(s1.by_model["gpt-4o-mini"], 45);
        assert!(s1.updated_at.unwrap().ends_with('Z'));

        assert_eq!(tracker.session_cost(Some("s2")).total_tokens, 2);

        let global = tracker.global_cost();
        assert_eq!(global.total_tokens, 47);
        assert_eq!(global.calls, 3);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unknown_session_is_empty_record() {
        let (tracker, dir) = temp_tracker();
        let rec = tracker.session_cost(Some("belum-pernah-ada"));
        assert_eq!(rec.calls, 0);
        assert_eq!(rec.total_tokens, 0);
        fs::remove_dir_all(dir).ok();
    }
}
