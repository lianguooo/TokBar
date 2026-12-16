//! Gemini CLI adapter, ported from ccusage's gemini adapter.
//!
//! Data lives in $GEMINI_DATA_DIR (or ~/.gemini/tmp) as .json session
//! files and .jsonl streams. Token fields come under several aliases;
//! cached tokens may or may not be included in the reported totals, so
//! the input/cache split follows ccusage's overlap-subtraction rules.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::adapters::util;
use crate::types::UsageRecord;

pub const AGENT: &str = "gemini";

pub fn data_dirs() -> Vec<PathBuf> {
    util::env_dirs("GEMINI_DATA_DIR", ".gemini/tmp")
}

pub fn collect_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in data_dirs() {
        util::collect_with_ext(&dir, &["json", "jsonl"], &mut files);
    }
    files.sort();
    files.dedup();
    files
}

#[derive(Debug, Default, Clone, Copy)]
struct Tokens {
    input: u64,
    output: u64,
    cached: u64,
    thoughts: u64,
    tool: u64,
    total: u64,
}

impl Tokens {
    fn is_zero(&self) -> bool {
        self.input == 0
            && self.output == 0
            && self.cached == 0
            && self.thoughts == 0
            && self.tool == 0
            && self.total == 0
    }
}

fn parse_tokens(v: &Value) -> Option<Tokens> {
    let obj = v.as_object()?;
    let pick = |keys: &[&str]| -> u64 {
        keys.iter()
            .filter_map(|k| obj.get(*k))
            .map(util::as_u64)
            .find(|n| *n > 0)
            .unwrap_or(0)
    };
    let t = Tokens {
        input: pick(&[
            "input",
            "prompt",
            "input_tokens",
            "prompt_tokens",
            "promptTokenCount",
        ]),
        output: pick(&[
            "output",
            "candidates",
            "output_tokens",
            "candidates_tokens",
            "candidatesTokenCount",
        ]),
        cached: pick(&["cached", "cached_tokens", "cachedContentTokenCount"]),
        thoughts: pick(&[
            "thoughts",
            "reasoning",
            "thoughts_tokens",
            "reasoning_tokens",
            "thoughtsTokenCount",
        ]),
        tool: pick(&["tool", "tool_tokens", "toolUsePromptTokenCount"]),
        total: pick(&["total", "total_tokens", "totalTokenCount"]),
    };
    (!t.is_zero()).then_some(t)
}

fn message_tokens(msg: &Value) -> Option<Tokens> {
    msg.get("tokens")
        .and_then(parse_tokens)
        .or_else(|| msg.get("usageMetadata").and_then(parse_tokens))
}

fn build_record(
    t: Tokens,
    model: &str,
    session_id: &str,
    ts: i64,
    dedup_key: Option<String>,
) -> Option<UsageRecord> {
    // Gemini promptTokenCount includes cache hits. Some exporters split
    // them out: only keep that split when the reported total confirms it.
    let mut output = t.output.checked_add(t.thoughts)?;
    let prompt = t.input.checked_add(t.tool)?;
    let base = prompt.checked_add(output)?;
    let separate = t.cached > 0 && base.checked_add(t.cached) == Some(t.total);
    let cache_read = if separate || t.input == 0 {
        t.cached
    } else {
        t.cached.min(t.input)
    };
    let input = if separate {
        t.input
    } else {
        t.input.saturating_sub(cache_read)
    }
    .checked_add(t.tool)?;
    if input.checked_add(output)?.checked_add(cache_read)? > i64::MAX as u64
        || t.total > i64::MAX as u64
    {
        return None;
    }
    if input == 0 && output == 0 && cache_read == 0 {
        if t.total == 0 {
            return None;
        }
        output = t.total;
    }
    Some(UsageRecord {
        title: String::new(),
        agent: AGENT.to_string(),
        project: "Gemini".to_string(),
        session_id: session_id.to_string(),
        timestamp_ms: ts,
        model: model.to_string(),
        reasoning_effort: String::new(),
        service_tier: None,
        input_tokens: input,
        output_tokens: output,
        cache_creation_5m: 0,
        cache_creation_1h: 0,
        cache_read_tokens: cache_read,
        cost_usd: None,
        dedup_key,
    })
}

pub fn parse_file(path: &Path) -> Vec<UsageRecord> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let file_stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let fallback_ts = util::mtime_ms(path);

    if path.extension().is_some_and(|e| e == "jsonl") {
        parse_jsonl(&content, &file_stem, fallback_ts)
    } else {
        let Ok(value) = serde_json::from_str::<Value>(&content) else {
            return Vec::new();
        };
        parse_session_value(&value, &file_stem, fallback_ts)
    }
}

/// Stateful JSONL stream: lines may update the sticky sessionId/model,
/// emit direct `type: "gemini"` events (deduped by id, last one wins),
/// or carry aggregate `stats` objects.
fn parse_jsonl(content: &str, file_stem: &str, fallback_ts: i64) -> Vec<UsageRecord> {
    let mut session: Option<String> = None;
    let mut model: Option<String> = None;
    let mut records: Vec<UsageRecord> = Vec::new();
    let mut snapshots = Vec::new();

    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(s) = util::get_str(&value, &["sessionId", "session_id"]) {
            if session.as_deref() != Some(s) {
                model = None;
            }
            session = Some(s.to_string());
        }
        if let Some(m) = util::get_str(&value, &["model"]) {
            model = Some(m.to_string());
        }
        let sid = session.clone().unwrap_or_else(|| file_stem.to_string());

        if value.get("type").and_then(Value::as_str) == Some("gemini") {
            let Some(tokens) = message_tokens(&value) else {
                continue;
            };
            let ts = value
                .get("timestamp")
                .or_else(|| value.get("created_at"))
                .and_then(util::ts_from_value)
                .unwrap_or(fallback_ts);
            let m = util::get_str(&value, &["model"])
                .map(str::to_string)
                .or_else(|| model.clone())
                .unwrap_or_else(|| "unknown".to_string());
            let id = util::get_str(&value, &["id"]).map(str::to_string);
            let dedup = id.as_ref().map(|i| format!("gemini:{sid}:{i}"));
            let Some(rec) = build_record(tokens, &m, &sid, ts, dedup) else {
                continue;
            };
            records.push(rec);
        } else if let Some(stats) = value
            .get("stats")
            .or_else(|| value.get("result").and_then(|r| r.get("stats")))
        {
            let ts = value
                .get("timestamp")
                .and_then(util::ts_from_value)
                .unwrap_or(fallback_ts);
            snapshots.extend(parse_stats(stats, model.as_deref(), &sid, ts));
        }
    }
    reconcile(records, snapshots)
}

/// Single-file JSON session: `messages` array, a bare direct event, or
/// an aggregate `stats` object.
fn parse_session_value(value: &Value, file_stem: &str, fallback_ts: i64) -> Vec<UsageRecord> {
    let session_id = util::get_str(value, &["sessionId", "session_id"])
        .map(str::to_string)
        .unwrap_or_else(|| file_stem.to_string());
    let session_ts = value
        .get("timestamp")
        .or_else(|| value.get("created_at"))
        .or_else(|| value.get("startTime"))
        .or_else(|| value.get("lastUpdated"))
        .and_then(util::ts_from_value)
        .unwrap_or(fallback_ts);
    let mut records = Vec::new();

    if let Some(messages) = value.get("messages").and_then(Value::as_array) {
        for (i, msg) in messages.iter().enumerate() {
            if msg.get("type").and_then(Value::as_str) != Some("gemini") {
                continue;
            }
            let Some(tokens) = message_tokens(msg) else {
                continue;
            };
            let ts = msg
                .get("timestamp")
                .or_else(|| msg.get("created_at"))
                .and_then(util::ts_from_value)
                .unwrap_or(session_ts);
            let model = util::get_str(msg, &["model"]).unwrap_or("unknown");
            let dedup = util::get_str(msg, &["id"])
                .map(|id| format!("gemini:{session_id}:{id}"))
                .or_else(|| Some(format!("gemini:{session_id}:msg{i}")));
            records.extend(build_record(tokens, model, &session_id, ts, dedup));
        }
    } else if value.get("type").and_then(Value::as_str) == Some("gemini") {
        if let Some(tokens) = message_tokens(value) {
            let model = util::get_str(value, &["model"]).unwrap_or("unknown");
            let dedup = util::get_str(value, &["id"]).map(|id| format!("gemini:{session_id}:{id}"));
            records.extend(build_record(tokens, model, &session_id, session_ts, dedup));
        }
    }
    let mut snapshots = Vec::new();
    if let Some(stats) = value
        .get("stats")
        .or_else(|| value.get("result").and_then(|r| r.get("stats")))
    {
        snapshots = parse_stats(
            stats,
            util::get_str(value, &["model"]),
            &session_id,
            session_ts,
        );
    }
    reconcile(records, snapshots)
}

// Streaming updates can repeat the same message many times. Keep the final
// version, then use the last cumulative snapshot only for missing models.
fn reconcile(messages: Vec<UsageRecord>, snapshots: Vec<UsageRecord>) -> Vec<UsageRecord> {
    let mut records = Vec::new();
    let mut by_id = HashMap::new();
    for message in messages {
        if let Some(key) = &message.dedup_key {
            let slot = *by_id.entry(key.clone()).or_insert(records.len());
            if slot < records.len() {
                records[slot] = message;
                continue;
            }
        }
        records.push(message);
    }
    let mut covered = HashSet::new();
    let mut detailed = HashSet::new();
    for record in &records {
        covered.insert((record.session_id.clone(), record.model.clone()));
        detailed.insert(record.session_id.clone());
    }
    for snapshot in snapshots.into_iter().rev() {
        if snapshot.model == "unknown" && detailed.contains(&snapshot.session_id) {
            continue;
        }
        if covered.insert((snapshot.session_id.clone(), snapshot.model.clone())) {
            records.push(snapshot);
        }
    }
    records
}

/// Aggregate stats: per-model token blocks under `stats.models`, else a
/// single block attributed to `model_hint`.
fn parse_stats(
    stats: &Value,
    model_hint: Option<&str>,
    session_id: &str,
    ts: i64,
) -> Vec<UsageRecord> {
    let mut records = Vec::new();
    if let Some(models) = stats.get("models").and_then(Value::as_object) {
        for (model, block) in models {
            let tokens = block
                .get("tokens")
                .and_then(parse_tokens)
                .or_else(|| parse_tokens(block));
            if let Some(t) = tokens {
                let dedup = format!("gemini:{session_id}:stats:{model}:{ts}");
                records.extend(build_record(t, model, session_id, ts, Some(dedup)));
            }
        }
    } else if let Some(t) = stats
        .get("tokens")
        .and_then(parse_tokens)
        .or_else(|| parse_tokens(stats))
    {
        let model = model_hint.unwrap_or("unknown");
        let dedup = format!("gemini:{session_id}:stats:{model}:{ts}");
        records.extend(build_record(t, model, session_id, ts, Some(dedup)));
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cached_prompt_is_disjoint_and_thinking_and_tools_count_once() {
        for tokens in [
            json!({"input":100, "output":8, "cached":60, "thoughts":7, "tool":5, "total":120}),
            json!({"input":40, "output":8, "cached":60, "thoughts":7, "tool":5, "total":120}),
            json!({"input":100, "output":8, "cached":60, "thoughts":7, "tool":5}),
        ] {
            let value = json!({"type":"gemini","model":"gemini-3.8-flash","tokens":tokens});
            let rows = parse_session_value(&value, "a", 1000);
            assert_eq!(rows.len(), 1);
            let r = &rows[0];
            assert_eq!(
                (
                    r.input_tokens,
                    r.output_tokens,
                    r.cache_read_tokens,
                    r.total_tokens()
                ),
                (45, 15, 60, 120)
            );
        }
    }

    #[test]
    fn repeated_messages_and_session_stats_are_not_extra_requests() {
        let line = |sid: &str, output| {
            json!({"sessionId":sid,"type":"gemini","id":"id","model":"m","tokens":{"input":10,"output":output}}).to_string()
        };
        let stats = |n| {
            json!({"sessionId":"a","stats":{"models":{"m":{"tokens":{"input":10,"output":3}},"other":{"tokens":{"input":n}}}}}).to_string()
        };
        let rows = parse_jsonl(
            &[
                line("a", 1),
                line("a", 2),
                line("a", 3),
                stats(5),
                stats(7),
                line("b", 4),
            ]
            .join("\n"),
            "f",
            1000,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter().map(UsageRecord::total_tokens).sum::<u64>(),
            13 + 14 + 7
        );
        assert_eq!(rows[1].session_id, "b");
    }

    #[test]
    fn session_messages_override_duplicate_summary_and_accept_api_metadata() {
        let value = json!({"messages":[{"type":"gemini","model":"m","usageMetadata":{
            "promptTokenCount":100,"cachedContentTokenCount":80,"candidatesTokenCount":10,
            "thoughtsTokenCount":2,"toolUsePromptTokenCount":3,"totalTokenCount":115
        }}],"stats":{"total_tokens":115}});
        let rows = parse_session_value(&value, "s", 1000);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].total_tokens(), 115);
        assert_eq!(rows[0].input_tokens, 23);
        assert_eq!(rows[0].output_tokens, 12);
    }
}
