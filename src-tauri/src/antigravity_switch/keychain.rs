//! Antigravity 桌面版凭据后端：封装 macOS Keychain（`service="gemini"`, 兼容
//! `account="antigravity-unified"` 与旧版 `account="antigravity"` 双槽位）
//! 与 `~/.gemini/` 下的统一登录标记、`Application Support/Antigravity/` 下的身份文件读写。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::switch_util::{atomic_write, atomic_write_private};

/// Antigravity 桌面端在 macOS Keychain 中使用的服务名与账号槽位：
/// 2.42+ 新登录写入 `antigravity-unified`，旧版本登录沿用 `antigravity`。
const KEYCHAIN_SERVICE: &str = "gemini";
pub(crate) const KEYCHAIN_ACCOUNT_UNIFIED: &str = "antigravity-unified";
pub(crate) const KEYCHAIN_ACCOUNT_LEGACY: &str = "antigravity";
const KEYCHAIN_ACCOUNTS: [&str; 2] = [KEYCHAIN_ACCOUNT_UNIFIED, KEYCHAIN_ACCOUNT_LEGACY];
const UNIFIED_SESSION_FILE: &str = "antigravity-unified-session";

/// `~/Library/Application Support/Antigravity/` 下与登录态关联的文件与键名。
const SCOPE_FILE: &str = "credential-user-scope";
const APP_STORAGE_FILE: &str = "app_storage.json";
const KEY_LAST_LOGIN_USERNAME: &str = "agy.onboarding.lastLoginUsername";
const KEY_LAST_LOGIN_GCP_TOS: &str = "agy.onboarding.lastLoginIsGcpTos";

/// macOS `security` 命令在条目不存在时返回的退出码（`errSecItemNotFound`）。
const EXIT_ITEM_NOT_FOUND: i32 = 44;

/// 一次完整的 Antigravity 实时登录快照（用于冷备份、身份比对与回滚恢复）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveSnapshot {
    /// Keychain 账号槽位（`antigravity-unified` 或 `antigravity`；历史旧备份缺失该字段时按 `antigravity` 写回）。
    pub keychain_account: String,
    /// Keychain 中的原始不透明凭据字符串（按原样保存与写回，绝不解析篡改）。
    pub keychain_payload: String,
    /// `credential-user-scope` 里的稳定用户作用域标识（例如 `u111dd21f614fffde`）。
    pub user_scope: String,
    /// `app_storage.json` 中的最近登录邮箱/用户名。
    pub last_login_username: String,
    /// `app_storage.json` 中的 `agy.onboarding.lastLoginIsGcpTos` 原始值。
    pub last_login_is_gcp_tos: Option<Value>,
}

impl LiveSnapshot {
    /// 校验快照是否包含非空的 Keychain 凭据以及合法的槽位标识。
    pub fn is_valid(&self) -> bool {
        !self.keychain_payload.trim().is_empty()
            && target_keychain_account(&self.keychain_account).is_ok()
    }
}

/// 将快照中的 Keychain 账号槽位解析为受支持的静态常量；
/// 历史旧备份未记录该字段（空串）时显式按旧槽位 `antigravity` 处理，非法值直接报错拒绝。
pub(crate) fn target_keychain_account(raw: &str) -> Result<&'static str, String> {
    match raw.trim() {
        KEYCHAIN_ACCOUNT_UNIFIED => Ok(KEYCHAIN_ACCOUNT_UNIFIED),
        KEYCHAIN_ACCOUNT_LEGACY | "" => Ok(KEYCHAIN_ACCOUNT_LEGACY),
        other => Err(format!("不支持的 Antigravity Keychain 槽位: {other}")),
    }
}

/// 抽象 Antigravity 凭据存储后端，便于单元测试完全隔离运行而不触碰本机 Keychain。
pub trait CredentialBackend {
    /// 读取当前实时登录快照；未登录时返回 `Ok(None)`。
    fn read_live(&self) -> Result<Option<LiveSnapshot>, String>;
    /// 旧版切换可能遗留未被客户端选中的凭据，写入前须确认已有备份。
    fn inactive_payload(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// 将指定快照原子写入当前实时登录存储，并回读校验写入完整性。
    fn write_live(&self, snapshot: &LiveSnapshot) -> Result<(), String>;
    /// 清空当前实时登录态（用于登出后添加新账号）。
    fn clear_live(&self) -> Result<(), String>;
}

/// 将系统钥匙串与选槽逻辑隔离，测试可在临时目录完整运行文件读写及回滚。
#[cfg(target_os = "macos")]
trait Keychain {
    fn read(&self, account: &str) -> Result<Option<String>, String>;
    fn write(&self, account: &str, payload: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

#[cfg(target_os = "macos")]
struct SystemKeychain;

#[cfg(target_os = "macos")]
impl Keychain for SystemKeychain {
    fn read(&self, account: &str) -> Result<Option<String>, String> {
        read_keychain_payload(account)
    }

    fn write(&self, account: &str, payload: &str) -> Result<(), String> {
        write_keychain_payload(account, payload)
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        delete_keychain_payload(account)
    }
}

/// macOS 真实后端：同步系统钥匙串、统一登录标记与桌面端身份文件。
#[cfg(target_os = "macos")]
pub struct MacAntigravityBackend {
    app_support_dir: PathBuf,
    unified_session: PathBuf,
    keychain: Box<dyn Keychain>,
}

#[cfg(target_os = "macos")]
impl MacAntigravityBackend {
    /// 构造默认 macOS Antigravity 桌面版凭据后端。
    pub fn new() -> Result<Self, String> {
        let home = dirs::home_dir().ok_or("无法解析用户主目录")?;
        Ok(Self::from_home(&home, Box::new(SystemKeychain)))
    }

    fn from_home(home: &Path, keychain: Box<dyn Keychain>) -> Self {
        Self {
            app_support_dir: home
                .join("Library")
                .join("Application Support")
                .join("Antigravity"),
            unified_session: home.join(".gemini").join(UNIFIED_SESSION_FILE),
            keychain,
        }
    }

    /// Antigravity 2.42 按空标记文件是否存在选槽。另一槽即便有值也不是当前登录。
    fn active_slot(&self) -> Result<&'static str, String> {
        match fs::symlink_metadata(&self.unified_session) {
            Ok(meta) if meta.is_file() && meta.len() == 0 => Ok(KEYCHAIN_ACCOUNT_UNIFIED),
            Ok(_) => Err(format!(
                "Antigravity 统一登录标记异常，已保留原文件，请检查 {}",
                self.unified_session.display()
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(KEYCHAIN_ACCOUNT_LEGACY),
            Err(e) => Err(format!("读取 Antigravity 统一登录标记失败: {e}")),
        }
    }

    /// 标记只表示槽位，不存凭据。创建时禁止覆盖已有文件，回滚时同样按原槽位恢复。
    fn select_slot(&self, slot: &str) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;

        let target = target_keychain_account(slot)?;
        if self.active_slot()? == target {
            return Ok(());
        }
        if target == KEYCHAIN_ACCOUNT_UNIFIED {
            let parent = self
                .unified_session
                .parent()
                .ok_or("统一登录标记路径无效")?;
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建 Antigravity 登录目录失败: {e}"))?;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.unified_session)
                .map_err(|e| format!("创建 Antigravity 统一登录标记失败: {e}"))?;
        } else {
            fs::remove_file(&self.unified_session)
                .map_err(|e| format!("移除 Antigravity 统一登录标记失败: {e}"))?;
        }
        if self.active_slot()? != target {
            return Err("Antigravity 登录标记已被其他进程修改，请刷新后重试".into());
        }
        Ok(())
    }

    /// 读取 `credential-user-scope` 文件；不存在时返回空字符串。
    fn read_user_scope(&self) -> Result<String, String> {
        let path = self.app_support_dir.join(SCOPE_FILE);
        match fs::read_to_string(&path) {
            Ok(value) => Ok(value.trim().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(format!("读取 {} 失败: {e}", path.display())),
        }
    }

    /// 删除 `credential-user-scope` 文件；文件原本不存在时视为成功。
    fn remove_user_scope(&self) -> Result<(), String> {
        let path = self.app_support_dir.join(SCOPE_FILE);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("清理 {} 失败: {e}", path.display())),
        }
    }

    /// 读取 `app_storage.json` 中的最近登录邮箱与 GCP ToS 标记。
    fn read_app_storage_login(&self) -> Result<(String, Option<Value>), String> {
        let map = read_json_object(&self.app_support_dir.join(APP_STORAGE_FILE))?;
        let username = map
            .get(KEY_LAST_LOGIN_USERNAME)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let tos = map.get(KEY_LAST_LOGIN_GCP_TOS).cloned();
        Ok((username, tos))
    }

    /// 更新 `app_storage.json` 的登录元数据键，保留该文件内其余所有设置不变。
    fn write_app_storage_login(
        &self,
        username: &str,
        is_gcp_tos: Option<&Value>,
    ) -> Result<(), String> {
        let path = self.app_support_dir.join(APP_STORAGE_FILE);
        if !path.exists() && username.is_empty() && is_gcp_tos.is_none() {
            return Ok(());
        }
        let mut map = read_json_object(&path)?;
        if username.trim().is_empty() {
            map.remove(KEY_LAST_LOGIN_USERNAME);
        } else {
            map.insert(
                KEY_LAST_LOGIN_USERNAME.to_string(),
                Value::String(username.trim().to_string()),
            );
        }
        match is_gcp_tos {
            Some(value) => {
                map.insert(KEY_LAST_LOGIN_GCP_TOS.to_string(), value.clone());
            }
            None => {
                map.remove(KEY_LAST_LOGIN_GCP_TOS);
            }
        }
        let bytes = serde_json::to_vec_pretty(&Value::Object(map)).map_err(|e| e.to_string())?;
        atomic_write(&path, &bytes)
            .map_err(|error| format!("写入 {} 失败: {error}", path.display()))
    }
}

#[cfg(target_os = "macos")]
impl CredentialBackend for MacAntigravityBackend {
    /// 与桌面端选取同一槽位，防止把未生效的旧凭据当成当前登录并覆盖归档。
    fn read_live(&self) -> Result<Option<LiveSnapshot>, String> {
        let keychain_account = self.active_slot()?;
        let Some(keychain_payload) = self.keychain.read(keychain_account)? else {
            return Ok(None);
        };
        let user_scope = self.read_user_scope()?;
        let (last_login_username, last_login_is_gcp_tos) = self.read_app_storage_login()?;
        if self.active_slot()? != keychain_account {
            return Err("读取期间 Antigravity 登录已变化，请刷新后重试".into());
        }
        Ok(Some(LiveSnapshot {
            keychain_account: keychain_account.to_string(),
            keychain_payload,
            user_scope,
            last_login_username,
            last_login_is_gcp_tos,
        }))
    }

    fn inactive_payload(&self) -> Result<Option<String>, String> {
        let inactive = if self.active_slot()? == KEYCHAIN_ACCOUNT_UNIFIED {
            KEYCHAIN_ACCOUNT_LEGACY
        } else {
            KEYCHAIN_ACCOUNT_UNIFIED
        };
        self.keychain.read(inactive)
    }

    /// 先校验凭据并切换标记，再删除另一槽位，避免标记写入失败时丢失原登录。
    fn write_live(&self, snapshot: &LiveSnapshot) -> Result<(), String> {
        if !snapshot.is_valid() {
            return Err("Antigravity 凭据备份无效".to_string());
        }
        let target_account = target_keychain_account(&snapshot.keychain_account)?;
        self.keychain
            .write(target_account, &snapshot.keychain_payload)?;
        self.select_slot(target_account)?;
        for account in KEYCHAIN_ACCOUNTS {
            if account != target_account {
                self.keychain.delete(account)?;
            }
        }

        let scope_path = self.app_support_dir.join(SCOPE_FILE);
        if snapshot.user_scope.trim().is_empty() {
            self.remove_user_scope()?;
        } else {
            atomic_write_private(&scope_path, snapshot.user_scope.trim().as_bytes())
                .map_err(|error| format!("写入 {} 失败: {error}", scope_path.display()))?;
        }

        self.write_app_storage_login(
            &snapshot.last_login_username,
            snapshot.last_login_is_gcp_tos.as_ref(),
        )?;
        Ok(())
    }

    /// 清空 Keychain 新旧两个槽位的登录条目以及关联的身份状态键。
    fn clear_live(&self) -> Result<(), String> {
        for account in KEYCHAIN_ACCOUNTS {
            self.keychain.delete(account)?;
        }
        self.select_slot(KEYCHAIN_ACCOUNT_LEGACY)?;
        self.remove_user_scope()?;
        self.write_app_storage_login("", None)?;
        Ok(())
    }
}

/// 非 macOS 平台后端占位，返回清晰提示信息。
#[cfg(not(target_os = "macos"))]
pub struct UnsupportedBackend;

#[cfg(not(target_os = "macos"))]
impl CredentialBackend for UnsupportedBackend {
    fn read_live(&self) -> Result<Option<LiveSnapshot>, String> {
        Err("Antigravity 账号切换目前仅支持 macOS".to_string())
    }

    fn write_live(&self, _snapshot: &LiveSnapshot) -> Result<(), String> {
        Err("Antigravity 账号切换目前仅支持 macOS".to_string())
    }

    fn clear_live(&self) -> Result<(), String> {
        Err("Antigravity 账号切换目前仅支持 macOS".to_string())
    }
}

/// 构造当前平台默认凭据后端。
pub fn default_backend() -> Result<Box<dyn CredentialBackend>, String> {
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(MacAntigravityBackend::new()?))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(Box::new(UnsupportedBackend))
    }
}

/// 读取 JSON 对象文件；若文件不存在则返回空 Map。
#[cfg(target_os = "macos")]
fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err(format!("{} 不是合法的 JSON 对象", path.display())),
            Err(error) => Err(format!("解析 {} 失败: {error}", path.display())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(format!("读取 {} 失败: {error}", path.display())),
    }
}

/// 通过 `/usr/bin/security find-generic-password` 读取指定槽位的 Antigravity Keychain 凭据。
#[cfg(target_os = "macos")]
fn read_keychain_payload(account: &str) -> Result<Option<String>, String> {
    let output = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            account,
            "-w",
        ])
        .output()
        .map_err(|error| format!("调用 macOS Keychain 失败: {error}"))?;

    if output.status.code() == Some(EXIT_ITEM_NOT_FOUND) {
        return Ok(None);
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("读取 Antigravity Keychain 凭据（{account}）失败")
        } else {
            format!("读取 Antigravity Keychain 凭据（{account}）失败: {stderr}")
        });
    }

    let payload = String::from_utf8_lossy(&output.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_string();
    if payload.is_empty() {
        Ok(None)
    } else {
        Ok(Some(payload))
    }
}

/// 通过 `security -i` 标准输入管道配合 `-X <hex>` 写入指定槽位，避免凭据暴露在进程命令行，并回读校验。
#[cfg(target_os = "macos")]
fn write_keychain_payload(account: &str, payload: &str) -> Result<(), String> {
    let hex_payload = encode_hex(payload.as_bytes());
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("启动 macOS security 进程失败: {error}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let command_line = format!(
            "add-generic-password -U -s {KEYCHAIN_SERVICE} -a {account} -X {hex_payload}\n"
        );
        stdin
            .write_all(command_line.as_bytes())
            .map_err(|error| format!("向 Keychain 写入凭据失败: {error}"))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|error| format!("等待 Keychain 写入完成失败: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("写入 Antigravity Keychain 凭据（{account}）失败")
        } else {
            format!("写入 Antigravity Keychain 凭据（{account}）失败: {stderr}")
        });
    }

    // `security -i` 即使内部子命令失败也可能返回 0，因此必须回读校验确保数据准确落库。
    let verified = read_keychain_payload(account)?;
    if verified.as_deref() != Some(payload) {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("Antigravity Keychain 凭据（{account}）回读校验失败")
        } else {
            format!("Antigravity Keychain 凭据（{account}）回读校验失败: {stderr}")
        });
    }
    Ok(())
}

/// 删除 Keychain 中指定槽位的 Antigravity 登录项；若原本就不存在则视为成功。
#[cfg(target_os = "macos")]
fn delete_keychain_payload(account: &str) -> Result<(), String> {
    let output = Command::new("/usr/bin/security")
        .args([
            "delete-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            account,
        ])
        .output()
        .map_err(|error| format!("调用 macOS Keychain 删除失败: {error}"))?;

    if output.status.success() || output.status.code() == Some(EXIT_ITEM_NOT_FOUND) {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        format!("清除 Antigravity Keychain 凭据（{account}）失败")
    } else {
        format!("清除 Antigravity Keychain 凭据（{account}）失败: {stderr}")
    })
}

/// 将任意字节切片编码为小写十六进制字符串，供 `security add-generic-password -X` 安全写入。
#[cfg(any(target_os = "macos", test))]
fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// 只替换钥匙串，使用真实的登录标记、scope、app_storage 和读写路径。
#[cfg(all(test, target_os = "macos"))]
pub(super) fn isolated_backend(home: &Path) -> MacAntigravityBackend {
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemoryKeychain(RefCell<HashMap<String, String>>);

    impl Keychain for MemoryKeychain {
        fn read(&self, account: &str) -> Result<Option<String>, String> {
            Ok(self.0.borrow().get(account).cloned())
        }

        fn write(&self, account: &str, payload: &str) -> Result<(), String> {
            self.0.borrow_mut().insert(account.into(), payload.into());
            Ok(())
        }

        fn delete(&self, account: &str) -> Result<(), String> {
            self.0.borrow_mut().remove(account);
            Ok(())
        }
    }

    MacAntigravityBackend::from_home(home, Box::<MemoryKeychain>::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_hex_cleanly() {
        assert_eq!(encode_hex(b"Ab0+"), "4162302b");
    }

    #[test]
    fn resolves_supported_and_legacy_keychain_accounts() {
        assert_eq!(
            target_keychain_account("antigravity-unified").unwrap(),
            KEYCHAIN_ACCOUNT_UNIFIED
        );
        assert_eq!(
            target_keychain_account("antigravity").unwrap(),
            KEYCHAIN_ACCOUNT_LEGACY
        );
        // 历史旧备份缺失 keychainAccount 字段时，空串显式回退至旧槽位 antigravity。
        assert_eq!(
            target_keychain_account("").unwrap(),
            KEYCHAIN_ACCOUNT_LEGACY
        );
        assert!(target_keychain_account("unknown-slot").is_err());
    }

    #[test]
    fn legacy_snapshot_json_without_keychain_account_remains_valid() {
        let raw = r#"{
            "keychainPayload": "legacy-opaque-blob",
            "userScope": "u-legacy",
            "lastLoginUsername": "legacy@example.test",
            "lastLoginIsGcpTos": "false"
        }"#;
        let snap: LiveSnapshot = serde_json::from_str(raw).unwrap();
        assert_eq!(snap.keychain_account, "");
        assert!(snap.is_valid());
        assert_eq!(
            target_keychain_account(&snap.keychain_account).unwrap(),
            KEYCHAIN_ACCOUNT_LEGACY
        );

        let invalid = LiveSnapshot {
            keychain_account: "evil-slot\n".to_string(),
            keychain_payload: "opaque".to_string(),
            ..Default::default()
        };
        assert!(!invalid.is_valid());
    }

    /// 实机只读冒烟测试（默认忽略，手动运行）：校验读取当前 Antigravity Keychain 与 scope（不输出任何凭据内容）。
    #[test]
    #[ignore]
    fn live_antigravity_read_smoke() {
        let backend = default_backend().unwrap();
        let snapshot = backend.read_live().unwrap();
        assert!(
            snapshot.as_ref().is_some_and(LiveSnapshot::is_valid),
            "expected an active Antigravity login in macOS Keychain"
        );
        let snap = snapshot.unwrap();
        assert!(
            KEYCHAIN_ACCOUNTS.contains(&snap.keychain_account.as_str()),
            "unexpected keychain slot: {}",
            snap.keychain_account
        );
        println!(
            "live Antigravity snapshot ok: slot={}, has_payload={}, has_scope={}, has_email={}",
            snap.keychain_account,
            snap.is_valid(),
            !snap.user_scope.is_empty(),
            !snap.last_login_username.is_empty()
        );
    }
}
