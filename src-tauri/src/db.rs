use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use chrono::{Local, TimeZone};
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;

use crate::adapters;
use crate::cost::calculate_cost_with;
use crate::pricing::{ModelPricing, PricingMap};
use crate::types::UsageRecord;

/// Bump when parsing/pricing semantics change so cached entries rebuild.
const SCHEMA_VERSION: i64 = 13;

// v12 起独立统计 Antigravity。旧 Codex 转发有显式路由，也有只保留
// Gemini 型号的历史日志。无前缀时只排除切换日及以前的已知转发别名。
// 只限定统计范围，原始事实、归档及清理边界保持完整。
pub(crate) const COUNTED_USAGE: &str = "NOT (agent = 'codex' AND
    (model LIKE 'antigravity/%' OR
     (model = 'gemini-3.8-flash-high' AND date_local <= '2026-12-16')))";

pub fn open(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let conn = Connection::open(db_path).map_err(|e| e.to_string())?;
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if version > SCHEMA_VERSION {
        return Err(format!(
            "Unsupported newer TokBar database version {version}"
        ));
    }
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
         -- Codex service-tier timeline: older Codex logs omit the tier,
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

    if version != SCHEMA_VERSION {
        // v8 adds cache-write accounting; v9 excludes incomplete spawned-thread
        // history. Rebuild Codex only; archives have no source to reconstruct.
        let reset = if version >= 11 {
            ""
        } else if version == 10 {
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
        // v12 修复 Gemini 缓存与汇总重复计数。只使扫描缓存失效，
        // 缺失源文件的明细与归档不删除、不重算。
        let gemini_reset = if version < 12 {
            "DELETE FROM scanned_files WHERE agent = 'gemini';"
        } else {
            ""
        };
        // v13 记录日志明确指定的档位。NULL 为未提供，default 为标准，
        // priority 为快速，ultrafast 为极速。重扫现存 Codex 文件，不删归档。
        let has_tier: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('entries') WHERE name = 'service_tier')",
            [], |row| row.get(0)
        ).map_err(|e| e.to_string())?;
        let add_tier = if has_tier {
            ""
        } else {
            "ALTER TABLE entries ADD COLUMN service_tier TEXT;"
        };
        conn.execute_batch(&format!(
            "BEGIN; {reset} {gemini_reset} {add_tier}
             DELETE FROM scanned_files WHERE agent = 'codex';
             PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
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

fn scan_fingerprint(agent: &str, path: &Path, meta: &std::fs::Metadata) -> (i64, i64) {
    let modified = |m: &std::fs::Metadata| {
        m.modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    };
    let mut stamp = modified(meta);
    let mut size = meta.len() as i64;
    // A live SQLite writer may only touch the WAL between checkpoints.
    if agent == adapters::antigravity::AGENT {
        if let Ok(wal) = std::fs::metadata(path.with_extension("db-wal")) {
            stamp = stamp.max(modified(&wal));
            size += wal.len() as i64;
        }
    }
    (stamp, size)
}

/// Codex service-tier observations over time, ascending by timestamp.
/// Pricing looks up the tier active when each request happened rather than
/// applying the current config retroactively to all history.
struct TierAxis(Vec<(i64, bool)>);

impl TierAxis {
    // 显式标准档也要覆盖全局 Fast。仅日志缺档时查询历史配置。
    fn price_model(&self, agent: &str, model: &str, tier: Option<&str>, ts: i64) -> String {
        if agent != adapters::codex::AGENT
            || model.ends_with("-fast")
            || model.ends_with("-ultrafast")
        {
            return model.to_owned();
        }
        match tier {
            Some("ultrafast") => format!("{model}-ultrafast"),
            Some("priority") => format!("{model}-fast"),
            None if self.fast_at(ts) => format!("{model}-fast"),
            _ => model.to_owned(),
        }
    }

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
    on_progress: impl FnMut(usize, usize),
) -> Result<ScanStats, String> {
    let started = std::time::Instant::now();

    // Phase A (lock-free): walk every agent's directories and stat files.
    let mut current: Vec<FileMeta> = Vec::new();
    for a in adapters::ALL.iter() {
        for file in (a.collect_files)() {
            let Ok(meta) = std::fs::metadata(&file) else {
                continue;
            };
            let (mtime_ms, size) = scan_fingerprint(a.agent, &file, &meta);
            current.push(FileMeta {
                agent: a.agent,
                path: file.to_string_lossy().to_string(),
                file,
                mtime_ms,
                size,
            });
        }
    }
    let mut stats = scan_files(conn, pricing, &current, on_progress)?;
    stats.duration_ms = started.elapsed().as_millis();
    Ok(stats)
}

fn scan_files(
    conn: &Mutex<Connection>,
    pricing: &PricingMap,
    current: &[FileMeta],
    mut on_progress: impl FnMut(usize, usize),
) -> Result<ScanStats, String> {
    let mut stats = ScanStats {
        files_total: current.len(),
        ..ScanStats::default()
    };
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
        let (changed, deleted) = diff_files(current, &known);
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
            let parsed = match fm.agent {
                adapters::antigravity::AGENT => {
                    adapters::antigravity::try_parse_file(&fm.file).map_err(|e| e.to_string())
                }
                adapters::claude::AGENT => {
                    adapters::claude::try_parse_file(&fm.file).map_err(|e| e.to_string())
                }
                adapters::codex::AGENT => {
                    adapters::codex::try_parse_file(&fm.file).map_err(|e| e.to_string())
                }
                _ => Ok((adapters::by_agent(fm.agent)
                    .expect("registered adapter")
                    .parse_file)(&fm.file)),
            };
            let records = match parsed {
                Ok(records) => records,
                Err(error) => {
                    eprintln!("{} read failed, retrying on next scan: {error}", fm.agent);
                    done += 1;
                    on_progress(done, total_changed);
                    continue;
                }
            };
            let archived_through = tombstones.get(&source_key(fm.agent, &fm.path)).copied();
            let priced = records
                .into_iter()
                .filter(|rec| archived_through.is_none_or(|through| rec.timestamp_ms > through))
                .map(|rec| {
                    let price_model = tier_axis.price_model(
                        &rec.agent,
                        &rec.model,
                        rec.service_tier,
                        rec.timestamp_ms,
                    );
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
            let unchanged =
                retain_matching_prefix(&tx, &fm.path, priced).map_err(|e| e.to_string())?;
            for (rec, cost) in &priced[unchanged..] {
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
    Ok(stats)
}

fn unpriced_models(
    conn: &Connection,
    pricing: &PricingMap,
    tier_axis: &TierAxis,
) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT DISTINCT model, agent, timestamp_ms, service_tier FROM entries
         WHERE calculated_cost = 0 AND total_tokens > 0 AND {COUNTED_USAGE}"
        ))
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut missing = HashSet::new();
    let mut checked = HashSet::new();
    for row in rows {
        let (model, agent, ts, tier) = row.map_err(|e| e.to_string())?;
        let model = tier_axis.price_model(&agent, &model, tier.as_deref(), ts);
        if checked.insert(model.clone()) && pricing.resolve(&model).is_none() {
            missing.insert(model);
        }
    }
    let mut models: Vec<_> = missing.into_iter().collect();
    models.sort();
    Ok(models)
}

// 比较与插入共用列顺序和值，包括可能在重新定价、切换时区后变化的字段。
const ENTRY_COLUMNS: &str = "dedup_key, file_path, agent, project, session_id, timestamp_ms,
    date_local, model, reasoning_effort, title, input_tokens, output_tokens, cache_creation_5m,
    cache_creation_1h, cache_read_tokens, total_tokens, cost_usd, calculated_cost, service_tier";

fn local_date(timestamp_ms: i64) -> String {
    Local
        .timestamp_millis_opt(timestamp_ms)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn entry_values<'a>(
    file_path: &'a str,
    rec: &'a UsageRecord,
    calculated: f64,
    date: &'a str,
) -> [ValueRef<'a>; 19] {
    use ValueRef::{Integer, Null, Real};
    [
        rec.dedup_key.as_deref().into(),
        file_path.into(),
        rec.agent.as_str().into(),
        rec.project.as_str().into(),
        rec.session_id.as_str().into(),
        Integer(rec.timestamp_ms),
        date.into(),
        rec.model.as_str().into(),
        rec.reasoning_effort.as_str().into(),
        rec.title.as_str().into(),
        Integer(rec.input_tokens as i64),
        Integer(rec.output_tokens as i64),
        Integer(rec.cache_creation_5m as i64),
        Integer(rec.cache_creation_1h as i64),
        Integer(rec.cache_read_tokens as i64),
        Integer(rec.total_tokens() as i64),
        rec.cost_usd.map_or(Null, Real),
        Real(calculated),
        rec.service_tier.into(),
    ]
}

/// 日志追加时保留完全一致的历史行。截断、改写、去重或价格变化时，从第一处
/// 差异起按原规则重新入库。按文件索引和行号顺序遍历，不复制历史记录到内存。
fn retain_matching_prefix(
    tx: &rusqlite::Transaction,
    file_path: &str,
    priced: &[(UsageRecord, f64)],
) -> rusqlite::Result<usize> {
    let mut stmt = tx.prepare_cached(&format!(
        "SELECT id, {ENTRY_COLUMNS} FROM entries WHERE file_path = ?1 ORDER BY id"
    ))?;
    let mut rows = stmt.query([file_path])?;
    let mut matched = 0;
    while let Some(row) = rows.next()? {
        if let Some((rec, cost)) = priced.get(matched) {
            let date = local_date(rec.timestamp_ms);
            let values = entry_values(file_path, rec, *cost, &date);
            let mut same = true;
            for (i, value) in values.iter().enumerate() {
                if row.get_ref(i + 1)? != *value {
                    same = false;
                    break;
                }
            }
            if same {
                matched += 1;
                continue;
            }
        }
        let first_changed: i64 = row.get(0)?;
        drop(rows);
        tx.execute(
            "DELETE FROM entries WHERE file_path = ?1 AND id >= ?2",
            params![file_path, first_changed],
        )?;
        break;
    }
    Ok(matched)
}

fn insert_record(
    tx: &rusqlite::Transaction,
    file_path: &str,
    rec: &UsageRecord,
    calculated: f64,
) -> Result<usize, String> {
    static INSERT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "INSERT INTO entries ({ENTRY_COLUMNS})
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
             ON CONFLICT(dedup_key) DO UPDATE SET
               file_path = excluded.file_path,
               reasoning_effort = excluded.reasoning_effort,
               service_tier = excluded.service_tier,
               title = excluded.title,
               input_tokens = excluded.input_tokens,
               output_tokens = excluded.output_tokens,
               cache_creation_5m = excluded.cache_creation_5m,
               cache_creation_1h = excluded.cache_creation_1h,
               cache_read_tokens = excluded.cache_read_tokens,
               total_tokens = excluded.total_tokens,
               cost_usd = excluded.cost_usd,
               calculated_cost = excluded.calculated_cost
             WHERE excluded.total_tokens > entries.total_tokens"
        )
    });
    let date = local_date(rec.timestamp_ms);
    let values = entry_values(file_path, rec, calculated, &date);
    tx.prepare_cached(&INSERT)
        .and_then(|mut stmt| stmt.execute(params_from_iter(values.map(ToSqlOutput::Borrowed))))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescans_only_write_changed_usage_and_keep_last_good_snapshot() {
        let _env = crate::retention::ENV_LOCK.lock().unwrap();
        let path = std::env::temp_dir().join(format!("tokbar-append-{}.jsonl", std::process::id()));
        let conn = Mutex::new(open(Path::new(":memory:")).unwrap());
        let pricing = PricingMap::load(None);
        let scan = |mtime_ms, content: &[u8]| {
            std::fs::write(&path, content).unwrap();
            let file = FileMeta {
                agent: adapters::claude::AGENT,
                path: path.to_string_lossy().into_owned(),
                file: path.clone(),
                mtime_ms,
                size: content.len() as i64,
            };
            let before = conn.lock().unwrap().total_changes();
            let stats = scan_files(&conn, &pricing, &[file], |_, _| {}).unwrap();
            let changes = conn.lock().unwrap().total_changes() - before;
            (stats.files_parsed, stats.entries_inserted, changes)
        };
        // 包含没有去重键的旧记录，以及晚于用量到达的首条用户消息。
        let first = r#"{"timestamp":"2026-12-01T10:00:00Z","message":{"model":"claude-opus-4-6","usage":{"input_tokens":20}}}"#;
        let prompt = r#"{"type":"user","message":{"content":"测试标题"}}"#;
        let second = r#"{"timestamp":"2026-12-01T10:00:01Z","message":{"id":"abc","model":"claude-opus-4-6","usage":{"input_tokens":30}}}"#;
        let initial = format!("{first}\r\n{prompt}\r\n");
        assert_eq!(scan(1, initial.as_bytes()).1, 1);
        let noise = format!("{initial}{{}}\r\n");
        // 只变更扫描指纹，历史用量没有删除或重写。
        assert_eq!(scan(2, noise.as_bytes()), (1, 0, 1));
        let appended = format!("{noise}{second}");
        assert_eq!(scan(3, appended.as_bytes()), (1, 1, 2));
        assert_eq!(scan(3, appended.as_bytes()), (0, 0, 0));

        let corrected = appended.replace(":30", ":10");
        assert_eq!(scan(4, corrected.as_bytes()), (1, 1, 3));
        let mut broken = corrected.into_bytes();
        broken.extend_from_slice(&[b'\n', 0xff]);
        assert_eq!(scan(5, &broken), (0, 0, 0));
        let totals: (i64, i64, String, i64) = conn.lock().unwrap().query_row(
            "SELECT COUNT(*), SUM(total_tokens), MIN(title), (SELECT mtime_ms FROM scanned_files) FROM entries",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).unwrap();
        assert_eq!(totals, (2, 30, "测试标题".to_owned(), 4));
        assert_eq!(scan(6, initial.as_bytes()), (1, 0, 2));
        assert_eq!(scan(7, b""), (1, 0, 2));
        std::fs::remove_file(path).unwrap();
    }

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
            service_tier: None,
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
    fn codex_thread_tiers_survive_rescans_and_a_failed_source_read() {
        let path = std::env::temp_dir().join(format!("tokbar-tiers-{}.jsonl", std::process::id()));
        let content = r#"{"type":"session_meta","payload":{"id":"root"}}
{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"root","thread_settings":{"service_tier":"default"}}}
{"type":"turn_context","payload":{"model":"gpt-6.2-astra","effort":"low"}}
{"timestamp":"2026-12-13T12:00:00Z","type":"token_usage_record","payload":{"thread_id":"root","response_id":"1","usage":{"input_tokens":1000}}}
{"timestamp":"2026-12-13T12:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000},"last_token_usage":{"input_tokens":1000}}}}
{"type":"turn_context","payload":{"model":"gpt-6.2-astra","effort":"high"}}
{"timestamp":"2026-12-14T12:00:00Z","type":"token_usage_record","payload":{"thread_id":"root","response_id":"2","usage":{"input_tokens":1000}}}
{"type":"turn_context","payload":{"model":"gpt-6.2-astra","effort":"xhigh","service_tier":"fast"}}
{"timestamp":"2026-12-14T12:00:01Z","type":"token_usage_record","payload":{"thread_id":"root","response_id":"3","usage":{"input_tokens":1000}}}
{"type":"turn_context","payload":{"model":"gpt-6.2-astra","effort":"xhigh","service_tier":"ultrafast"}}
{"timestamp":"2026-12-14T12:00:02Z","type":"token_usage_record","payload":{"thread_id":"root","response_id":"4","usage":{"input_tokens":1000}}}"#;
        std::fs::write(&path, content).unwrap();
        let conn = Mutex::new(open(Path::new(":memory:")).unwrap());
        conn.lock()
            .unwrap()
            .execute("INSERT INTO codex_tier_history VALUES(1,1)", [])
            .unwrap();
        let pricing = PricingMap::load(None);
        let scan = |mtime_ms| {
            scan_files(
                &conn,
                &pricing,
                &[FileMeta {
                    file: path.clone(),
                    path: path.to_string_lossy().to_string(),
                    agent: "codex",
                    mtime_ms,
                    size: 1,
                }],
                |_, _| {},
            )
            .unwrap()
        };
        assert_eq!(scan(1).entries_inserted, 4);
        assert_eq!(scan(1).files_parsed, 0);
        assert_eq!(scan(2).entries_inserted, 0);
        std::fs::write(&path, [0xFF]).unwrap();
        assert_eq!(scan(3).files_parsed, 0);
        {
            use crate::{aggregate, cost::CostMode};
            let guard = conn.lock().unwrap();
            let mode = CostMode::Calculate;
            let all = aggregate::sessions(&guard, None, None, mode, 10).unwrap();
            assert_eq!((all[0].total_tokens, all[0].requests), (4000, 4));
            assert!((all[0].cost - 0.056).abs() < 1e-10);
            let since = Some(
                chrono::DateTime::parse_from_rfc3339("2026-12-14T12:00:00Z")
                    .unwrap()
                    .timestamp_millis(),
            );
            let until = since.map(|s| s + 2000);
            let sessions = aggregate::sessions(&guard, since, until, mode, 10).unwrap();
            let row = &sessions[0];
            let detail =
                aggregate::session_models(&guard, "codex", &row.session_id, since, until, mode)
                    .unwrap();
            assert_eq!(detail.len(), 2);
            assert_eq!(detail[0].model, "gpt-6.2-astra-fast·xhigh");
            assert_eq!(detail[1].model, "gpt-6.2-astra·high");
            assert_eq!((row.requests, row.total_tokens), (2, 2000));
            assert!((row.cost - 0.024).abs() < 1e-10);
            assert!((row.cost - detail.iter().map(|r| r.cost).sum::<f64>()).abs() < 1e-10);
            let detail =
                aggregate::session_models(&guard, "codex", &row.session_id, None, None, mode)
                    .unwrap();
            assert_eq!(detail.len(), 4);
            assert_eq!(detail[0].model, "gpt-6.2-astra-ultrafast·xhigh");
        }
        std::fs::write(&path, content).unwrap();
        assert_eq!(scan(3).entries_inserted, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn usage_upgrades_invalidate_affected_scans_and_preserve_archives() {
        for version in [7, 8, 10, 11, 12] {
            assert_codex_upgrade_preserves_other_data(version);
        }
    }

    fn assert_codex_upgrade_preserves_other_data(version: i64) {
        let path =
            std::env::temp_dir().join(format!("tokbar-cache-upgrade-{}.db", std::process::id()));
        let mut conn = open(&path).unwrap();
        let tx = conn.transaction().unwrap();
        for agent in ["codex", "claude-code", "gemini"] {
            let record = UsageRecord {
                agent: agent.into(),
                project: "test".into(),
                session_id: "session".into(),
                title: String::new(),
                timestamp_ms: 1,
                model: "gpt-5.6-sol".into(),
                reasoning_effort: String::new(),
                service_tier: None,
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
            let present: HashSet<_> = agents.split(',').collect();
            assert!(present.contains("claude-code"));
            assert_eq!(
                present.contains("gemini"),
                version >= 12 || table == "entries"
            );
            assert_eq!(
                present.contains("codex"),
                version >= 10 && table == "entries"
            );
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
        let upgraded_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(upgraded_version, SCHEMA_VERSION);
        drop(conn);
        let conn = open(&path).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            if version >= 10 { 3 } else { 2 }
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
    fn antigravity_wal_replay_and_read_failure_preserve_last_good_usage() {
        let path = std::env::temp_dir().join(format!("tokbar agy-{}.db", std::process::id()));
        let source = Connection::open(&path).unwrap();
        source
            .execute_batch(
                "
            PRAGMA journal_mode=WAL;
            PRAGMA wal_autocheckpoint=0;
            CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
            CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB);
            INSERT INTO steps VALUES (7, X'0A060880E2CFAA06');
        ",
            )
            .unwrap();
        // A generation with two step references, enum 42, fresh 100, output
        // 20 (thinking 15 + text 5), write 3, read 80 and a response ID.
        let generation = |id: u8| {
            let mut usage = vec![
                8, 42, 16, 100, 24, 20, 32, 3, 40, 80, 72, 15, 80, 5, 90, 1, id,
            ];
            let mut model = vec![34, usage.len() as u8];
            model.append(&mut usage);
            let name = b"gemini-3.8-flash";
            model.extend([0x9a, 1, name.len() as u8]);
            model.extend(name);
            let mut data = vec![10, model.len() as u8];
            data.append(&mut model);
            data.extend([18, 2, 7, 8]);
            data
        };
        let conn = Mutex::new(open(Path::new(":memory:")).unwrap());
        let pricing = PricingMap::load(None);
        let scan = || {
            let agent = adapters::antigravity::AGENT;
            let (mtime_ms, size) =
                scan_fingerprint(agent, &path, &std::fs::metadata(&path).unwrap());
            let file = FileMeta {
                agent,
                file: path.clone(),
                path: path.to_string_lossy().into_owned(),
                mtime_ms,
                size,
            };
            scan_files(&conn, &pricing, &[file], |_, _| {}).unwrap()
        };
        let summary = || {
            crate::aggregate::overview(
                &conn.lock().unwrap(),
                None,
                None,
                crate::cost::CostMode::Calculate,
            )
            .unwrap()
            .totals
        };
        source
            .execute(
                "INSERT INTO gen_metadata VALUES(0,?1),(1,?1)",
                [generation(b'a')],
            )
            .unwrap();
        assert_eq!(scan().entries_inserted, 1);
        let totals = summary();
        assert_eq!(
            (
                totals.input_tokens,
                totals.output_tokens,
                totals.cache_creation_tokens,
                totals.cache_read_tokens,
                totals.total_tokens
            ),
            (100, 20, 3, 80, 203)
        );
        assert!(
            (totals.cost - (100.0 * 0.75 + 20.0 * 3.75 + 3.0 * 0.75 * 1.25 + 80.0 * 0.075) / 1e6)
                .abs()
                < 1e-12
        );
        assert_eq!(scan().files_parsed, 0);
        source
            .execute("INSERT INTO gen_metadata VALUES(2,?1)", [generation(b'b')])
            .unwrap();
        assert_eq!(scan().files_parsed, 1);
        assert_eq!(summary().total_tokens, 406);
        source
            .execute("INSERT INTO gen_metadata VALUES(3,X'FF')", [])
            .unwrap();
        assert_eq!(scan().files_parsed, 0);
        assert_eq!(summary().total_tokens, 406);
        source
            .execute(
                "UPDATE gen_metadata SET data=?1 WHERE idx=3",
                [generation(b'c')],
            )
            .unwrap();
        assert_eq!(scan().files_parsed, 1);
        assert_eq!(summary().total_tokens, 609);
        source
            .execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;")
            .unwrap();
        source
            .execute("INSERT INTO gen_metadata VALUES(4,?1)", [generation(b'd')])
            .unwrap();
        source.execute_batch("COMMIT;").unwrap();
        assert_eq!(scan().files_parsed, 0);
        assert_eq!(summary().total_tokens, 609);
        drop(source);
        assert_eq!(scan().files_parsed, 1);
        assert_eq!(summary().total_tokens, 812);
        assert!(!path.with_extension("db-wal").exists());
        std::fs::remove_file(path).unwrap();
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
