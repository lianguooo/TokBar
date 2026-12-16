//! Antigravity stores one SQLite database per conversation. Read only generation
//! metadata. A generation may produce several steps, each echoing the same usage.
use std::path::{Path, PathBuf};

use prost::Message;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::types::UsageRecord;

pub const AGENT: &str = "antigravity";

pub fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = if std::env::var("ANTIGRAVITY_DATA_DIR").is_ok_and(|s| !s.trim().is_empty()) {
        super::util::env_dirs("ANTIGRAVITY_DATA_DIR", ".gemini/antigravity")
    } else {
        let Some(home) = dirs::home_dir() else {
            return vec![];
        };
        ["antigravity", "antigravity-ide", "antigravity-cli"]
            .map(|app| home.join(".gemini").join(app))
            .to_vec()
    };
    for dir in &mut dirs {
        if !dir.ends_with("conversations") {
            dir.push("conversations");
        }
    }
    dirs.retain(|dir| dir.is_dir());
    dirs.sort();
    dirs.dedup();
    dirs
}

pub fn collect_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in data_dirs() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "db")
                && entry.file_type().is_ok_and(|ty| ty.is_file())
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

// Only the fields needed for accounting. Unknown fields (including prompt
// text, responses and tools) are skipped by the protobuf decoder.
#[derive(Clone, Message)]
struct Generation {
    #[prost(message, optional, tag = "1")]
    model: Option<Model>,
    #[prost(uint32, repeated, tag = "2")]
    steps: Vec<u32>,
}

#[derive(Clone, Message)]
struct Model {
    #[prost(message, optional, tag = "4")]
    usage: Option<Usage>,
    #[prost(message, optional, tag = "9")]
    timing: Option<Timing>,
    #[prost(string, tag = "19")]
    id: String,
    #[prost(string, tag = "21")]
    display_name: String,
}

#[derive(Clone, Message)]
struct Usage {
    // Field 1 is a model enum, not a token count. Input already excludes hits.
    #[prost(uint64, tag = "2")]
    input: u64,
    #[prost(uint64, tag = "3")]
    output: u64,
    #[prost(uint64, tag = "4")]
    cache_write: u64,
    #[prost(uint64, tag = "5")]
    cache_read: u64,
    #[prost(uint64, tag = "9")]
    thoughts: u64,
    #[prost(uint64, tag = "10")]
    text: u64,
    #[prost(string, tag = "11")]
    response_id: String,
}

#[derive(Clone, Message)]
struct Timing {
    #[prost(message, optional, tag = "4")]
    start: Option<Timestamp>,
}

#[derive(Clone, Message)]
struct Step {
    #[prost(message, optional, tag = "1")]
    created: Option<Timestamp>,
}

#[derive(Clone, Message)]
struct Timestamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(uint32, tag = "2")]
    nanos: u32,
}

impl Timestamp {
    fn millis(self) -> Option<i64> {
        if self.seconds <= 0 || self.nanos >= 1_000_000_000 {
            return None;
        }
        chrono::DateTime::from_timestamp(self.seconds, self.nanos).map(|dt| dt.timestamp_millis())
    }
}

fn model_and_effort(id: &str, display: &str) -> (String, String) {
    let (name, effort) = display.rsplit_once(" (").unwrap_or((display, ""));
    let level = effort.trim_end_matches(')').to_ascii_lowercase();
    let mut effort = match level.as_str() {
        "low" | "medium" | "high" | "xhigh" | "thinking" => level,
        _ => String::new(),
    };
    // Only map observed aliases with a known base. A generic default may
    // change over time, so require a concrete display name in that case.
    let model = match id {
        "gemini-default" if name == "Gemini 3.5 Flash" => "gemini-3.5-flash",
        "gemini-3.7-flash-tiered" | "gemini-3.7-flash-control" => "gemini-3.7-flash",
        "gemini-3.8-flash-n" => "gemini-3.8-flash",
        "gemini-4-neon-a" => "gemini-4-neon",
        "claude-opus-4-6-thinking" => "claude-opus-4-6",
        "" => "antigravity-unknown",
        _ => match id.rsplit_once('-') {
            Some((base, level @ ("low" | "medium" | "high" | "xhigh")))
                if base.starts_with("gemini-") =>
            {
                effort = level.to_owned();
                base
            }
            _ => id,
        },
    };
    (model.to_owned(), effort)
}

pub fn parse_file(path: &Path) -> Vec<UsageRecord> {
    try_parse_file(path).unwrap_or_default()
}

// Unlike a successful scan of an empty conversation, an SQLite error must
// not replace a previously imported conversation or advance its fingerprint.
pub(crate) fn try_parse_file(path: &Path) -> rusqlite::Result<Vec<UsageRecord>> {
    let session = path.file_stem().unwrap_or_default().to_string_lossy();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    // Closed WAL databases often have neither sidecar. Avoid creating -shm
    // and -wal next to the user's original, even on writable volumes.
    let conn = if !path.with_extension("db-wal").exists() {
        let absolute =
            std::path::absolute(path).map_err(|_| rusqlite::Error::InvalidPath(path.to_owned()))?;
        let mut uri = tauri::Url::from_file_path(absolute)
            .map_err(|_| rusqlite::Error::InvalidPath(path.to_owned()))?;
        uri.set_query(Some("immutable=1"));
        Connection::open_with_flags(uri.as_str(), flags)?
    } else {
        Connection::open_with_flags(path, flags)?
    };
    conn.busy_timeout(std::time::Duration::from_millis(250))?;
    let mut stmt = conn.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx")?;
    let mut rows = stmt.query([])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        let idx: i64 = row.get(0)?;
        let data = row
            .get_ref(1)?
            .as_blob()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let generation = Generation::decode(data).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Blob, Box::new(e))
        })?;
        let Some(model) = generation.model else {
            continue;
        };
        let Some(usage) = model.usage else { continue };
        // Output includes both text and thinking. Older rows can lack the split.
        let Some(split) = usage.text.checked_add(usage.thoughts) else {
            continue;
        };
        if split > 0 && usage.output > 0 && split != usage.output {
            continue;
        }
        let output = usage.output.max(split);
        let total = [usage.input, output, usage.cache_write, usage.cache_read]
            .into_iter()
            .try_fold(0u64, u64::checked_add);
        if !total.is_some_and(|n| n > 0 && n <= i64::MAX as u64) {
            continue;
        }

        let mut timestamp = model
            .timing
            .and_then(|t| t.start)
            .and_then(Timestamp::millis);
        // Newer versions omit the generation timestamp. Use its first linked
        // step, never file mtime (which would move old usage into today).
        for step in generation.steps {
            if timestamp.is_some() {
                break;
            }
            let bytes: Option<Vec<u8>> = conn
                .prepare_cached("SELECT metadata FROM steps WHERE idx = ?1")?
                .query_row([step], |row| row.get(0))
                .optional()?
                .flatten();
            timestamp = bytes
                .and_then(|b| Step::decode(b.as_slice()).ok())
                .and_then(|s| s.created)
                .and_then(Timestamp::millis);
        }
        let Some(timestamp_ms) = timestamp else {
            continue;
        };
        let (model, reasoning_effort) = model_and_effort(&model.id, &model.display_name);
        // The generation's outer UUID is shared by multiple calls in a turn.
        let key = if usage.response_id.is_empty() {
            format!("{AGENT}:row:{session}:{idx}")
        } else {
            format!("{AGENT}:response:{}", usage.response_id)
        };
        records.push(UsageRecord {
            agent: AGENT.into(),
            project: "Antigravity".into(),
            session_id: session.to_string(),
            title: String::new(),
            timestamp_ms,
            model,
            reasoning_effort,
            service_tier: None,
            input_tokens: usage.input,
            output_tokens: output,
            cache_creation_5m: usage.cache_write,
            cache_creation_1h: 0,
            cache_read_tokens: usage.cache_read,
            cost_usd: None,
            dedup_key: Some(key),
        });
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_native_aliases_have_a_base_price() {
        assert_eq!(
            model_and_effort("gemini-4-neon-a", "Gemini 4 Neon (XHigh)"),
            ("gemini-4-neon".into(), "xhigh".into())
        );
        assert_eq!(
            model_and_effort("gemini-3.1-pro-low", ""),
            ("gemini-3.1-pro".into(), "low".into())
        );
        assert_eq!(
            model_and_effort("gemini-3.8-flash-n", "").0,
            "gemini-3.8-flash"
        );
        assert_eq!(model_and_effort("gemini-default", "").0, "gemini-default");
        assert_eq!(
            model_and_effort("gemini-default", "Gemini 3.5 Flash (Medium)").0,
            "gemini-3.5-flash"
        );
        assert_eq!(
            model_and_effort("gemini-4-neon-unknown", "").0,
            "gemini-4-neon-unknown"
        );
    }
}
