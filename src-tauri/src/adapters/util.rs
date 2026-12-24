//! Shared helpers for agent adapters.

use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// 只读本次打开时的长度。并发追加留给下次扫描，截断或读取失败则放弃本次结果。
/// 多轮解析共用同一文件句柄和行缓冲，内存按最长行而非整个会话分配。
pub(super) struct JsonlReader<R> {
    input: io::Take<R>,
    len: u64,
    line: String,
}

impl JsonlReader<BufReader<std::fs::File>> {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        Self::new(BufReader::with_capacity(
            64 * 1024,
            std::fs::File::open(path)?,
        ))
    }
}

impl<R: BufRead + Seek> JsonlReader<R> {
    pub(super) fn new(mut reader: R) -> io::Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        reader.rewind()?;
        Ok(Self {
            input: reader.take(len),
            len,
            line: String::new(),
        })
    }

    pub(super) fn rewind(&mut self) -> io::Result<()> {
        self.input.get_mut().rewind()?;
        self.input.set_limit(self.len);
        Ok(())
    }

    pub(super) fn next_line(&mut self) -> io::Result<Option<&str>> {
        self.line.clear();
        if self.input.read_line(&mut self.line)? != 0 {
            Ok(Some(self.line.trim()))
        } else if self.input.limit() != 0 {
            Err(io::ErrorKind::UnexpectedEof.into())
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod jsonl_tests {
    use super::*;

    #[test]
    fn appends_wait_for_next_scan_and_short_reads_fail() {
        let data = b"first\r\n\r\nlast".to_vec();
        let mut reader = JsonlReader::new(io::Cursor::new(data)).unwrap();
        reader.input.get_mut().get_mut().extend_from_slice(b" more");
        for _ in 0..2 {
            assert_eq!(reader.next_line().unwrap(), Some("first"));
            assert_eq!(reader.next_line().unwrap(), Some(""));
            assert_eq!(reader.next_line().unwrap(), Some("last"));
            assert_eq!(reader.next_line().unwrap(), None);
            reader.rewind().unwrap();
        }
        reader.input.get_mut().get_mut().truncate(7);
        assert_eq!(reader.next_line().unwrap(), Some("first"));
        assert_eq!(
            reader.next_line().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}

/// Resolve data directories from a comma-separated env var, falling back
/// to `default_rel` under $HOME. Only existing directories are returned.
pub fn env_dirs(var: &str, default_rel: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(raw) = std::env::var(var) {
        // Windows 绝对路径含冒号（如 C:\...），仅用逗号分割；
        // Unix 上逗号和冒号均可做分隔符（PATH 风格）。
        for part in split_path_list(&raw) {
            let part = part.trim();
            if !part.is_empty() {
                dirs.push(PathBuf::from(part));
            }
        }
    }
    if dirs.is_empty() {
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(default_rel));
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs.retain(|p| p.is_dir());
    dirs
}

/// 平台感知的路径列表分割：Unix 支持 ',' 和 ':'，Windows 仅支持 ','。
fn split_path_list(raw: &str) -> Vec<&str> {
    if cfg!(windows) {
        raw.split(',').collect()
    } else {
        raw.split([',', ':']).collect()
    }
}

/// Recursively collect files whose extension matches one of `exts`.
pub fn collect_with_ext(dir: &Path, exts: &[&str], files: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_with_ext(&path, exts, files);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| exts.contains(&e))
        {
            files.push(path);
        }
    }
}

/// File mtime as epoch milliseconds (0 when unavailable).
pub fn mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Read a token count that may be an integer or a finite float.
pub fn as_u64(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite() && *f > 0.0).map(|f| f.trunc() as u64))
            .unwrap_or(0),
        _ => 0,
    }
}

/// `obj[key]` as u64 via [`as_u64`] (0 when missing).
pub fn get_u64(obj: &Value, key: &str) -> u64 {
    obj.get(key).map(as_u64).unwrap_or(0)
}

/// First non-empty string among `keys`.
pub fn get_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
}

/// Normalize a raw first-user-message string into a one-line session title,
/// or `None` when it isn't a usable prompt. Rejects empty text and injected
/// context blocks (agents wrap plugin lists, environment context, slash
/// commands, and system reminders in `<...>` tags), then collapses to the
/// first non-empty line capped at 120 chars.
pub fn clean_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        return None;
    }
    let line = trimmed.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.is_empty() || line.starts_with('<') {
        return None;
    }
    let title: String = line.chars().take(120).collect();
    Some(title)
}

/// Interpret an integer timestamp that may be in seconds, milliseconds,
/// microseconds, or nanoseconds (ccusage smart-unit detection).
pub fn smart_unit_ms(n: i64) -> i64 {
    if n >= 100_000_000_000_000_000 {
        n / 1_000_000
    } else if n >= 100_000_000_000_000 {
        n / 1_000
    } else if n >= 100_000_000_000 {
        n
    } else {
        n.saturating_mul(1000)
    }
}

/// Timestamp from a JSON value that is either an integer (s/ms) or an
/// RFC3339 string.
pub fn ts_from_value(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().filter(|x| *x > 0).map(smart_unit_ms),
        Value::String(s) => crate::adapters::claude::parse_timestamp_ms(s),
        _ => None,
    }
}
