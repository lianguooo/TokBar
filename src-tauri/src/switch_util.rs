//! 账号切换通用基础工具：唯一临时文件原子写入、唯一 ID 生成与 ClashFast 节点引用结构。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// 进程内递增序号，避免同纳秒调用生成重复 ID 或临时文件名。
static ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// 账号关联的 ClashFast 节点信息；`node_id` 为空字符串表示不指定节点。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClashFastNodeBinding {
    /// ClashFast nodesV3 返回的 64 位十六进制节点摘要，空串表示未绑定。
    pub node_id: String,
    /// 节点展示名称，仅用于前端回显。
    pub node_name: String,
    /// 节点来源标签（如“当前配置”或订阅名），仅用于前端回显。
    pub node_source: String,
}

impl ClashFastNodeBinding {
    /// 判断是否未绑定任何节点。
    pub fn is_empty(&self) -> bool {
        self.node_id.trim().is_empty()
    }

    /// 规范化字段：去除首尾空白；若未指定 node_id，则清空名称与来源避免脏数据残留。
    pub fn normalized(&self) -> Self {
        let node_id = self.node_id.trim().to_string();
        if node_id.is_empty() {
            return Self::default();
        }
        Self {
            node_id,
            node_name: self.node_name.trim().to_string(),
            node_source: self.node_source.trim().to_string(),
        }
    }
}

/// 生成 128 位十六进制本地唯一 ID，结合系统时间、OS 哈希熵与进程内单调计数器。
pub fn new_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default();
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;

    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(nanos);
    hasher.write_u64(seq);
    hasher.write_u64(pid);
    let high = hasher.finish();

    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(high);
    hasher.write_u64(nanos);
    hasher.write_u64(seq);
    format!("{high:016x}{:016x}", hasher.finish())
}

/// 原子写入普通文件：在同目录下创建唯一临时文件写入并重命名，避免并发覆盖或半写状态。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    atomic_write_impl(path, bytes, false)
}

/// 原子写入敏感文件：Unix 下建临时文件时即限定 0600 权限，避免凭据短暂暴露为 0644。
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    atomic_write_impl(path, bytes, true)
}

/// 原子写核心实现：唯一临时文件名 + 失败时自动清理残留临时文件。
fn atomic_write_impl(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp_name = format!(".{file_name}.{}.{}.tmp", std::process::id(), new_id());
    let temp_path = path.with_file_name(temp_name);

    let write_result = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&temp_path, path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

/// 校验 64 位小写十六进制节点摘要，与 ClashFast `nodesV3` 协议保持一致。
pub fn is_valid_node_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_ids_never_collide_in_tight_loop() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            assert!(seen.insert(new_id()));
        }
    }

    #[test]
    fn node_binding_normalizes_empty_id_to_all_empty() {
        let binding = ClashFastNodeBinding {
            node_id: "   ".to_string(),
            node_name: "US".to_string(),
            node_source: "订阅".to_string(),
        }
        .normalized();
        assert!(binding.is_empty());
        assert_eq!(binding.node_name, "");
        assert_eq!(binding.node_source, "");
    }

    #[test]
    fn private_atomic_write_locks_permissions_and_leaves_no_tmp() {
        let dir = std::env::temp_dir().join(format!("tokbar-util-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("secret.json");

        atomic_write_private(&target, b"{\"ok\":true}").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"ok\":true}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["secret.json"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
