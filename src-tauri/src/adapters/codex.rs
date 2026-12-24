use std::io::{self, BufRead, Seek};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::adapters::claude::parse_timestamp_ms;
use crate::adapters::util::JsonlReader;
use crate::types::UsageRecord;

pub const AGENT: &str = "codex";

#[derive(Debug, Deserialize)]
struct RawLine {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<RawPayload>,
}

impl RawLine {
    fn starts_agent_turn(&self) -> bool {
        self.kind.as_deref() == Some("inter_agent_communication_metadata")
            && self
                .payload
                .as_ref()
                .is_some_and(|p| p.trigger_turn != Some(false))
    }
}

#[derive(Debug, Deserialize)]
struct RawPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    info: Option<RawInfo>,
    id: Option<String>,
    thread_id: Option<String>,
    response_id: Option<String>,
    usage: Option<RawTokenUsage>,
    subagent_history_start_ordinal: Option<usize>,
    trigger_turn: Option<bool>,
    thread_settings: Option<RawThreadSettings>,
    service_tier: Option<String>,
    model: Option<String>,
    model_name: Option<String>,
    thread_source: Option<String>,
    source: Option<serde_json::Value>,
    multi_agent_version: Option<String>,
    effort: Option<String>,
    reasoning_effort: Option<String>,
    collaboration_mode: Option<RawCollaborationMode>,
}

#[derive(Debug, Deserialize)]
struct RawThreadSettings {
    service_tier: Option<String>,
}

fn service_tier(value: &str) -> Option<&'static str> {
    match value {
        "default" | "standard" => Some("default"),
        "fast" | "priority" => Some("priority"),
        "ultrafast" => Some("ultrafast"),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct RawCollaborationMode {
    settings: Option<RawCollaborationSettings>,
}

#[derive(Debug, Deserialize)]
struct RawCollaborationSettings {
    model: Option<String>,
    reasoning_effort: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawInfo {
    model: Option<String>,
    service_tier: Option<String>,
    reasoning_effort: Option<String>,
    last_token_usage: Option<RawTokenUsage>,
    /// Cumulative session totals; older Codex versions only write this,
    /// so per-turn usage is derived as the delta from the previous event.
    total_token_usage: Option<RawTokenUsage>,
}

#[derive(Debug, Clone, Copy, Deserialize, Default)]
struct RawTokenUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cached_input_tokens: u64,
    #[serde(default)]
    cache_write_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    reasoning_output_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
}

/// A cumulative snapshot identifies progress; `last_token_usage`, when
/// present, is the authoritative size of that request. A resumed rollout
/// can start with historical totals or temporarily restore a smaller total.
#[derive(Default)]
struct UsageTracker {
    totals: Option<RawTokenUsage>,
    // Requests already billed while cumulative snapshots were unavailable.
    // Account for them when the next snapshot arrives, including an echo of
    // the last request rather than a new model call.
    pending: RawTokenUsage,
}

impl UsageTracker {
    fn observe(
        &mut self,
        totals: Option<RawTokenUsage>,
        last: Option<RawTokenUsage>,
    ) -> Option<RawTokenUsage> {
        let Some(total) = totals else {
            let usage = last?;
            self.pending = add_usage(self.pending, usage);
            return Some(usage);
        };
        // A zero snapshot is restoration metadata, not a new request or a
        // reliable reset baseline. It may even carry the previous last usage.
        if total.input_tokens == 0 && total.output_tokens == 0 {
            return None;
        }

        let previous = self
            .totals
            .map(|previous| add_usage(previous, self.pending))
            .or_else(|| {
                (self.pending.input_tokens != 0 || self.pending.output_tokens != 0)
                    .then_some(self.pending)
            });
        self.totals = Some(total);
        self.pending = RawTokenUsage::default();

        // Terminal/rate-limit events can repeat a snapshot at a new timestamp.
        // Cache/reasoning metadata alone is not another billable model call;
        // reasoning tokens are already included in output_tokens.
        if previous.is_some_and(|previous| {
            total.input_tokens == previous.input_tokens
                && total.output_tokens == previous.output_tokens
        }) {
            return None;
        }
        if let Some(usage) = last {
            return Some(usage);
        }

        // Legacy logs contain only cumulative usage. Preserve their initial
        // usage and subsequent deltas, including genuine counter resets.
        Some(subtract_usage(&total, previous.as_ref()))
    }
}

fn add_usage(a: RawTokenUsage, b: RawTokenUsage) -> RawTokenUsage {
    RawTokenUsage {
        input_tokens: a.input_tokens.saturating_add(b.input_tokens),
        cached_input_tokens: a.cached_input_tokens.saturating_add(b.cached_input_tokens),
        cache_write_input_tokens: a
            .cache_write_input_tokens
            .saturating_add(b.cache_write_input_tokens),
        output_tokens: a.output_tokens.saturating_add(b.output_tokens),
        reasoning_output_tokens: a
            .reasoning_output_tokens
            .saturating_add(b.reasoning_output_tokens),
        total_tokens: a.total_tokens.saturating_add(b.total_tokens),
    }
}

/// 发现所有 Codex home 目录：
/// 1. $CODEX_HOME 环境变量（逗号分隔，兼容 ccusage）
/// 2. 默认 ~/.codex 加上同级的 `.codex{-_.}*` 克隆目录（多账号场景）
fn codex_homes() -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = Vec::new();
    if let Ok(raw) = std::env::var("CODEX_HOME") {
        for part in raw.split(',') {
            let part = part.trim();
            if !part.is_empty() {
                bases.push(PathBuf::from(part));
            }
        }
    } else if let Some(home) = dirs::home_dir() {
        bases.push(home.join(".codex"));
        if let Ok(read) = std::fs::read_dir(&home) {
            for entry in read.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                // 同级 .codex-xxx / .codex_xxx / .codex.xxx 克隆目录
                let is_clone = name
                    .strip_prefix(".codex")
                    .is_some_and(|rest| rest.starts_with(['-', '_', '.']));
                if is_clone && path.join("sessions").is_dir() {
                    bases.push(path);
                }
            }
        }
    }
    bases.sort();
    bases.dedup();
    bases
}

/// 主 Codex home：配置改写（provider / auth.json 切换）的唯一目标。
/// 与扫描用的 `codex_homes()` 不同 —— 那份会排序去重并带上克隆目录，
/// 这里必须取 $CODEX_HOME 的第一项，没有则回落 ~/.codex。
pub fn primary_home() -> PathBuf {
    if let Ok(raw) = std::env::var("CODEX_HOME") {
        if let Some(first) = raw.split(',').map(str::trim).find(|part| !part.is_empty()) {
            return PathBuf::from(first);
        }
    }
    dirs::home_dir()
        .map(|home| home.join(".codex"))
        .unwrap_or_else(|| PathBuf::from(".codex"))
}

/// Codex usage dirs: `sessions/` plus `archived_sessions/` (ccusage
/// scans both) under every Codex home.
pub fn data_dirs() -> Vec<PathBuf> {
    codex_homes()
        .iter()
        .flat_map(|base| [base.join("sessions"), base.join("archived_sessions")])
        .filter(|p| p.is_dir())
        .collect()
}

pub fn collect_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in data_dirs() {
        collect_jsonl(&dir, &mut files);
    }
    files
}

/// Older Codex logs omit the service tier; ccusage detects it
/// from `service_tier = "fast" | "priority"` in the Codex config.toml.
/// Because the rollout carries no historical tier, the scanner samples
/// this at scan time and records it on a timeline (see `db::scan_all`),
/// so a later config change no longer re-prices past usage. This reads
/// the *current* config fresh on every call — no process-wide caching.
pub fn config_fast_tier() -> bool {
    detect_fast_tier()
}

/// 遍历所有 Codex home 的 config.toml，任一含 fast/priority 即启用 fast tier。
/// 旧实现仅检查单个 home，Windows 上因路径差异可能漏检。
fn detect_fast_tier() -> bool {
    codex_homes().into_iter().any(|base| {
        let config = base.join("config.toml");
        let Ok(content) = std::fs::read_to_string(config) else {
            return false;
        };
        config_has_fast_tier(&content)
    })
}

/// 检查 config.toml 内容是否包含 `service_tier = "fast"` 或 `"priority"`。
fn config_has_fast_tier(content: &str) -> bool {
    content.lines().any(|line| {
        // 去除行内注释后解析 key = value
        let setting = line.split('#').next().unwrap_or_default().trim();
        let Some((key, value)) = setting.split_once('=') else {
            return false;
        };
        key.trim() == "service_tier"
            && matches!(value.trim().trim_matches(['"', '\'']), "fast" | "priority")
    })
}

fn collect_jsonl(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl(&path, files);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            files.push(path);
        }
    }
}

/// 新日志用独立响应计量，旧日志从 token_count 还原请求。
pub fn parse_file(path: &Path) -> Vec<UsageRecord> {
    try_parse_file(path).unwrap_or_default()
}

pub(crate) fn try_parse_file(path: &Path) -> std::io::Result<Vec<UsageRecord>> {
    let session_id = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    parse_reader(JsonlReader::open(path)?, &session_id)
}

#[cfg(test)]
fn parse_content(content: &str, session_id: &str) -> Vec<UsageRecord> {
    parse_reader(
        JsonlReader::new(io::Cursor::new(content)).unwrap(),
        session_id,
    )
    .unwrap()
}

/// 只读取外层线程的元数据。子代理可能包含父线程的 session_meta。
fn session_metadata(
    reader: &mut JsonlReader<impl BufRead + Seek>,
) -> io::Result<Option<RawPayload>> {
    while let Some(line) = reader.next_line()? {
        if let Ok(raw) = serde_json::from_str::<RawLine>(line) {
            if raw.kind.as_deref() == Some("session_meta") {
                return Ok(raw.payload);
            }
        }
    }
    Ok(None)
}

fn has_agent_turn(
    reader: &mut JsonlReader<impl BufRead + Seek>,
    history_start: usize,
) -> io::Result<bool> {
    reader.rewind()?;
    for ordinal in 0.. {
        let Some(line) = reader.next_line()? else {
            break;
        };
        if ordinal >= history_start
            && line.contains("inter_agent_communication_metadata")
            && serde_json::from_str::<RawLine>(line).is_ok_and(|raw| raw.starts_agent_turn())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 子代理计量需要预读线程归属和通信边界，避免把继承的父任务历史计入本轮。
fn parse_reader(
    mut reader: JsonlReader<impl BufRead + Seek>,
    session_id: &str,
) -> io::Result<Vec<UsageRecord>> {
    let session_meta = session_metadata(&mut reader)?;
    let is_spawned_thread = session_meta
        .as_ref()
        .and_then(|meta| meta.source.as_ref())
        .and_then(|source| source.get("subagent"))
        .is_some_and(|subagent| subagent.get("thread_spawn").is_some());
    let is_subagent_rollout = is_spawned_thread
        || session_meta
            .as_ref()
            .is_some_and(|meta| meta.thread_source.as_deref() == Some("subagent"));
    let thread_id = session_meta.as_ref().and_then(|meta| meta.id.as_deref());
    // 位置从文件首行（序号 0）开始数。自动审查线程可能先写入旧轮次的
    // compacted / turn_context / token_count，再开始自己的设置及任务。
    let history_start = session_meta
        .as_ref()
        .and_then(|meta| meta.subagent_history_start_ordinal)
        .unwrap_or(0);
    // v2 派生线程在首条启动消息到来前可能已被扫描。v1 和独立审查
    // 线程没有启动消息，保留旧日志的计量方式。
    let uses_communication_protocol = session_meta
        .as_ref()
        .is_some_and(|meta| meta.multi_agent_version.as_deref() != Some("v1"));
    let wait_for_message = (is_spawned_thread && uses_communication_protocol)
        || (is_subagent_rollout && has_agent_turn(&mut reader, history_start)?);
    reader.rewind()?;
    let mut records = Vec::new();
    let mut meta = SessionMeta::default();
    let mut started = !wait_for_message;
    let mut current_model = session_meta
        .as_ref()
        .and_then(|m| m.model.clone().or_else(|| m.model_name.clone()));
    let mut current_effort = None;
    let mut thread_tier = None;
    let mut turn_tier = None;
    let mut usage_tracker = UsageTracker::default();
    let mut responses = std::collections::HashSet::new();
    let mut has_request_usage = false;
    for ordinal in 0.. {
        let Some(line) = reader.next_line()? else {
            break;
        };
        meta.observe(line);
        let Ok(raw) = serde_json::from_str::<RawLine>(line) else {
            continue;
        };
        if ordinal >= history_start && raw.starts_agent_turn() {
            started = true;
            continue;
        }
        let kind = raw.kind.as_deref();
        let Some(payload) = raw.payload else { continue };
        let event = payload.kind.as_deref();
        // 历史快照仍是旧格式累计差分的基线，但不能改变当前线程的档位或开启计费。
        if ordinal < history_start {
            if kind == Some("event_msg") && event == Some("token_count") {
                if let Some(info) = payload.info {
                    usage_tracker.observe(info.total_token_usage, info.last_token_usage);
                }
            }
            continue;
        }
        if thread_id
            .zip(payload.thread_id.as_deref())
            .is_some_and(|(owner, source)| owner != source)
        {
            continue;
        }
        if kind == Some("event_msg") && event == Some("thread_settings_applied") {
            thread_tier = payload
                .thread_settings
                .and_then(|s| s.service_tier)
                .as_deref()
                .and_then(service_tier);
            continue;
        }
        if kind == Some("event_msg") && event == Some("task_started") {
            has_request_usage = false;
            turn_tier = None;
            continue;
        }
        if kind == Some("turn_context") {
            let settings = payload.collaboration_mode.and_then(|m| m.settings);
            if let Some(model) = payload
                .model
                .or(payload.model_name)
                .or_else(|| settings.as_ref().and_then(|s| s.model.clone()))
                .filter(|m| !m.is_empty())
            {
                current_model = Some(model);
            }
            current_effort = payload
                .effort
                .filter(|e| !e.is_empty())
                .or(payload.reasoning_effort)
                .or_else(|| settings.and_then(|s| s.reasoning_effort))
                .filter(|e| !e.is_empty());
            turn_tier = payload.service_tier.as_deref().and_then(service_tier);
            has_request_usage = false;
            continue;
        }

        if kind != Some("token_usage_record")
            && !(kind == Some("event_msg") && event == Some("token_count"))
        {
            continue;
        }
        let timestamp = raw.timestamp.as_deref().and_then(parse_timestamp_ms);
        // 仅本线程、带响应 ID 的真实用量优先。其后的 token_count 是
        // 汇总回显，可能延迟或只更新上下文长度，不能作为另一次请求。
        let mut tier = payload
            .service_tier
            .as_deref()
            .and_then(service_tier)
            .or(turn_tier)
            .or(thread_tier);
        let mut model = payload.model.or(payload.model_name);
        let mut effort = payload.reasoning_effort.or(payload.effort);
        let mut response = None;
        let usage = if kind == Some("token_usage_record") {
            if !started || timestamp.is_none() {
                continue;
            }
            let (Some(id), Some(usage)) = (
                payload.response_id.filter(|id| !id.is_empty()),
                payload.usage,
            ) else {
                continue;
            };
            if usage.input_tokens == 0 && usage.output_tokens == 0 {
                continue;
            }
            has_request_usage = true;
            if !responses.insert(id.clone()) {
                continue;
            }
            // A later legacy turn may resume with totals only, even if this
            // request's token_count never arrived.
            usage_tracker.observe(None, Some(usage));
            response = Some(id);
            usage
        } else {
            let Some(info) = payload.info else { continue };
            let usage = usage_tracker.observe(
                info.total_token_usage,
                if has_request_usage {
                    None
                } else {
                    info.last_token_usage
                },
            );
            if !started || has_request_usage {
                continue;
            }
            let Some(usage) = usage else { continue };
            tier = info.service_tier.as_deref().and_then(service_tier).or(tier);
            model = info.model.or(model);
            effort = info.reasoning_effort.or(effort);
            usage
        };
        let Some(ts) = timestamp else { continue };
        if usage.input_tokens == 0 && usage.output_tokens == 0 {
            continue;
        }
        let model = model
            .filter(|m| !m.is_empty())
            .or_else(|| current_model.clone())
            .unwrap_or_else(|| "gpt-5".to_string());
        // Input includes both cache reads and writes. Normalize to disjoint
        // billing buckets, clamping malformed counters to the input total.
        // https://developers.openai.com/api/docs/guides/prompt-caching
        let cached = usage.cached_input_tokens.min(usage.input_tokens);
        let written = usage
            .cache_write_input_tokens
            .min(usage.input_tokens - cached);
        let fresh_input = usage.input_tokens - cached - written;
        // 不同响应即使同毫秒、用量相同也要各计一次。旧日志才用内容键。
        let dedup_key = response
            .map(|id| format!("codex:response:{id}"))
            .unwrap_or_else(|| {
                format!(
                    "codex:{}:{}:{}:{}:{}:{}:{}",
                    ts,
                    model,
                    usage.input_tokens,
                    cached,
                    written,
                    usage.output_tokens,
                    usage.reasoning_output_tokens
                )
            });
        records.push(UsageRecord {
            title: String::new(),
            agent: AGENT.to_string(),
            project: String::new(),
            session_id: session_id.to_string(),
            timestamp_ms: ts,
            model,
            reasoning_effort: effort
                .or_else(|| current_effort.clone())
                .unwrap_or_default(),
            service_tier: tier,
            input_tokens: fresh_input,
            output_tokens: usage.output_tokens,
            // The shared field also stores unsplit cache creation, not a
            // claim that Codex uses a five-minute cache lifetime.
            cache_creation_5m: written,
            cache_creation_1h: 0,
            cache_read_tokens: cached,
            cost_usd: None,
            dedup_key: Some(dedup_key),
        });
    }
    let (project, title) = meta.finish();
    for rec in &mut records {
        rec.project.clone_from(&project);
        rec.title.clone_from(&title);
    }
    Ok(records)
}

/// 项目和首条真实用户消息可能晚于第一条用量出现，扫描结束后统一补齐。
#[derive(Default)]
struct SessionMeta {
    project: String,
    title: String,
}

impl SessionMeta {
    fn observe(&mut self, line: &str) {
        let project = self.project.is_empty() && line.contains(r#""cwd""#);
        let prompt =
            self.title.is_empty() && line.contains(r#""role""#) && line.contains(r#""user""#);
        if !project && !prompt {
            return;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            return;
        };
        if self.project.is_empty() && v.get("type").and_then(|t| t.as_str()) == Some("session_meta")
        {
            if let Some(cwd) = v.pointer("/payload/cwd").and_then(|c| c.as_str()) {
                self.project = Path::new(cwd)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
            }
        }
        if self.title.is_empty()
            && v.pointer("/payload/role").and_then(|r| r.as_str()) == Some("user")
        {
            if let Some(blocks) = v.pointer("/payload/content").and_then(|c| c.as_array()) {
                let text = blocks
                    .iter()
                    .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("input_text"))
                    .and_then(|b| b.get("text").and_then(|t| t.as_str()));
                if let Some(t) = text.and_then(super::util::clean_title) {
                    self.title = t;
                }
            }
        }
    }

    fn finish(self) -> (String, String) {
        let project = if self.project.is_empty() {
            "Codex CLI".to_string()
        } else {
            self.project
        };
        (project, self.title)
    }
}

/// Legacy cumulative-only usage. Reset each counter independently so a
/// cache/output counter reset cannot bill the whole historical input again.
fn subtract_usage(total: &RawTokenUsage, previous: Option<&RawTokenUsage>) -> RawTokenUsage {
    let Some(prev) = previous else { return *total };
    let delta = |current: u64, previous: u64| current.checked_sub(previous).unwrap_or(current);
    RawTokenUsage {
        input_tokens: delta(total.input_tokens, prev.input_tokens),
        cached_input_tokens: delta(total.cached_input_tokens, prev.cached_input_tokens),
        cache_write_input_tokens: delta(
            total.cache_write_input_tokens,
            prev.cache_write_input_tokens,
        ),
        output_tokens: delta(total.output_tokens, prev.output_tokens),
        reasoning_output_tokens: delta(total.reasoning_output_tokens, prev.reasoning_output_tokens),
        total_tokens: delta(total.total_tokens, prev.total_tokens),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract_meta(content: &str) -> (String, String) {
        let mut meta = SessionMeta::default();
        for line in content.lines() {
            meta.observe(line);
        }
        meta.finish()
    }

    fn cache_usage_event(timestamp: u64, info: serde_json::Value) -> String {
        serde_json::json!({
            "timestamp": format!("2026-09-07T00:00:{timestamp:02}Z"),
            "type": "event_msg",
            "payload": {"type": "token_count", "info": info}
        })
        .to_string()
    }

    fn resume_usage(input: u64, output: u64) -> serde_json::Value {
        serde_json::json!({"input_tokens": input, "output_tokens": output,
            "total_tokens": input + output})
    }

    fn resume_event(day: u32, second: u32, info: serde_json::Value) -> String {
        serde_json::json!({
            "timestamp": format!("2026-10-{day:02}T09:00:{second:02}Z"),
            "type": "event_msg",
            "payload": {"type": "token_count", "info": info}
        })
        .to_string()
    }

    #[test]
    fn resumed_first_snapshot_bills_only_last_usage_on_its_original_day() {
        let last = resume_usage(1000, 100);
        let resumed = resume_event(
            23,
            1,
            serde_json::json!({
                "total_token_usage": resume_usage(1_001_000, 100_100),
                "last_token_usage": last
            }),
        );
        for prefix in [
            String::new(),
            resume_event(
                22,
                1,
                serde_json::json!({
                    "last_token_usage": resume_usage(1_000_000, 100_000)
                }),
            ),
        ] {
            let content = format!("{prefix}\n{resumed}");
            let rows = parse_content(&content, "resumed");
            let today = parse_timestamp_ms("2026-10-23T00:00:00Z").unwrap();
            let today_rows: Vec<_> = rows
                .iter()
                .filter(|row| row.timestamp_ms >= today)
                .collect();
            assert_eq!(today_rows.len(), 1);
            assert_eq!(today_rows[0].total_tokens(), 1100);
            assert_eq!(
                today_rows[0].timestamp_ms,
                parse_timestamp_ms("2026-10-23T09:00:01Z").unwrap()
            );
            if !prefix.is_empty() {
                assert_eq!(rows[0].total_tokens(), 1_100_000);
                assert!(rows[0].timestamp_ms < today);
            }
        }
    }

    #[test]
    fn zero_restore_snapshots_never_rebill_history_or_stale_last_usage() {
        let history = resume_usage(1_000_000, 100_000);
        // Both modern and cumulative-only logs can have a zero restoration
        // snapshot. A stale last request on that snapshot is not new usage.
        for with_last in [false, true] {
            let mut next = serde_json::json!({
                "total_token_usage": resume_usage(1_001_000, 100_100)
            });
            if with_last {
                next["last_token_usage"] = resume_usage(1000, 100);
            }
            let content = [
                resume_event(22, 1, serde_json::json!({"total_token_usage": history})),
                resume_event(
                    23,
                    1,
                    serde_json::json!({
                        "total_token_usage": resume_usage(0, 0), "last_token_usage": history
                    }),
                ),
                resume_event(23, 2, next.clone()),
                resume_event(23, 3, next),
            ]
            .join("\n");
            let rows = parse_content(&content, "zero-restore");
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].total_tokens(), 1_100_000);
            assert_eq!(rows[1].total_tokens(), 1100);
        }
    }

    #[test]
    fn nonzero_rollback_then_restored_history_uses_each_last_request_once() {
        let content = [
            resume_event(
                22,
                1,
                serde_json::json!({
                    "total_token_usage": resume_usage(1_000_000, 100_000)
                }),
            ),
            resume_event(
                23,
                1,
                serde_json::json!({
                    "total_token_usage": resume_usage(500, 50),
                    "last_token_usage": resume_usage(500, 50)
                }),
            ),
            resume_event(
                23,
                2,
                serde_json::json!({
                    "total_token_usage": resume_usage(1_001_500, 100_150),
                    "last_token_usage": resume_usage(1000, 100)
                }),
            ),
        ]
        .join("\n");
        let rows = parse_content(&content, "rollback");
        assert_eq!(
            rows.iter()
                .skip(1)
                .map(UsageRecord::total_tokens)
                .sum::<u64>(),
            1650
        );
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn genuine_reset_keeps_requests_below_and_above_previous_totals() {
        for input in [50, 150] {
            let content = [
                resume_event(
                    22,
                    1,
                    serde_json::json!({
                        "total_token_usage": resume_usage(100, 10)
                    }),
                ),
                resume_event(
                    23,
                    1,
                    serde_json::json!({
                        "total_token_usage": resume_usage(0, 0)
                    }),
                ),
                resume_event(
                    23,
                    2,
                    serde_json::json!({
                        "total_token_usage": resume_usage(input, 5),
                        "last_token_usage": resume_usage(input, 5)
                    }),
                ),
                resume_event(
                    23,
                    3,
                    serde_json::json!({
                        "total_token_usage": resume_usage(input * 2, 10),
                        "last_token_usage": resume_usage(input, 5)
                    }),
                ),
            ]
            .join("\n");
            let rows = parse_content(&content, "real-reset");
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[1].total_tokens(), input + 5);
            // Identical per-request sizes are still distinct real requests.
            assert_eq!(rows[2].total_tokens(), input + 5);
        }
    }

    #[test]
    fn last_only_requests_are_not_billed_again_when_totals_return() {
        for initial_total in [None, Some(resume_usage(100, 10))] {
            let content = [
                resume_event(22, 1, serde_json::json!({
                    "total_token_usage": initial_total, "last_token_usage": resume_usage(100, 10)
                })),
                resume_event(23, 1, serde_json::json!({"last_token_usage": resume_usage(50, 5)})),
                resume_event(23, 2, serde_json::json!({
                    "total_token_usage": resume_usage(150, 15), "last_token_usage": resume_usage(50, 5)
                })),
                resume_event(23, 3, serde_json::json!({"total_token_usage": resume_usage(180, 18)})),
            ].join("\n");
            let rows = parse_content(&content, "mixed-usage");
            assert_eq!(rows.len(), 3);
            assert_eq!(
                rows.iter()
                    .map(UsageRecord::total_tokens)
                    .collect::<Vec<_>>(),
                [110, 55, 33]
            );
        }
    }

    #[test]
    fn terminal_cache_metadata_update_is_not_another_request() {
        let content = [
            resume_event(23, 1, serde_json::json!({
                "total_token_usage": resume_usage(100, 10), "last_token_usage": resume_usage(100, 10)
            })),
            resume_event(23, 2, serde_json::json!({
                "total_token_usage": {"input_tokens": 100, "output_tokens": 10, "cached_input_tokens": 80},
                "last_token_usage": {"input_tokens": 100, "output_tokens": 10, "cached_input_tokens": 80}
            })),
            resume_event(23, 3, serde_json::json!({
                "total_token_usage": {"input_tokens": 150, "output_tokens": 15, "cached_input_tokens": 100}
            })),
        ].join("\n");
        let rows = parse_content(&content, "metadata-only");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].total_tokens(), 55);
        assert_eq!(rows[1].cache_read_tokens, 20);
    }

    #[test]
    fn cumulative_only_reset_preserves_new_usage_without_rebilling_other_counters() {
        let content = [
            resume_event(
                22,
                1,
                serde_json::json!({"total_token_usage": {
                    "input_tokens": 1000, "output_tokens": 100, "cache_write_input_tokens": 800
                }}),
            ),
            resume_event(
                23,
                1,
                serde_json::json!({"total_token_usage": {
                    "input_tokens": 1100, "output_tokens": 110, "cache_write_input_tokens": 20
                }}),
            ),
            resume_event(
                23,
                2,
                serde_json::json!({"total_token_usage": resume_usage(50, 5)}),
            ),
            resume_event(
                23,
                3,
                serde_json::json!({"total_token_usage": resume_usage(80, 8)}),
            ),
        ]
        .join("\n");
        let rows = parse_content(&content, "legacy-reset");
        assert_eq!(
            rows.iter()
                .map(UsageRecord::total_tokens)
                .collect::<Vec<_>>(),
            [1100, 110, 55, 33]
        );
        assert_eq!(rows[1].cache_creation_5m, 20);
    }

    #[test]
    fn cache_writes_are_disjoint_billed_once_and_differenced() {
        let first = serde_json::json!({"input_tokens": 1000, "cached_input_tokens": 600,
            "cache_write_input_tokens": 300, "output_tokens": 100,
            "reasoning_output_tokens": 40, "total_tokens": 1100});
        let second = serde_json::json!({"input_tokens": 2000, "cached_input_tokens": 1300,
            "cache_write_input_tokens": 500, "output_tokens": 150,
            "reasoning_output_tokens": 60, "total_tokens": 2150});
        let content = [
            cache_usage_event(1, serde_json::json!({"total_token_usage": first})),
            cache_usage_event(2, serde_json::json!({"total_token_usage": first})),
            cache_usage_event(3, serde_json::json!({"total_token_usage": second})),
        ]
        .join("\n");
        let records = parse_content(&content, "cache-test");
        assert_eq!(records.len(), 2);
        assert_eq!(
            (
                records[0].input_tokens,
                records[0].cache_read_tokens,
                records[0].cache_creation_5m,
                records[0].output_tokens
            ),
            (100, 600, 300, 100)
        );
        assert_eq!(
            (
                records[1].input_tokens,
                records[1].cache_read_tokens,
                records[1].cache_creation_5m,
                records[1].output_tokens
            ),
            (100, 700, 200, 50)
        );
        assert_eq!(
            records.iter().map(UsageRecord::total_tokens).sum::<u64>(),
            2150
        );
        let prices = crate::pricing::PricingMap::load(None);
        let pricing = prices.resolve("gpt-5.6-sol").unwrap();
        let cost = crate::cost::calculate_cost_with(&records[0], &pricing);
        // $4 input, $0.4 read, $5 write, $20 output per million.
        assert!((cost - 0.00414).abs() < 1e-12);
    }

    #[test]
    fn cache_write_counter_reset_uses_last_usage() {
        let content = [
            cache_usage_event(
                1,
                serde_json::json!({"total_token_usage": {
                "input_tokens": 100, "cache_write_input_tokens": 80, "total_tokens": 100}}),
            ),
            cache_usage_event(
                2,
                serde_json::json!({"total_token_usage": {
                "input_tokens": 200, "cache_write_input_tokens": 20, "total_tokens": 200},
                "last_token_usage": {"input_tokens": 50, "cache_write_input_tokens": 20,
                    "total_tokens": 50}}),
            ),
        ]
        .join("\n");
        let records = parse_content(&content, "cache-reset");
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].input_tokens, 30);
        assert_eq!(records[1].cache_creation_5m, 20);
        assert_eq!(records[1].total_tokens(), 50);
    }

    #[test]
    fn cache_writes_support_last_usage_and_clamp_invalid_counts() {
        for (read, write, expected) in [
            (30, 10, (10, 30, 10)),
            (30, 100, (0, 30, 20)),
            (100, 100, (0, 50, 0)),
            (0, 0, (50, 0, 0)),
        ] {
            let content = cache_usage_event(
                1,
                serde_json::json!({"last_token_usage": {
                "input_tokens": 50, "cached_input_tokens": read,
                "cache_write_input_tokens": write, "output_tokens": 5}}),
            );
            let records = parse_content(&content, "cache-last");
            assert_eq!(records.len(), 1);
            let r = &records[0];
            assert_eq!(
                (r.input_tokens, r.cache_read_tokens, r.cache_creation_5m),
                expected
            );
            assert_eq!(r.total_tokens(), 55);
        }
    }

    #[test]
    fn guardian_resume_skips_old_snapshot_even_before_own_task_is_written() {
        let mut lines = vec![
            r#"{"type":"session_meta","payload":{"id":"review","source":{"subagent":{"other":"guardian"}},"thread_source":"subagent","subagent_history_start_ordinal":5}}"#.to_string(),
            r#"{"type":"compacted","payload":{}}"#.into(),
            r#"{"type":"world_state","payload":{}}"#.into(),
            r#"{"type":"turn_context","payload":{"model":"codex-auto-review","effort":"high"}}"#.into(),
            resume_event(22, 1, serde_json::json!({
                "total_token_usage":resume_usage(10000,500), "last_token_usage":resume_usage(400,40)
            })),
        ];
        assert!(parse_content(&lines.join("\n"), "review").is_empty());
        lines.extend([
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"review","thread_settings":{"service_tier":"default"}}}"#.into(),
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#.into(),
            r#"{"type":"turn_context","payload":{"model":"codex-auto-review","effort":"low"}}"#.into(),
            resume_event(23, 1, serde_json::json!({"total_token_usage":resume_usage(10040,502)})),
        ]);
        let rows = parse_content(&lines.join("\n"), "review");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].total_tokens(), 42);
        assert_eq!(rows[0].reasoning_effort, "low");
        assert_eq!(rows[0].service_tier, Some("default"));
    }

    #[test]
    fn nested_spawn_ignores_inherited_and_non_trigger_messages() {
        let content = r#"
{"type":"session_meta","payload":{"id":"child","source":{"subagent":{"thread_spawn":{"depth":2}}},"subagent_history_start_ordinal":3}}
{"type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}
{"type":"inter_agent_communication_metadata","payload":{"trigger_turn":false}}
{"timestamp":"2026-12-14T10:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100000}}}}
{"type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}
{"timestamp":"2026-12-14T10:00:01Z","type":"token_usage_record","payload":{"thread_id":"parent","response_id":"a","usage":{"input_tokens":90000}}}
{"timestamp":"2026-12-14T10:00:02Z","type":"token_usage_record","payload":{"thread_id":"child","response_id":"b","usage":{"input_tokens":40,"output_tokens":2}}}
"#;
        let rows = parse_content(content.trim(), "child");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].total_tokens(), 42);
    }

    #[test]
    fn responses_outweigh_stale_summaries_and_legacy_turns_still_work() {
        let content = r#"
{"type":"session_meta","payload":{"id":"root"}}
{"type":"turn_context","payload":{"model":"base","effort":"max"}}
{"timestamp":"2026-12-14T10:00:00Z","type":"token_usage_record","payload":{"thread_id":"root","model":"actual","response_id":"a","usage":{"input_tokens":100,"output_tokens":3}}}
{"timestamp":"2026-12-14T10:00:00Z","type":"token_usage_record","payload":{"thread_id":"root","response_id":"b","usage":{"input_tokens":100,"output_tokens":3}}}
{"timestamp":"2026-12-14T10:00:01Z","type":"token_usage_record","payload":{"thread_id":"root","response_id":"b","usage":{"input_tokens":100,"output_tokens":3}}}
{"timestamp":"2026-12-14T10:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"output_tokens":3}}}}
{"type":"turn_context","payload":{"model":"next"}}
{"timestamp":"2026-12-15T10:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":250,"output_tokens":7}}}}
"#;
        let rows = parse_content(content, "root");
        assert_eq!(
            rows.iter()
                .map(UsageRecord::total_tokens)
                .collect::<Vec<_>>(),
            [103, 103, 51]
        );
        assert_ne!(rows[0].dedup_key, rows[1].dedup_key);
        assert_eq!(rows[0].model, "actual");
        assert_eq!(rows[1].model, "base");
        assert_eq!(rows[2].model, "next");
        assert_eq!(rows[2].reasoning_effort, "");
    }

    #[test]
    fn settings_and_request_overrides_are_scoped_to_the_owning_thread_and_turn() {
        let content = r#"
{"type":"session_meta","payload":{"id":"root"}}
{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"root","thread_settings":{"service_tier":"priority"}}}
{"type":"turn_context","payload":{"model":"base","effort":"high"}}
{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"child","thread_settings":{"service_tier":"default"}}}
{"type":"event_msg","payload":{"type":"collab_agent_spawn_end","model":"child-model","reasoning_effort":"low"}}
{"timestamp":"2026-12-14T10:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"model":"override","last_token_usage":{"input_tokens":3}}}}
{"timestamp":"2026-12-14T10:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":5}}}}
{"type":"turn_context","payload":{"collaboration_mode":{"settings":{"model":"new","reasoning_effort":"xhigh"}},"service_tier":"ultrafast"}}
{"timestamp":"2026-12-14T10:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":7}}}}
{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"root","thread_settings":{"service_tier":"default"}}}
{"type":"turn_context","payload":{"model":"new","reasoning_effort":"low"}}
{"timestamp":"2026-12-14T10:00:03Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":11}}}}
"#;
        let rows = parse_content(content, "root");
        let labels: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r.model.as_str(),
                    r.reasoning_effort.as_str(),
                    r.service_tier,
                )
            })
            .collect();
        assert_eq!(
            labels,
            [
                ("override", "high", Some("priority")),
                ("base", "high", Some("priority")),
                ("new", "xhigh", Some("ultrafast")),
                ("new", "low", Some("default")),
            ]
        );
    }

    /// Sanitized counters from a real 2026-08-21 parent/child rollout.
    #[test]
    fn real_spawn_snapshot_bills_only_the_child_request() {
        let content = include_str!("../../tests/fixtures/codex-spawn-inherited-usage.jsonl");
        let before_boundary = content.lines().take(3).collect::<Vec<_>>().join("\n");
        assert!(parse_content(&before_boundary, "child").is_empty());
        let records = parse_content(content, "child");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].input_tokens, 19555);
        assert_eq!(records[0].cache_read_tokens, 6912);
        assert_eq!(records[0].output_tokens, 407);
        assert_eq!(records[0].total_tokens(), 26874);
    }

    #[test]
    fn spawned_thread_never_bills_partial_inherited_history() {
        let mut lines = vec![
            r#"{"type":"session_meta","payload":{"thread_source":"subagent","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent","depth":1}}}}}"#.to_string(),
            r#"{"type":"session_meta","payload":{"thread_source":"user"}}"#.to_string(),
            r#"{"type":"turn_context","payload":{"model":"gpt-5.6-sol"}}"#.to_string(),
            cache_usage_event(1, serde_json::json!({"total_token_usage": {
                "input_tokens": 1000000, "cached_input_tokens": 800000,
                "output_tokens": 10000, "total_tokens": 1010000}})),
            cache_usage_event(2, serde_json::json!({"total_token_usage": {
                "input_tokens": 1200000, "cached_input_tokens": 950000,
                "output_tokens": 11000, "total_tokens": 1211000}})),
        ];
        // The watcher may observe any prefix before the first message arrives.
        for end in 1..=lines.len() {
            assert!(parse_content(&lines[..end].join("\n"), "child").is_empty());
        }
        lines.push(
            r#"{"type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}"#
                .into(),
        );
        lines.push(r#"{"type":"turn_context","payload":{"model":"gpt-5.6-luna"}}"#.into());
        assert!(parse_content(&lines.join("\n"), "child").is_empty());
        let own_usage = cache_usage_event(
            3,
            serde_json::json!({"total_token_usage": {
            "input_tokens": 1201000, "cached_input_tokens": 950800,
            "output_tokens": 11100, "total_tokens": 1212100}}),
        );
        lines.push(own_usage.clone());
        lines.push(own_usage);
        let records = parse_content(&lines.join("\n"), "child");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].model, "gpt-5.6-luna");
        assert_eq!(records[0].input_tokens, 200);
        assert_eq!(records[0].cache_read_tokens, 800);
        assert_eq!(records[0].output_tokens, 100);
        assert_eq!(records[0].total_tokens(), 1100);
    }

    #[test]
    fn v1_spawn_without_communication_boundary_keeps_real_usage() {
        let content = [
            r#"{"type":"session_meta","payload":{"thread_source":"subagent","multi_agent_version":"v1","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}}}"#.to_string(),
            cache_usage_event(1, serde_json::json!({"total_token_usage": {"input_tokens": 100, "output_tokens": 10}})),
        ].join("\n");
        let records = parse_content(&content, "v1-child");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].total_tokens(), 110);
    }

    #[test]
    fn outer_session_metadata_owns_the_file() {
        let content = [
            r#"{"type":"session_meta","payload":{"thread_source":"user","source":"vscode"}}"#.to_string(),
            r#"{"type":"session_meta","payload":{"thread_source":"subagent","source":{"subagent":{"thread_spawn":{}}}}}"#.to_string(),
            cache_usage_event(1, serde_json::json!({"total_token_usage": {"input_tokens": 100, "output_tokens": 10}})),
            r#"{"type":"inter_agent_communication_metadata","payload":{"trigger_turn":true}}"#.to_string(),
        ].join("\n");
        let records = parse_content(&content, "parent");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].total_tokens(), 110);
    }

    /// 子代理只应统计通信边界后的累计增量，不能计入父任务历史快照。
    #[test]
    fn subagent_skips_inherited_history_and_duplicate_totals() {
        let content = r#"
{"timestamp":"2026-08-18T00:00:00.000Z","type":"session_meta","payload":{"thread_source":"subagent"}}
{"timestamp":"2026-08-18T00:00:00.001Z","type":"turn_context","payload":{"model":"gpt-5.6-sol"}}
{"timestamp":"2026-08-18T00:00:00.002Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110},"last_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110}}}}
{"timestamp":"2026-08-18T00:00:00.003Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":220,"cached_input_tokens":180,"output_tokens":20,"reasoning_output_tokens":4,"total_tokens":240},"last_token_usage":{"input_tokens":120,"cached_input_tokens":100,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":130}}}}
{"timestamp":"2026-08-18T00:00:01.000Z","type":"turn_context","payload":{"model":"gpt-5.6-luna","effort":"high"}}
{"timestamp":"2026-08-18T00:00:01.001Z","type":"inter_agent_communication_metadata","payload":{}}
{"timestamp":"2026-08-18T00:00:01.002Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":250,"cached_input_tokens":200,"output_tokens":25,"reasoning_output_tokens":5,"total_tokens":275},"last_token_usage":{"input_tokens":30,"cached_input_tokens":20,"output_tokens":5,"reasoning_output_tokens":1,"total_tokens":35}}}}
{"timestamp":"2026-08-18T00:00:01.003Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":250,"cached_input_tokens":200,"output_tokens":25,"reasoning_output_tokens":5,"total_tokens":275},"last_token_usage":{"input_tokens":30,"cached_input_tokens":20,"output_tokens":5,"reasoning_output_tokens":1,"total_tokens":35}}}}
{"timestamp":"2026-08-18T00:00:01.004Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":290,"cached_input_tokens":230,"output_tokens":33,"reasoning_output_tokens":6,"total_tokens":323},"last_token_usage":{"input_tokens":40,"cached_input_tokens":30,"output_tokens":8,"reasoning_output_tokens":1,"total_tokens":48}}}}
"#;

        let records = parse_content(content, "subagent-session");

        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|record| record.model == "gpt-5.6-luna"));
        assert!(records
            .iter()
            .all(|record| record.reasoning_effort == "high"));
        assert_eq!(records[0].input_tokens, 10);
        assert_eq!(records[0].cache_read_tokens, 20);
        assert_eq!(records[0].output_tokens, 5);
        assert_eq!(records[1].input_tokens, 10);
        assert_eq!(records[1].cache_read_tokens, 30);
        assert_eq!(records[1].output_tokens, 8);
    }

    /// 无通信边界的旧版子代理应按普通会话统计，避免全量重扫丢失历史用量。
    #[test]
    fn legacy_subagent_without_boundary_keeps_usage() {
        let content = r#"
{"timestamp":"2026-08-18T00:00:00.000Z","type":"session_meta","payload":{"thread_source":"subagent"}}
{"timestamp":"2026-08-18T00:00:00.001Z","type":"turn_context","payload":{"model":"gpt-5.6-sol","effort":"medium"}}
{"timestamp":"2026-08-18T00:00:00.002Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110},"last_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110}}}}
{"timestamp":"2026-08-18T00:00:00.003Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"cached_input_tokens":120,"output_tokens":20,"reasoning_output_tokens":4,"total_tokens":170},"last_token_usage":{"input_tokens":50,"cached_input_tokens":40,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":60}}}}
"#;

        let records = parse_content(content, "legacy-subagent-session");

        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|record| record.model == "gpt-5.6-sol"));
        assert!(records
            .iter()
            .all(|record| record.reasoning_effort == "medium"));
        assert_eq!(records[0].total_tokens(), 110);
        assert_eq!(records[1].total_tokens(), 60);
    }

    /// 普通任务应按累计值差分，并忽略累计值未变化的重复终态事件。
    #[test]
    fn regular_session_uses_cumulative_deltas() {
        let content = r#"
{"timestamp":"2026-08-18T00:00:00.000Z","type":"session_meta","payload":{"thread_source":"vscode"}}
{"timestamp":"2026-08-18T00:00:00.001Z","type":"turn_context","payload":{"model":"gpt-5.6-sol"}}
{"timestamp":"2026-08-18T00:00:00.002Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110},"last_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110}}}}
{"timestamp":"2026-08-18T00:00:00.003Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110},"last_token_usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":110}}}}
{"timestamp":"2026-08-18T00:00:00.004Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"cached_input_tokens":120,"output_tokens":20,"reasoning_output_tokens":4,"total_tokens":170},"last_token_usage":{"input_tokens":50,"cached_input_tokens":40,"output_tokens":10,"reasoning_output_tokens":2,"total_tokens":60}}}}
"#;

        let records = parse_content(content, "regular-session");

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].total_tokens(), 110);
        assert_eq!(records[1].total_tokens(), 60);
    }

    /// 旧版日志缺少累计值时，仍需兼容 last_token_usage 单次用量。
    #[test]
    fn legacy_session_falls_back_to_last_usage() {
        let content = r#"
{"timestamp":"2026-08-18T00:00:00.000Z","type":"turn_context","payload":{"model":"gpt-5"}}
{"timestamp":"2026-08-18T00:00:00.001Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":50,"cached_input_tokens":30,"output_tokens":5,"reasoning_output_tokens":1,"total_tokens":55}}}}
"#;

        let records = parse_content(content, "legacy-session");

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].input_tokens, 20);
        assert_eq!(records[0].cache_read_tokens, 30);
        assert_eq!(records[0].output_tokens, 5);
    }

    /// 项目名取 session_meta.cwd 末段，标题取首条真实用户消息（跳过注入的 <...> 块）。
    #[test]
    fn extract_meta_uses_cwd_and_first_user_prompt() {
        let content = r#"
{"type":"session_meta","payload":{"cwd":"/Users/alice/Documents/ai-employee","thread_source":"user"}}
{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"<app-context>desktop</app-context>"}]}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<recommended_plugins>ignore me</recommended_plugins>"}]}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"帮我重构支付模块\n第二行"}]}}
"#;
        let (project, title) = extract_meta(content);
        assert_eq!(project, "ai-employee");
        assert_eq!(title, "帮我重构支付模块");
    }

    /// 无 cwd / 无用户消息时回退到 "Codex CLI" 且标题为空。
    #[test]
    fn extract_meta_falls_back_without_cwd_or_user() {
        let (project, title) =
            extract_meta(r#"{"type":"session_meta","payload":{"thread_source":"user"}}"#);
        assert_eq!(project, "Codex CLI");
        assert_eq!(title, "");
    }

    /// 协作模式内的 reasoning_effort 应作为旧日志结构的兼容来源。
    #[test]
    fn effort_falls_back_to_collaboration_settings() {
        let content = r#"
{"timestamp":"2026-08-18T00:00:00.000Z","type":"turn_context","payload":{"model":"gpt-5.6-sol","collaboration_mode":{"settings":{"reasoning_effort":"xhigh"}}}}
{"timestamp":"2026-08-18T00:00:00.001Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":50,"cached_input_tokens":30,"output_tokens":5,"reasoning_output_tokens":1,"total_tokens":55}}}}
"#;

        let records = parse_content(content, "fallback-effort-session");

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].model, "gpt-5.6-sol");
        assert_eq!(records[0].reasoning_effort, "xhigh");
    }
}
