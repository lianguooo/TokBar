use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use chrono::{Local, TimeZone};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::adapters;
use crate::cost::calculate_cost_with;
use crate::pricing::{ModelPricing, PricingMap};
use crate::types::UsageRecord;

/// Bump when parsing/pricing semantics change so cached entries rebuild.
const SCHEMA_VERSION: i64 = 11;

pub fn open(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS scanned_files (
           path TEXT PRIMARY KEY,
           agent TEXT NOT NULL,
           mtime_ms INTEGER NOT NULL,
           size INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS entries (
           id INTEGER PRIMARY KEY,
           dedup_key TEXT UNIQUE,
           file_path TEXT NOT NULL,
           agent TEXT NOT NULL,
           project TEXT NOT NULL,
           session_id TEXT NOT NULL,
           timestamp_ms INTEGER NOT NULL,
           date_local TEXT NOT NULL,
           model TEXT NOT NULL,
           reasoning_effort TEXT NOT NULL DEFAULT '',
           title TEXT NOT NULL DEFAULT '',
           input_tokens INTEGER NOT NULL,
           output_tokens INTEGER NOT NULL,
           cache_creation_5m INTEGER NOT NULL,
           cache_creation_1h INTEGER NOT NULL,
           cache_read_tokens INTEGER NOT NULL,
           total_tokens INTEGER NOT NULL,
           cost_usd REAL,
           calculated_cost REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_entries_ts ON entries(timestamp_ms);
         CREATE INDEX IF NOT EXISTS idx_entries_date ON entries(date_local);
         CREATE INDEX IF NOT EXISTS idx_entries_file ON entries(file_path);
         CREATE INDEX IF NOT EXISTS idx_entries_session ON entries(agent, session_id);
         -- Codex service-tier timeline: Codex logs carry no historical tier,
         -- so we sample config.toml at scan time and price each record by the
         -- tier active at its own timestamp. Kept across schema-version rebuilds
         -- (the version reset below only clears entries/scanned_files) so past
         -- tier observations are never lost.
         CREATE TABLE IF NOT EXISTS codex_tier_history (
           observed_at_ms INTEGER NOT NULL,
           fast INTEGER NOT NULL
         );
         -- Cold, session-free usage facts retained after old source logs
         -- are removed. One source hash makes repeated cleanup idempotent
         -- without retaining a recoverable session id or source path.
         CREATE TABLE IF NOT EXISTS usage_archive (
           source_key TEXT NOT NULL,
           date_local TEXT NOT NULL,
           agent TEXT NOT NULL,
           model TEXT NOT NULL,
           input_tokens INTEGER NOT NULL,
           output_tokens INTEGER NOT NULL,
           cache_creation_5m INTEGER NOT NULL,
           cache_creation_1h INTEGER NOT NULL,
           cache_read_tokens INTEGER NOT NULL,
           total_tokens INTEGER NOT NULL,
           requests INTEGER NOT NULL,
           cost_auto REAL NOT NULL,
           cost_calculate REAL NOT NULL,
           cost_display REAL NOT NULL,
           archived_at_ms INTEGER NOT NULL,
           PRIMARY KEY (source_key, date_local, agent, model)
         );
         CREATE INDEX IF NOT EXISTS idx_usage_archive_date ON usage_archive(date_local);
         CREATE INDEX IF NOT EXISTS idx_usage_archive_model ON usage_archive(model);
         -- Scanner-side boundary for a source path that has been archived.
         -- If an application appends new records to the same path, only
         -- records after archived_through_ms are imported.
         CREATE TABLE IF NOT EXISTS retention_tombstones (
           source_key TEXT PRIMARY KEY,
           agent TEXT NOT NULL,
           archived_through_ms INTEGER NOT NULL,
           purged_at_ms INTEGER NOT NULL
         );
         -- A committed archive must survive a process exit before the source
         -- file is unlinked. Pending rows are retried on launch/next cleanup.
         CREATE TABLE IF NOT EXISTS retention_pending_files (
           source_key TEXT PRIMARY KEY,
           agent TEXT NOT NULL,
           original_path TEXT NOT NULL,
           original_mtime_ms INTEGER NOT NULL,
           original_size INTEGER NOT NULL,
           created_at_ms INTEGER NOT NULL,
           last_error TEXT NOT NULL DEFAULT ''
         );",
    )
    .map_err(|e| e.to_string())?;

    // 旧数据库建表语句不会自动补列，先迁移字段再触发版本重扫。
    let has_reasoning_effort = conn
        .prepare("PRAGMA table_info(entries)")
        .and_then(|mut stmt| {
            let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
            Ok(columns
                .filter_map(Result::ok)
                .any(|name| name == "reasoning_effort"))
        })
        .map_err(|e| e.to_string())?;
    if !has_reasoning_effort {
        conn.execute(
            "ALTER TABLE entries ADD COLUMN reasoning_effort TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| e.to_string())?;
    }

    // 同理为旧库补 title 列（会话名，取首条用户消息）。
    let has_title = conn
        .prepare("PRAGMA table_info(entries)")
        .and_then(|mut stmt| {
            let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
            Ok(columns.filter_map(Result::ok).any(|name| name == "title"))
        })
        .map_err(|e| e.to_string())?;
    if !has_title {
        conn.execute(
            "ALTER TABLE entries ADD COLUMN title TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|e| e.to_string())?;
    }

    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap_or(0);
    if version != SCHEMA_VERSION {
        // v8 adds cache-write accounting; v9 excludes incomplete spawned-thread
        // history. Rebuild Codex only; archives have no source to reconstruct.
        let reset = if version == 10 {
            // v11 fixes resumed Codex cumulative baselines. Reparse surviving
            // sources, retaining facts whose source is no longer available.
            "DELETE FROM scanned_files WHERE agent = 'codex';"
        } else if version == 9 {
            // Reprice available logs without deleting facts whose source has disappeared.
            "DELETE FROM scanned_files;"
        } else if matches!(version, 7 | 8) {
            "DELETE FROM entries WHERE agent = 'codex'; DELETE FROM scanned_files WHERE agent = 'codex';"
        } else {
            "DELETE FROM entries; DELETE FROM scanned_files;"
        };
        conn.execute_batch(&format!(
            "BEGIN; {reset} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
        ))
        .map_err(|e| e.to_string())?;
    }
    Ok(conn)
}

/// Stable, non-reversible-enough key used to connect an archived source to
/// its scanner tombstone without retaining the original path in cold data.
/// FNV-1a keeps this deterministic across builds without another dependency.
pub fn source_key(agent: &str, path: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in agent.bytes().chain(std::iter::once(0)).chain(path.bytes()) {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStats {
    pub files_total: usize,
    pub files_parsed: usize,
    pub files_removed: usize,
    pub entries_inserted: usize,
    pub duration_ms: u128,
    pub unpriced_models: Vec<String>,
}

/// A file discovered on disk during the scan, with its stat metadata.
struct FileMeta {
    agent: &'static str,
    path: String,
    file: PathBuf,
    mtime_ms: i64,
    size: i64,
}

/// Codex service-tier observations over time, ascending by timestamp.
/// Pricing looks up the tier active when each request happened rather than
/// applying the current config retroactively to all history.
struct TierAxis(Vec<(i64, bool)>);

impl TierAxis {
    /// Fast tier active at `ts`: the latest observation at or before `ts`.
    /// Requests predating the first observation (usage that existed before
    /// this machine ever recorded a tier) are treated as default/standard,
    /// since the historical tier is unknown and must not be over-billed.
    fn fast_at(&self, ts: i64) -> bool {
        self.0
            .iter()
            .rev()
            .find(|(at, _)| *at <= ts)
            .is_some_and(|(_, fast)| *fast)
    }
}

/// Record the current Codex tier on the timeline (only when it changed
/// since the last observation), then load the full timeline for pricing.
fn observe_codex_tier(guard: &Connection) -> Result<TierAxis, String> {
    let current_fast = adapters::codex::config_fast_tier();
    let last_fast: Option<bool> = guard
        .query_row(
            "SELECT fast FROM codex_tier_history ORDER BY observed_at_ms DESC LIMIT 1",
            [],
            |row| row.get::<_, i64>(0).map(|v| v != 0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if last_fast != Some(current_fast) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        guard
            .execute(
                "INSERT INTO codex_tier_history (observed_at_ms, fast) VALUES (?1, ?2)",
                params![now_ms, current_fast as i64],
            )
            .map_err(|e| e.to_string())?;
    }
    let mut stmt = guard
        .prepare("SELECT observed_at_ms, fast FROM codex_tier_history ORDER BY observed_at_ms ASC")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? != 0))
        })
        .map_err(|e| e.to_string())?;
    Ok(TierAxis(rows.filter_map(Result::ok).collect()))
}

/// Pure diff of the on-disk file list against the cached scan state:
/// returns indices (into `current`) of changed/new files plus the paths
/// of files that disappeared since the last scan.
fn diff_files(
    current: &[FileMeta],
    known: &HashMap<String, (i64, i64)>,
) -> (Vec<usize>, Vec<String>) {
    let current_paths: HashSet<&str> = current.iter().map(|f| f.path.as_str()).collect();
    let changed = current
        .iter()
        .enumerate()
        .filter(|(_, f)| known.get(&f.path) != Some(&(f.mtime_ms, f.size)))
        .map(|(i, _)| i)
        .collect();
    let deleted = known
        .keys()
        .filter(|p| !current_paths.contains(p.as_str()))
        .cloned()
        .collect();
    (changed, deleted)
}

/// How many changed files to parse before pausing to write them out in
/// one transaction. Bounds both memory (parsed records held in RAM) and
/// how long the connection lock is held per batch.
const WRITE_CHUNK: usize = 32;

/// Incremental scan: re-parse only files whose mtime/size changed,
/// drop entries for deleted files, dedup via UNIQUE(dedup_key) with
/// "more tokens wins" conflict resolution (ccusage replace strategy).
/// `on_progress(done, total)` is invoked per parsed file.
///
/// Takes the connection *mutex* rather than the connection: directory
/// walking and file parsing (the slow parts) run without the lock, so
/// UI queries and tray updates stay responsive during a scan. Callers
/// must serialize whole scans via `AppState.scan_lock`.
pub fn scan_all(
    conn: &Mutex<Connection>,
    pricing: &PricingMap,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<ScanStats, String> {
    let started = std::time::Instant::now();
    let mut stats = ScanStats::default();

    // Phase A (lock-free): walk every agent's directories and stat files.
    let mut current: Vec<FileMeta> = Vec::new();
    for a in adapters::ALL.iter() {
        for file in (a.collect_files)() {
            let Ok(meta) = std::fs::metadata(&file) else {
                continue;
            };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            current.push(FileMeta {
                agent: a.agent,
                path: file.to_string_lossy().to_string(),
                file,
                mtime_ms,
                size: meta.len() as i64,
            });
        }
    }
    stats.files_total = current.len();

    // Phase B (short lock): load the cached scan state in one query
    // (instead of one SELECT per file), diff, drop deleted files, and
    // sample the current Codex service tier onto its timeline.
    let (changed, tier_axis, tombstones): (Vec<usize>, TierAxis, HashMap<String, i64>) = {
        let mut guard = conn.lock().map_err(|e| e.to_string())?;
        let known: HashMap<String, (i64, i64)> = {
            let mut stmt = guard
                .prepare("SELECT path, mtime_ms, size FROM scanned_files")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, (row.get(1)?, row.get(2)?)))
                })
                .map_err(|e| e.to_string())?;
            rows.filter_map(Result::ok).collect()
        };
        let tombstones: HashMap<String, i64> = {
            let mut stmt = guard
                .prepare("SELECT source_key, archived_through_ms FROM retention_tombstones")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(|e| e.to_string())?;
            rows.filter_map(Result::ok).collect()
        };
        let (changed, deleted) = diff_files(&current, &known);
        if !deleted.is_empty() {
            let tx = guard.transaction().map_err(|e| e.to_string())?;
            for gone in &deleted {
                tx.execute("DELETE FROM entries WHERE file_path = ?1", params![gone])
                    .map_err(|e| e.to_string())?;
                tx.execute("DELETE FROM scanned_files WHERE path = ?1", params![gone])
                    .map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
            stats.files_removed = deleted.len();
        }
        let tier_axis = observe_codex_tier(&guard)?;
        (changed, tier_axis, tombstones)
    };

    // Phases C+D, chunked: parse a batch of files without the lock
    // (memoizing pricing resolution per distinct model string), then
    // take the lock briefly to write the whole batch in one transaction.
    // One commit per chunk instead of one fsync per file.
    let total_changed = changed.len();
    let mut price_cache: HashMap<String, Option<ModelPricing>> = HashMap::new();
    let mut done = 0usize;
    for chunk in changed.chunks(WRITE_CHUNK) {
        let mut batch: Vec<(&FileMeta, Vec<(UsageRecord, f64)>)> = Vec::with_capacity(chunk.len());
        for &idx in chunk {
            let fm = &current[idx];
            let records = adapters::by_agent(fm.agent)
                .map(|a| (a.parse_file)(&fm.file))
                .unwrap_or_default();
            let archived_through = tombstones.get(&source_key(fm.agent, &fm.path)).copied();
            let priced = records
                .into_iter()
                .filter(|rec| archived_through.is_none_or(|through| rec.timestamp_ms > through))
                .map(|rec| {
                    // Codex has no per-event tier; price by the tier active at
                    // the request's timestamp. The "-fast" suffix routes
                    // `PricingMap::resolve` to the fast-scaled rates.
                    let price_model = if fm.agent == adapters::codex::AGENT
                        && tier_axis.fast_at(rec.timestamp_ms)
                    {
                        format!("{}-fast", rec.model)
                    } else {
                        rec.model.clone()
                    };
                    let cost = match price_cache.get(&price_model) {
                        Some(p) => p.as_ref().map_or(0.0, |p| calculate_cost_with(&rec, p)),
                        None => {
                            let resolved = pricing.resolve(&price_model);
                            let cost = resolved
                                .as_ref()
                                .map_or(0.0, |p| calculate_cost_with(&rec, p));
                            price_cache.insert(price_model, resolved);
                            cost
                        }
                    };
                    (rec, cost)
                })
                .collect();
            batch.push((fm, priced));
            done += 1;
            on_progress(done, total_changed);
        }

        let mut guard = conn.lock().map_err(|e| e.to_string())?;
        let tx = guard.transaction().map_err(|e| e.to_string())?;
        for (fm, priced) in &batch {
            tx.execute("DELETE FROM entries WHERE file_path = ?1", params![fm.path])
                .map_err(|e| e.to_string())?;
            for (rec, cost) in priced {
                stats.entries_inserted += insert_record(&tx, &fm.path, rec, *cost)?;
            }
            tx.execute(
                "INSERT INTO scanned_files (path, agent, mtime_ms, size) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(path) DO UPDATE SET mtime_ms = excluded.mtime_ms, size = excluded.size",
                params![fm.path, fm.agent, fm.mtime_ms, fm.size],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        stats.files_parsed += batch.len();
    }

    stats.unpriced_models = unpriced_models(
        &*conn.lock().map_err(|e| e.to_string())?,
        pricing,
        &tier_axis,
    )?;
    stats.duration_ms = started.elapsed().as_millis();
    Ok(stats)
}

fn unpriced_models(
    conn: &Connection,
    pricing: &PricingMap,
    tier_axis: &TierAxis,
) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT DISTINCT model, agent, timestamp_ms FROM entries WHERE calculated_cost = 0 AND total_tokens > 0")
            .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut missing = HashSet::new();
    let mut checked = HashSet::new();
    for row in rows {
        let (model, agent, ts) = row.map_err(|e| e.to_string())?;
        let model = if agent == adapters::codex::AGENT && tier_axis.fast_at(ts) {
            format!("{model}-fast")
        } else {
            model
        };
        if checked.insert(model.clone()) && pricing.resolve(&model).is_none() {
            missing.insert(model);
        }
    }
    let mut models: Vec<_> = missing.into_iter().collect();
    models.sort();
    Ok(models)
}

fn insert_record(
    tx: &rusqlite::Transaction,
    file_path: &str,
    rec: &UsageRecord,
    calculated: f64,
) -> Result<usize, String> {
    let date_local = Local
        .timestamp_millis_opt(rec.timestamp_ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let n = tx
        .execute(
            "INSERT INTO entries (
               dedup_key, file_path, agent, project, session_id, timestamp_ms, date_local,
               model, reasoning_effort, title, input_tokens, output_tokens, cache_creation_5m, cache_creation_1h,
               cache_read_tokens, total_tokens, cost_usd, calculated_cost
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
             ON CONFLICT(dedup_key) DO UPDATE SET
               file_path = excluded.file_path,
               reasoning_effort = excluded.reasoning_effort,
               title = excluded.title,
               input_tokens = excluded.input_tokens,
               output_tokens = excluded.output_tokens,
               cache_creation_5m = excluded.cache_creation_5m,
               cache_creation_1h = excluded.cache_creation_1h,
               cache_read_tokens = excluded.cache_read_tokens,
               total_tokens = excluded.total_tokens,
               cost_usd = excluded.cost_usd,
               calculated_cost = excluded.calculated_cost
             WHERE excluded.total_tokens > entries.total_tokens",
            params![
                rec.dedup_key,
                file_path,
                rec.agent,
                rec.project,
                rec.session_id,
                rec.timestamp_ms,
                date_local,
                rec.model,
                rec.reasoning_effort,
                rec.title,
                rec.input_tokens as i64,
                rec.output_tokens as i64,
                rec.cache_creation_5m as i64,
                rec.cache_creation_1h as i64,
                rec.cache_read_tokens as i64,
                rec.total_tokens() as i64,
                rec.cost_usd,
                calculated
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A future nonzero Codex report must reach the persisted billing facts,
    /// not merely survive parsing. This fixture never touches the user's DB.
    #[test]
    fn pricing_upgrade_keeps_facts_and_invalidates_only_scan_cache() {
        let path =
            std::env::temp_dir().join(format!("tokbar-pricing-upgrade-{}.db", std::process::id()));
        let conn = open(&path).unwrap();
        conn.execute(
            "INSERT INTO scanned_files VALUES ('old', 'codex', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO codex_tier_history VALUES (1, 1)", [])
            .unwrap();
        conn.execute_batch("PRAGMA user_version = 9").unwrap();
        drop(conn);
        let conn = open(&path).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM scanned_files", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM codex_tier_history", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(conn);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn missing_prices_remain_visible_on_unchanged_scans() {
        let mut conn = open(Path::new(":memory:")).unwrap();
        let tx = conn.transaction().unwrap();
        let rec = UsageRecord {
            agent: "codex".into(),
            project: String::new(),
            session_id: String::new(),
            title: String::new(),
            timestamp_ms: 10,
            model: "gpt-99-unreleased".into(),
            reasoning_effort: String::new(),
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_5m: 0,
            cache_creation_1h: 0,
            cache_read_tokens: 0,
            cost_usd: None,
            dedup_key: None,
        };
        insert_record(&tx, "missing", &rec, 0.0).unwrap();
        tx.commit().unwrap();
        let pricing = PricingMap::load(None);
        for _ in 0..2 {
            assert_eq!(
                unpriced_models(&conn, &pricing, &TierAxis(vec![(1, true)])).unwrap(),
                vec!["gpt-99-unreleased-fast"]
            );
        }
        conn.execute("UPDATE entries SET model = 'gpt-6-astra'", [])
            .unwrap();
        assert!(unpriced_models(&conn, &pricing, &TierAxis(vec![(1, true)]))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn future_codex_cache_write_is_persisted_and_priced() {
        let path = std::env::temp_dir().join(format!(
            "tokbar-future-cache-write-{}.jsonl",
            std::process::id()
        ));
        std::fs::write(
            &path,
            concat!(
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.6-sol\"}}\n",
            "{\"timestamp\":\"2026-09-07T00:00:01Z\",\"type\":\"event_msg\",",
            "\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{",
            "\"input_tokens\":1000,\"cached_input_tokens\":600,\"cache_write_input_tokens\":300,",
            "\"output_tokens\":100,\"reasoning_output_tokens\":40,\"total_tokens\":1100}}}}\n"
        ),
        )
        .unwrap();
        let records = adapters::codex::parse_file(&path);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        let pricing = PricingMap::load(None).resolve(&record.model).unwrap();
        let calculated = calculate_cost_with(record, &pricing);
        let mut conn = open(Path::new(":memory:")).unwrap();
        let tx = conn.transaction().unwrap();
        assert_eq!(
            insert_record(&tx, path.to_str().unwrap(), record, calculated).unwrap(),
            1
        );
        // The same imported report must not add a second charge.
        assert_eq!(
            insert_record(&tx, path.to_str().unwrap(), record, calculated).unwrap(),
            0
        );
        tx.commit().unwrap();
        let actual: (i64, i64, i64, i64, i64, f64) = conn
            .query_row(
                "SELECT input_tokens, cache_read_tokens, cache_creation_5m,
                output_tokens, total_tokens, calculated_cost FROM entries",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            (actual.0, actual.1, actual.2, actual.3, actual.4),
            (100, 600, 300, 100, 1100)
        );
        assert!((actual.5 - 0.00414).abs() < 1e-12);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cache_write_upgrade_rebuilds_only_codex_and_preserves_archives() {
        for version in [7, 8, 10] {
            assert_codex_upgrade_preserves_other_data(version);
        }
    }

    fn assert_codex_upgrade_preserves_other_data(version: i64) {
        let path =
            std::env::temp_dir().join(format!("tokbar-cache-upgrade-{}.db", std::process::id()));
        let mut conn = open(&path).unwrap();
        let tx = conn.transaction().unwrap();
        for agent in ["codex", "claude-code"] {
            let record = UsageRecord {
                agent: agent.into(),
                project: "test".into(),
                session_id: "session".into(),
                title: String::new(),
                timestamp_ms: 1,
                model: "gpt-5.6-sol".into(),
                reasoning_effort: String::new(),
                input_tokens: 10,
                output_tokens: 2,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
                cache_read_tokens: 0,
                cost_usd: None,
                dedup_key: Some(agent.into()),
            };
            insert_record(&tx, agent, &record, 0.1).unwrap();
            tx.execute("INSERT INTO scanned_files VALUES (?1, ?1, 1, 1)", [agent])
                .unwrap();
        }
        tx.execute_batch(
            "INSERT INTO usage_archive VALUES ('saved', '2026-09-01', 'codex',
            'gpt-5.6-sol', 10, 2, 0, 0, 0, 12, 1, 0.1, 0.1, 0.0, 1);
            INSERT INTO retention_tombstones VALUES ('saved', 'codex', 1, 1);
            INSERT INTO codex_tier_history VALUES (1, 1);
            PRAGMA user_version = 7;",
        )
        .unwrap();
        tx.pragma_update(None, "user_version", version).unwrap();
        tx.commit().unwrap();
        drop(conn);
        let conn = open(&path).unwrap();
        for table in ["entries", "scanned_files"] {
            let agents: String = conn
                .query_row(
                    &format!("SELECT group_concat(agent) FROM {table}"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            if version == 10 && table == "entries" {
                assert!(agents.split(',').any(|agent| agent == "codex"));
                assert!(agents.split(',').any(|agent| agent == "claude-code"));
            } else {
                assert_eq!(agents, "claude-code");
            }
        }
        for table in [
            "usage_archive",
            "retention_tombstones",
            "codex_tier_history",
        ] {
            let count: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1);
        }
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        drop(conn);
        let conn = open(&path).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            if version == 10 { 2 } else { 1 }
        );
        drop(conn);
        std::fs::remove_file(path).unwrap();
    }

    fn meta(path: &str, mtime_ms: i64, size: i64) -> FileMeta {
        FileMeta {
            agent: "claude-code",
            path: path.to_string(),
            file: PathBuf::from(path),
            mtime_ms,
            size,
        }
    }

    #[test]
    fn tier_axis_prices_each_request_by_its_own_era() {
        // fast from t=100, back to default at t=200. First observation is
        // fast on purpose, to prove pre-history is still treated as default.
        let axis = TierAxis(vec![(100, true), (200, false)]);
        // Usage predating the first observation → default, never billed fast.
        assert!(!axis.fast_at(10));
        assert!(!axis.fast_at(99)); // just before first observation
        assert!(axis.fast_at(100)); // boundary is inclusive
        assert!(axis.fast_at(150)); // fast era
        assert!(!axis.fast_at(250)); // reverted to default
    }

    #[test]
    fn tier_axis_empty_is_not_fast() {
        assert!(!TierAxis(vec![]).fast_at(1_000));
    }

    #[test]
    fn diff_detects_new_changed_deleted_and_skips_unchanged() {
        let current = vec![meta("a", 1, 10), meta("b", 2, 20), meta("c", 3, 30)];
        let mut known = HashMap::new();
        known.insert("a".to_string(), (1, 10)); // unchanged -> skipped
        known.insert("b".to_string(), (1, 20)); // mtime changed -> reparse
        known.insert("gone".to_string(), (9, 9)); // vanished -> delete
        let (changed, deleted) = diff_files(&current, &known);
        let changed_paths: Vec<&str> = changed.iter().map(|&i| current[i].path.as_str()).collect();
        assert_eq!(changed_paths, vec!["b", "c"]);
        assert_eq!(deleted, vec!["gone".to_string()]);
    }

    #[test]
    fn diff_size_change_alone_triggers_reparse() {
        let current = vec![meta("a", 1, 11)];
        let mut known = HashMap::new();
        known.insert("a".to_string(), (1, 10));
        let (changed, deleted) = diff_files(&current, &known);
        assert_eq!(changed, vec![0]);
        assert!(deleted.is_empty());
    }

    #[test]
    fn diff_empty_cache_marks_everything_changed() {
        let current = vec![meta("a", 1, 10), meta("b", 2, 20)];
        let (changed, deleted) = diff_files(&current, &HashMap::new());
        assert_eq!(changed, vec![0, 1]);
        assert!(deleted.is_empty());
    }
}
