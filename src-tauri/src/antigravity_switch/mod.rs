//! Antigravity 桌面版账号切换模块：管理账号冷备份、待登录自动收录、ClashFast 节点绑定与应用重启。
//!
//! 架构设计：
//! 1. 使用全局互斥锁 `SWITCH_LOCK` 串行化所有状态读取、切换、增删改与后台保鲜任务；
//! 2. 凭据操作通过 `CredentialBackend` 抽象，真实环境走 macOS Keychain + Application Support，
//!    测试环境可完全内存隔离运行，绝不触碰宿主机登录态；
//! 3. 切换/添加/更新已绑定节点账号时，先预检 ClashFast 节点（fail-closed），
//!    再退出 `Antigravity.app`、原子替换凭据，最后按需注入代理参数重启生效。

pub mod keychain;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use keychain::{CredentialBackend, LiveSnapshot};

use crate::app_control::{self, ClientSwitch, Restart};
use crate::clashfast::{ProxyRelayManager, ProxyTarget};
use crate::switch_util::{atomic_write_private, new_id, ClashFastNodeBinding};

const METADATA_FILE: &str = "metadata.json";
const ACCOUNTS_DIR: &str = "accounts";

/// 全局互斥锁：串行化所有对 `antigravity-switch/` 目录与实时凭据的读写操作。
static SWITCH_LOCK: Mutex<()> = Mutex::new(());

/// 获取 Antigravity 全局切换锁。
fn lock_switch() -> Result<MutexGuard<'static, ()>, String> {
    SWITCH_LOCK
        .lock()
        .map_err(|_| "Antigravity 切换锁不可用".to_string())
}

/// 已收录的 Antigravity 账号元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityAccount {
    pub id: String,
    pub name: String,
    /// 可选绑定的 ClashFast 节点；`node_id` 为空串表示不指定节点。
    #[serde(default)]
    pub clashfast_node: ClashFastNodeBinding,
}

/// 正在等待用户于 Antigravity 登录的新账号占位记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityPendingAccount {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub clashfast_node: ClashFastNodeBinding,
}

/// 最近一次主动选择的账号记录（用于同身份消歧）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravitySelection {
    pub id: String,
    pub name: String,
}

/// 持久化于 `antigravity-switch/metadata.json` 的元数据。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    #[serde(default)]
    pub accounts: Vec<AntigravityAccount>,
    #[serde(default)]
    pub selection: Option<AntigravitySelection>,
    #[serde(default)]
    pub pending_account: Option<AntigravityPendingAccount>,
}

/// 返回给前端的 Antigravity 账号切换完整状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravitySwitchState {
    pub accounts: Vec<AntigravityAccount>,
    /// 当前实时登录匹配的账号 ID；未匹配时为空字符串。
    pub live_account_id: String,
    /// 当前活跃账号 ID（与 `live_account_id` 保持一致）。
    pub current_account_id: String,
    pub pending_account: Option<AntigravityPendingAccount>,
    /// 检测到本机已登录但尚未收录的账号，提示用户先收录或添加时为其命名。
    pub requires_current_account_name: bool,
    /// 本次读取期间刚刚自动收录完成的新账号。
    pub captured_account: Option<AntigravityAccount>,
}

/// 每次 Antigravity 变更命令的标准返回结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravitySwitchResult {
    pub state: AntigravitySwitchState,
    pub changed: bool,
    pub message: String,
}

/// 获取 `antigravity-switch` 存储根目录。
pub fn store_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("antigravity-switch")
}

/// 读取 Antigravity 当前切换状态（含待登录自动收录与活跃凭据保鲜）。
pub fn state(
    cache_dir: &Path,
    manager: &ProxyRelayManager,
) -> Result<AntigravitySwitchState, String> {
    let _guard = lock_switch()?;
    let backend = keychain::default_backend()?;
    let state = state_with_backend(&store_dir(cache_dir), backend.as_ref())?;
    if !state.node_id().is_empty()
        && manager
            .active_local_port(ProxyTarget::Antigravity)
            .is_none()
    {
        manager.restore_saved(ProxyTarget::Antigravity, state.node_id())?;
    }
    Ok(state)
}

impl AntigravitySwitchState {
    /// 获取当前活跃（或待登录占位）账号绑定的 ClashFast 节点 ID；未绑定时返回空串。
    fn node_id(&self) -> &str {
        if self.current_account_id.is_empty() {
            return self
                .pending_account
                .as_ref()
                .map_or("", |p| &p.clashfast_node.node_id);
        }
        self.accounts
            .iter()
            .find(|a| a.id == self.current_account_id)
            .map_or("", |a| &a.clashfast_node.node_id)
    }
}

/// 在持有切换锁的前提下，按当前开关状态与实时身份同步 Antigravity 本地代理中转。
pub(crate) fn sync_relay(
    cache: &Path,
    manager: &ProxyRelayManager,
    enabled: impl Fn() -> bool,
) -> Result<(), String> {
    let _guard = lock_switch()?;
    let target = ProxyTarget::Antigravity;
    if !enabled() {
        return manager.restore_saved(target, "");
    }
    let backend = keychain::default_backend()?;
    let state = read_state_with_backend(&store_dir(cache), backend.as_ref())?;
    manager.restore_saved(target, state.node_id())
}

/// 构造 Antigravity 桌面端两阶段切换器。
fn client(manager: &ProxyRelayManager) -> ClientSwitch<'_> {
    ClientSwitch {
        manager,
        target: ProxyTarget::Antigravity,
        bundle: app_control::resolve_antigravity_app(),
        debug_port: None,
    }
}

/// 后台保鲜任务：同步当前活跃 Antigravity 账号轮换后的 Keychain 凭据回归档。
pub fn refresh_live_archive(cache_dir: &Path) -> bool {
    let Ok(_guard) = lock_switch() else {
        return false;
    };
    let Ok(backend) = keychain::default_backend() else {
        return false;
    };
    refresh_live_archive_with_backend(&store_dir(cache_dir), backend.as_ref())
}

/// 收录当前已登录的 Antigravity 账号（不退出登录；若绑定了节点且应用运行中则带代理重启生效）。
pub fn capture_account(
    cache_dir: &Path,
    name: &str,
    clashfast_node: &ClashFastNodeBinding,
    clashfast: &ProxyRelayManager,
) -> Result<AntigravitySwitchResult, String> {
    let _guard = lock_switch()?;
    let store = store_dir(cache_dir);
    let backend = keychain::default_backend()?;
    let normalized = clashfast_node.normalized();

    let capture = || capture_current_with_backend(&store, backend.as_ref(), name, &normalized);
    let account = if normalized.is_empty()
        && clashfast
            .active_local_port(ProxyTarget::Antigravity)
            .is_none()
    {
        capture()?
    } else {
        client(clashfast).run(&normalized.node_id, Restart::IfRunning, capture)?
    };

    Ok(AntigravitySwitchResult {
        state: state_with_backend(&store, backend.as_ref())?,
        changed: true,
        message: format!("已收录账号 {}", account.name),
    })
}

/// 开始添加新 Antigravity 账号：退出旧客户端、备份并清空实时凭据，再应用节点启动登录。
pub fn begin_add_account(
    cache_dir: &Path,
    name: &str,
    current_account_name: &str,
    clashfast_node: &ClashFastNodeBinding,
    clashfast: &ProxyRelayManager,
) -> Result<AntigravitySwitchResult, String> {
    let _guard = lock_switch()?;
    let store = store_dir(cache_dir);
    let backend = keychain::default_backend()?;
    let normalized = clashfast_node.normalized();
    ensure_inactive_archived(&store, &load_metadata(&store)?, backend.as_ref())?;
    let pending = client(clashfast).run(&normalized.node_id, Restart::Always, || {
        begin_add_with_backend(
            &store,
            backend.as_ref(),
            name,
            current_account_name,
            &normalized,
        )
    })?;

    Ok(AntigravitySwitchResult {
        state: state_with_backend(&store, backend.as_ref())?,
        changed: true,
        message: format!("请在 Antigravity 中登录 {}", pending.name),
    })
}

/// 切换到指定 Antigravity 账号：退出旧进程、替换 Keychain 与状态文件、提交代理后重启。
pub fn switch_account(
    cache_dir: &Path,
    account_id: &str,
    clashfast: &ProxyRelayManager,
) -> Result<AntigravitySwitchResult, String> {
    let _guard = lock_switch()?;
    let store = store_dir(cache_dir);
    let backend = keychain::default_backend()?;

    let target = load_switch_target(&store, account_id)?;
    let metadata = load_metadata(&store)?;
    ensure_inactive_archived(&store, &metadata, backend.as_ref())?;
    if let Some(live) = backend.read_live()? {
        if matching_account(
            &store,
            &metadata.accounts,
            metadata.selection.as_ref(),
            &live,
        )
        .is_none()
        {
            return Err("当前 Antigravity 登录尚未收录，请先收录当前账号再切换".into());
        }
    }
    let (account, changed) =
        client(clashfast).run(&target.clashfast_node.node_id, Restart::Always, || {
            switch_with_backend(&store, backend.as_ref(), account_id)
        })?;

    Ok(AntigravitySwitchResult {
        state: state_with_backend(&store, backend.as_ref())?,
        changed: true,
        message: if changed {
            format!(
                "已恢复账号 {} 的本地凭据，已请求启动 Antigravity",
                account.name
            )
        } else {
            format!("已请求重启 Antigravity，当前账号 {}", account.name)
        },
    })
}

/// 修改 Antigravity 账号名称与可选 ClashFast 节点；若修改了当前活跃账号的节点，立即更新中转并重启客户端。
pub fn update_account(
    cache_dir: &Path,
    account_id: &str,
    name: &str,
    clashfast_node: &ClashFastNodeBinding,
    clashfast: &ProxyRelayManager,
) -> Result<AntigravitySwitchResult, String> {
    let _guard = lock_switch()?;
    let store = store_dir(cache_dir);
    let backend = keychain::default_backend()?;
    let normalized = clashfast_node.normalized();

    let before = read_state_with_backend(&store, backend.as_ref())?;
    let affects_live = before.current_account_id == account_id
        || (before.current_account_id.is_empty()
            && before
                .pending_account
                .as_ref()
                .is_some_and(|p| p.id == account_id));
    let update = || update_with_backend(&store, backend.as_ref(), account_id, name, &normalized);
    let (account, changed, _) = if affects_live && before.node_id() != normalized.node_id {
        client(clashfast).run(&normalized.node_id, Restart::IfRunning, || {
            let after = read_state_with_backend(&store, backend.as_ref())?;
            if before.live_account_id != after.live_account_id {
                return Err("退出期间 Antigravity 登录已变化，请刷新后重试".into());
            }
            update()
        })?
    } else {
        update()?
    };

    Ok(AntigravitySwitchResult {
        state: state_with_backend(&store, backend.as_ref())?,
        changed,
        message: format!("已更新账号 {}", account.name),
    })
}

/// 删除未激活的 Antigravity 账号或取消待登录占位。
pub fn delete_account(
    cache_dir: &Path,
    account_id: &str,
    clashfast: &ProxyRelayManager,
) -> Result<AntigravitySwitchResult, String> {
    let _guard = lock_switch()?;
    let store = store_dir(cache_dir);
    let backend = keychain::default_backend()?;
    let before = read_state_with_backend(&store, backend.as_ref())?;
    let cancel_bound = before
        .pending_account
        .as_ref()
        .is_some_and(|p| p.id == account_id && !p.clashfast_node.is_empty());
    let delete = || delete_with_backend(&store, backend.as_ref(), account_id);
    let account = if cancel_bound {
        let node = if before.live_account_id.is_empty() {
            ""
        } else {
            before.node_id()
        };
        client(clashfast).run(node, Restart::IfRunning, delete)?
    } else {
        delete()?
    };
    Ok(AntigravitySwitchResult {
        state: state_with_backend(&store, backend.as_ref())?,
        changed: true,
        message: format!("已删除账号 {}", account.name),
    })
}

// --- 核心状态机与归档逻辑（支持注入 CredentialBackend 以便全量单元测试） --------

/// 带后端抽象的完整状态读取（先尝试自动收录 pending 账号，再返回当前快照）。
fn state_with_backend(
    store_dir: &Path,
    backend: &dyn CredentialBackend,
) -> Result<AntigravitySwitchState, String> {
    let captured = reconcile_pending_with_backend(store_dir, backend)?;
    let mut state = read_state_with_backend(store_dir, backend)?;
    state.captured_account = captured;
    Ok(state)
}

/// 读取当前实时凭据并与已收录账号匹配，同步刷新活跃归档。
fn read_state_with_backend(
    store_dir: &Path,
    backend: &dyn CredentialBackend,
) -> Result<AntigravitySwitchState, String> {
    let metadata = load_metadata(store_dir)?;
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts);
    let live = backend.read_live()?;

    if let Some(ref snapshot) = live {
        refresh_archive(store_dir, &metadata.accounts, selection.as_ref(), snapshot);
    }

    let live_account_id = live
        .as_ref()
        .and_then(|snapshot| {
            matching_account(store_dir, &metadata.accounts, selection.as_ref(), snapshot)
        })
        .map(|account| account.id)
        .unwrap_or_default();

    let has_live = live.as_ref().is_some_and(LiveSnapshot::is_valid);
    Ok(AntigravitySwitchState {
        accounts: metadata.accounts,
        current_account_id: live_account_id.clone(),
        requires_current_account_name: has_live && live_account_id.is_empty(),
        live_account_id,
        pending_account: metadata.pending_account,
        captured_account: None,
    })
}

/// 刷新当前已登录 Antigravity 账号的归档快照，返回是否发生了实际写入。
fn refresh_live_archive_with_backend(store_dir: &Path, backend: &dyn CredentialBackend) -> bool {
    let Ok(metadata) = load_metadata(store_dir) else {
        return false;
    };
    if metadata.accounts.is_empty() {
        return false;
    }
    let Ok(Some(live)) = backend.read_live() else {
        return false;
    };
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts);
    let Some(account) = matching_account(store_dir, &metadata.accounts, selection.as_ref(), &live)
    else {
        return false;
    };
    let before = read_archive(store_dir, &account.id).ok();
    if before.as_ref() == Some(&live) {
        return false;
    }
    write_archive(store_dir, &account.id, &live).is_ok()
}

/// 收录当前实时登录的 Antigravity 账号。
fn capture_current_with_backend(
    store_dir: &Path,
    backend: &dyn CredentialBackend,
    name: &str,
    clashfast_node: &ClashFastNodeBinding,
) -> Result<AntigravityAccount, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("账号名称不能为空".to_string());
    }
    let mut metadata = load_metadata(store_dir)?;
    validate_unique_name(name, None, &metadata)?;

    let live = backend
        .read_live()?
        .filter(LiveSnapshot::is_valid)
        .ok_or("未检测到当前登录的 Antigravity 账号".to_string())?;
    if let Some(existing) = matching_account(store_dir, &metadata.accounts, None, &live) {
        return Err(format!("当前登录账号已收录为「{}」", existing.name));
    }

    let account = AntigravityAccount {
        id: new_id(),
        name: name.to_string(),
        clashfast_node: clashfast_node.normalized(),
    };
    write_archive(store_dir, &account.id, &live)?;

    metadata.accounts.push(account.clone());
    metadata.selection = Some(AntigravitySelection {
        id: account.id.clone(),
        name: account.name.clone(),
    });
    if let Err(error) = save_metadata(store_dir, &metadata) {
        let _ = fs::remove_file(archive_path(store_dir, &account.id));
        return Err(error);
    }
    Ok(account)
}

/// 进入添加新 Antigravity 账号流程：已登录则先保底归档，未登录则直接创建待登录占位。
fn begin_add_with_backend(
    store_dir: &Path,
    backend: &dyn CredentialBackend,
    name: &str,
    current_account_name: &str,
    clashfast_node: &ClashFastNodeBinding,
) -> Result<AntigravityPendingAccount, String> {
    let target_name = name.trim();
    if target_name.is_empty() {
        return Err("新账号名称不能为空".to_string());
    }
    let mut metadata = load_metadata(store_dir)?;
    if metadata.pending_account.is_some() {
        return Err("已有账号正在等待登录".to_string());
    }
    validate_unique_name(target_name, None, &metadata)?;

    let live = backend.read_live()?;
    if live.as_ref().is_some_and(|snapshot| !snapshot.is_valid()) {
        return Err("Antigravity 当前凭据无效，已中止操作".into());
    }
    ensure_inactive_archived(store_dir, &metadata, backend)?;
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts);
    let previous_metadata = metadata.clone();
    let mut created_archive: Option<PathBuf> = None;

    if let Some(ref live_snapshot) = live {
        let preserved = match matching_account(
            store_dir,
            &metadata.accounts,
            selection.as_ref(),
            live_snapshot,
        ) {
            Some(account) => {
                ensure_archived(store_dir, &account.id, live_snapshot)?;
                account
            }
            None => {
                let preserved_name = current_account_name.trim();
                if preserved_name.is_empty() {
                    return Err("当前登录账号尚未收录，请先为其命名".to_string());
                }
                if preserved_name.eq_ignore_ascii_case(target_name) {
                    return Err("当前账号名称与新账号名称不能相同".to_string());
                }
                validate_unique_name(preserved_name, None, &metadata)?;
                let account = AntigravityAccount {
                    id: new_id(),
                    name: preserved_name.to_string(),
                    clashfast_node: ClashFastNodeBinding::default(),
                };
                write_archive(store_dir, &account.id, live_snapshot)?;
                metadata.accounts.push(account.clone());
                created_archive = Some(archive_path(store_dir, &account.id));
                account
            }
        };
        metadata.selection = Some(AntigravitySelection {
            id: preserved.id.clone(),
            name: preserved.name.clone(),
        });
    }

    let pending = AntigravityPendingAccount {
        id: new_id(),
        name: target_name.to_string(),
        clashfast_node: clashfast_node.normalized(),
    };
    metadata.pending_account = Some(pending.clone());
    if let Err(error) = save_metadata(store_dir, &metadata) {
        if let Some(path) = created_archive {
            let _ = fs::remove_file(path);
        }
        return Err(error);
    }

    if let Err(error) = backend.clear_live() {
        // 先恢复现场，再撤回元数据。恢复失败时保留可找回的归档。
        if let Some(ref snapshot) = live {
            backend
                .write_live(snapshot)
                .map_err(|rollback| format!("{error}；恢复原登录失败，已保留备份: {rollback}"))?;
        }
        save_metadata(store_dir, &previous_metadata)
            .map_err(|rollback| format!("{error}；恢复账号记录失败: {rollback}"))?;
        if let Some(path) = created_archive {
            let _ = fs::remove_file(path);
        }
        return Err(error);
    }
    Ok(pending)
}

/// 轮询检查待登录 Antigravity 账号是否已登录完成；若检测到全新身份则自动归档收录。
fn reconcile_pending_with_backend(
    store_dir: &Path,
    backend: &dyn CredentialBackend,
) -> Result<Option<AntigravityAccount>, String> {
    let mut metadata = load_metadata(store_dir)?;
    let Some(pending) = metadata.pending_account.clone() else {
        return Ok(None);
    };
    let Some(live) = backend.read_live()?.filter(LiveSnapshot::is_valid) else {
        return Ok(None);
    };
    // 若与已收录账号身份重合，说明用户登回了旧账号，不能误收为新账号。
    if matching_account(store_dir, &metadata.accounts, None, &live).is_some() {
        return Ok(None);
    }

    let account = AntigravityAccount {
        id: pending.id,
        name: pending.name,
        clashfast_node: pending.clashfast_node,
    };
    write_archive(store_dir, &account.id, &live)?;
    metadata.accounts.push(account.clone());
    metadata.selection = Some(AntigravitySelection {
        id: account.id.clone(),
        name: account.name.clone(),
    });
    metadata.pending_account = None;
    if let Err(error) = save_metadata(store_dir, &metadata) {
        let _ = fs::remove_file(archive_path(store_dir, &account.id));
        return Err(error);
    }
    Ok(Some(account))
}

/// 校验目标 Antigravity 账号及其归档快照是否有效。
fn load_switch_target(store_dir: &Path, account_id: &str) -> Result<AntigravityAccount, String> {
    let metadata = load_metadata(store_dir)?;
    let account = metadata
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .cloned()
        .ok_or("账号不存在".to_string())?;
    let snapshot = read_archive(store_dir, &account.id)?;
    if !snapshot.is_valid() {
        return Err("账号凭据备份无效".to_string());
    }
    Ok(account)
}

/// 执行 Antigravity 凭据快照切换，失败时完整恢复原先实时凭据与元数据。
fn switch_with_backend(
    store_dir: &Path,
    backend: &dyn CredentialBackend,
    account_id: &str,
) -> Result<(AntigravityAccount, bool), String> {
    let mut metadata = load_metadata(store_dir)?;
    let account = metadata
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .cloned()
        .ok_or("账号不存在".to_string())?;
    let target_snapshot = read_archive(store_dir, &account.id)?;
    if !target_snapshot.is_valid() {
        return Err("账号凭据备份无效".to_string());
    }

    let previous_live = backend.read_live()?;
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts);
    let same_login = if let Some(ref live) = previous_live {
        if !live.is_valid() {
            return Err("Antigravity 当前凭据无效，已中止切换".into());
        }
        let current = matching_account(store_dir, &metadata.accounts, selection.as_ref(), live)
            .ok_or("当前 Antigravity 登录尚未收录，请先收录当前账号再切换")?;
        ensure_archived(store_dir, &current.id, live)?;
        current.id == account.id
    } else {
        false
    };
    if same_login && selection.as_ref().is_some_and(|s| s.id == account.id) {
        return Ok((account, false));
    }
    if !same_login {
        ensure_inactive_archived(store_dir, &metadata, backend)?;
        backend
            .write_live(&target_snapshot)
            .map_err(|error| rollback_live(backend, previous_live.as_ref(), error))?;
    }

    metadata.selection = Some(AntigravitySelection {
        id: account.id.clone(),
        name: account.name.clone(),
    });
    if let Err(error) = save_metadata(store_dir, &metadata) {
        return Err(if same_login {
            error
        } else {
            rollback_live(backend, previous_live.as_ref(), error)
        });
    }
    Ok((account, true))
}

/// 修改 Antigravity 账号的名称与 ClashFast 节点绑定，返回 `(更新后账号, 是否有变更, 节点是否变更)`。
fn update_with_backend(
    store_dir: &Path,
    _backend: &dyn CredentialBackend,
    account_id: &str,
    name: &str,
    clashfast_node: &ClashFastNodeBinding,
) -> Result<(AntigravityAccount, bool, bool), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("账号名称不能为空".to_string());
    }
    let normalized = clashfast_node.normalized();
    let mut metadata = load_metadata(store_dir)?;
    validate_unique_name(name, Some(account_id), &metadata)?;

    if let Some(pending) = metadata
        .pending_account
        .as_mut()
        .filter(|pending| pending.id == account_id)
    {
        let node_changed = pending.clashfast_node != normalized;
        if pending.name == name && !node_changed {
            return Ok((
                AntigravityAccount {
                    id: pending.id.clone(),
                    name: pending.name.clone(),
                    clashfast_node: pending.clashfast_node.clone(),
                },
                false,
                false,
            ));
        }
        pending.name = name.to_string();
        pending.clashfast_node = normalized;
        let account = AntigravityAccount {
            id: pending.id.clone(),
            name: pending.name.clone(),
            clashfast_node: pending.clashfast_node.clone(),
        };
        save_metadata(store_dir, &metadata)?;
        return Ok((account, true, node_changed));
    }

    let index = metadata
        .accounts
        .iter()
        .position(|account| account.id == account_id)
        .ok_or("账号不存在".to_string())?;
    let previous = metadata.accounts[index].clone();
    let node_changed = previous.clashfast_node != normalized;
    if previous.name == name && !node_changed {
        return Ok((previous, false, false));
    }
    metadata.accounts[index].name = name.to_string();
    metadata.accounts[index].clashfast_node = normalized;
    let account = metadata.accounts[index].clone();
    if let Some(selection) = metadata.selection.as_mut().filter(|s| s.id == account.id) {
        selection.name = account.name.clone();
    }
    save_metadata(store_dir, &metadata)?;
    Ok((account, true, node_changed))
}

/// 删除未激活的 Antigravity 账号或取消待登录占位；禁止删除当前活跃账号。
fn delete_with_backend(
    store_dir: &Path,
    backend: &dyn CredentialBackend,
    account_id: &str,
) -> Result<AntigravityAccount, String> {
    let mut metadata = load_metadata(store_dir)?;
    if metadata
        .pending_account
        .as_ref()
        .is_some_and(|pending| pending.id == account_id)
    {
        let pending = metadata.pending_account.take().expect("checked above");
        save_metadata(store_dir, &metadata)?;
        return Ok(AntigravityAccount {
            id: pending.id,
            name: pending.name,
            clashfast_node: pending.clashfast_node,
        });
    }

    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts);
    let live_id = backend
        .read_live()?
        .filter(LiveSnapshot::is_valid)
        .and_then(|live| matching_account(store_dir, &metadata.accounts, selection.as_ref(), &live))
        .map(|account| account.id)
        .unwrap_or_default();
    if live_id == account_id {
        return Err("当前正在使用的账号不能删除，请先切换到其他账号".to_string());
    }
    if metadata.pending_account.is_some() && selection.as_ref().is_some_and(|s| s.id == account_id)
    {
        return Err("该账号正在保护待登录流程，暂不可删除".to_string());
    }

    let index = metadata
        .accounts
        .iter()
        .position(|account| account.id == account_id)
        .ok_or("账号不存在".to_string())?;
    let account = metadata.accounts[index].clone();
    let path = archive_path(store_dir, &account.id);
    let archived = fs::read(&path).unwrap_or_default();
    let previous_metadata = metadata.clone();

    metadata.accounts.remove(index);
    if metadata
        .selection
        .as_ref()
        .is_some_and(|s| s.id == account.id)
    {
        metadata.selection = None;
    }
    save_metadata(store_dir, &metadata)?;
    if path.exists() {
        if let Err(error) = fs::remove_file(&path) {
            let _ = save_metadata(store_dir, &previous_metadata);
            if !archived.is_empty() {
                let _ = atomic_write_private(&path, &archived);
            }
            return Err(format!("删除账号备份失败: {error}"));
        }
    }
    Ok(account)
}

/// 旧版本可能只写了凭据却未切换标记。允许从已有备份恢复，拒绝清理未收录的凭据。
fn ensure_inactive_archived(
    store: &Path,
    metadata: &Metadata,
    backend: &dyn CredentialBackend,
) -> Result<(), String> {
    let Some(payload) = backend.inactive_payload()? else {
        return Ok(());
    };
    if metadata.accounts.iter().any(|account| {
        read_archive(store, &account.id)
            .is_ok_and(|saved| saved.is_valid() && saved.keychain_payload == payload)
    }) {
        return Ok(());
    }
    Err("Antigravity 另一登录位置有未备份的凭据，已中止操作，请先核对该账号的登录和备份".into())
}

/// 确保指定账号归档与当前实时快照一致（有差异时原子覆写）。
fn ensure_archived(store: &Path, id: &str, live: &LiveSnapshot) -> Result<(), String> {
    if read_archive(store, id)? != *live {
        write_archive(store, id, live)?;
    }
    Ok(())
}

/// 刷新匹配账号的归档快照（凭据轮换时保持备份最新）。
fn refresh_archive(
    store_dir: &Path,
    accounts: &[AntigravityAccount],
    selection: Option<&AntigravitySelection>,
    live: &LiveSnapshot,
) {
    if !live.is_valid() {
        return;
    }
    let Some(account) = matching_account(store_dir, accounts, selection, live) else {
        return;
    };
    if read_archive(store_dir, &account.id).ok().as_ref() == Some(live) {
        return;
    }
    let _ = write_archive(store_dir, &account.id, live);
}

/// 按稳定身份查找与当前实时快照匹配的归档账号。
fn matching_account(
    store_dir: &Path,
    accounts: &[AntigravityAccount],
    selection: Option<&AntigravitySelection>,
    live: &LiveSnapshot,
) -> Option<AntigravityAccount> {
    let matches = |account: &AntigravityAccount| {
        read_archive(store_dir, &account.id)
            .ok()
            .is_some_and(|archived| same_account(&archived, live))
    };
    if let Some(selected) = selection
        .and_then(|s| accounts.iter().find(|account| account.id == s.id))
        .filter(|account| matches(account))
    {
        return Some(selected.clone());
    }
    accounts.iter().find(|account| matches(account)).cloned()
}

/// 判断两份快照是否属于同一 Antigravity 账号：
/// 优先比对 `user_scope`，其次比对 `last_login_username`（不区分大小写），最后退回比对 Keychain 原文。
fn same_account(left: &LiveSnapshot, right: &LiveSnapshot) -> bool {
    let left_scope = left.user_scope.trim();
    let right_scope = right.user_scope.trim();
    if !left_scope.is_empty() && !right_scope.is_empty() {
        return left_scope == right_scope;
    }
    let left_user = left.last_login_username.trim();
    let right_user = right.last_login_username.trim();
    if !left_user.is_empty() && !right_user.is_empty() {
        return left_user.eq_ignore_ascii_case(right_user);
    }
    left.keychain_payload == right.keychain_payload
}

/// 回滚实时凭据存储（用于切换异常中断时还原现场）。
fn rollback_live(
    backend: &dyn CredentialBackend,
    previous: Option<&LiveSnapshot>,
    error: String,
) -> String {
    let restored = match previous {
        Some(snapshot) => backend.write_live(snapshot),
        None => backend.clear_live(),
    };
    match restored {
        Ok(()) => error,
        Err(e) => format!("{error}；恢复原登录失败，请检查凭据备份: {e}"),
    }
}

/// 过滤失效的 `selection`。
fn valid_selection(
    selection: Option<AntigravitySelection>,
    accounts: &[AntigravityAccount],
) -> Option<AntigravitySelection> {
    selection.filter(|s| accounts.iter().any(|account| account.id == s.id))
}

/// 校验账号名称唯一（不区分大小写，包含待登录占位）。
fn validate_unique_name(
    name: &str,
    excluded_id: Option<&str>,
    metadata: &Metadata,
) -> Result<(), String> {
    if metadata
        .accounts
        .iter()
        .any(|a| Some(a.id.as_str()) != excluded_id && a.name.eq_ignore_ascii_case(name))
    {
        return Err(format!("名称「{name}」已被其他账号使用"));
    }
    if metadata
        .pending_account
        .as_ref()
        .is_some_and(|p| Some(p.id.as_str()) != excluded_id && p.name.eq_ignore_ascii_case(name))
    {
        return Err(format!("名称「{name}」正在等待登录"));
    }
    Ok(())
}

/// 读取 `metadata.json`；不存在时返回空默认值。
fn load_metadata(store_dir: &Path) -> Result<Metadata, String> {
    let path = store_dir.join(METADATA_FILE);
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map_err(|e| format!("解析 {} 失败: {e}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Metadata::default()),
        Err(error) => Err(format!("读取 {} 失败: {error}", path.display())),
    }
}

/// 原子写入 `metadata.json`（0600 权限）。
fn save_metadata(store_dir: &Path, metadata: &Metadata) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(metadata).map_err(|e| e.to_string())?;
    atomic_write_private(&store_dir.join(METADATA_FILE), &bytes)
        .map_err(|e| format!("保存 Antigravity 元数据失败: {e}"))
}

/// 读取指定账号的归档凭据快照。
fn read_archive(store_dir: &Path, account_id: &str) -> Result<LiveSnapshot, String> {
    let path = archive_path(store_dir, account_id);
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("读取备份 {} 失败: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("解析备份 {} 失败: {e}", path.display()))
}

/// 原子写入归档快照（0600 权限）并回读校验，防止半写损坏备份。
fn write_archive(
    store_dir: &Path,
    account_id: &str,
    snapshot: &LiveSnapshot,
) -> Result<(), String> {
    let path = archive_path(store_dir, account_id);
    let bytes = serde_json::to_vec_pretty(snapshot).map_err(|e| e.to_string())?;
    atomic_write_private(&path, &bytes)
        .map_err(|e| format!("写入备份 {} 失败: {e}", path.display()))?;
    let written = fs::read(&path).map_err(|e| format!("校验备份 {} 失败: {e}", path.display()))?;
    if written != bytes {
        let _ = fs::remove_file(&path);
        return Err("Antigravity 凭据备份校验失败".to_string());
    }
    Ok(())
}

/// 按内部账号 ID 生成归档文件路径。
fn archive_path(store_dir: &Path, account_id: &str) -> PathBuf {
    store_dir
        .join(ACCOUNTS_DIR)
        .join(format!("{account_id}.bundle.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// 内存隔离后端，测试完整切换/收录/回滚生命周期而不触碰本机 Keychain。
    struct FakeBackend {
        live: RefCell<Option<LiveSnapshot>>,
        fail_write: RefCell<bool>,
    }

    impl FakeBackend {
        fn new(initial: Option<LiveSnapshot>) -> Self {
            Self {
                live: RefCell::new(initial),
                fail_write: RefCell::new(false),
            }
        }

        fn set_live(&self, snapshot: Option<LiveSnapshot>) {
            *self.live.borrow_mut() = snapshot;
        }
    }

    impl CredentialBackend for FakeBackend {
        fn read_live(&self) -> Result<Option<LiveSnapshot>, String> {
            Ok(self.live.borrow().clone())
        }

        fn write_live(&self, snapshot: &LiveSnapshot) -> Result<(), String> {
            if *self.fail_write.borrow() {
                return Err("mock keychain write error".to_string());
            }
            *self.live.borrow_mut() = Some(snapshot.clone());
            Ok(())
        }

        fn clear_live(&self) -> Result<(), String> {
            *self.live.borrow_mut() = None;
            Ok(())
        }
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_store(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("tokbar-agy-switch-{tag}-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// 构造测试用实时凭据快照（默认使用新版 `antigravity-unified` 槽位）。
    fn snapshot(scope: &str, email: &str, payload: &str) -> LiveSnapshot {
        LiveSnapshot {
            keychain_account: keychain::KEYCHAIN_ACCOUNT_UNIFIED.to_string(),
            keychain_payload: payload.to_string(),
            user_scope: scope.to_string(),
            last_login_username: email.to_string(),
            last_login_is_gcp_tos: Some(serde_json::Value::String("false".to_string())),
        }
    }

    #[test]
    fn full_lifecycle_capture_add_reconcile_switch_update_delete() {
        let store = make_store("lifecycle");
        let backend = FakeBackend::new(Some(snapshot("u-a", "a@gmail.com", "payload-a-1")));

        // 1. 未收录状态检测
        let s0 = state_with_backend(&store.0, &backend).unwrap();
        assert!(s0.requires_current_account_name);
        assert_eq!(s0.current_account_id, "");

        // 2. 收录当前账号并绑定节点
        let node_a = ClashFastNodeBinding {
            node_id: "1".repeat(64),
            node_name: "US-1".to_string(),
            node_source: "当前配置".to_string(),
        };
        let acct_a = capture_current_with_backend(&store.0, &backend, "主号", &node_a).unwrap();
        assert_eq!(acct_a.clashfast_node.node_name, "US-1");

        // 3. Token 轮换后，保鲜任务仅按稳定 scope 更新归档
        backend.set_live(Some(snapshot("u-a", "a@gmail.com", "payload-a-rotated")));
        assert!(refresh_live_archive_with_backend(&store.0, &backend));
        assert_eq!(
            read_archive(&store.0, &acct_a.id).unwrap().keychain_payload,
            "payload-a-rotated"
        );

        // 4. 添加第二个账号（不指定节点）
        let pending = begin_add_with_backend(
            &store.0,
            &backend,
            "副号",
            "",
            &ClashFastNodeBinding::default(),
        )
        .unwrap();
        assert!(backend.read_live().unwrap().is_none());
        assert_eq!(pending.name, "副号");

        // 5. 模拟新账号登录完成，状态轮询自动收录
        backend.set_live(Some(snapshot("u-b", "b@gmail.com", "payload-b-1")));
        let s1 = state_with_backend(&store.0, &backend).unwrap();
        let acct_b = s1.captured_account.expect("should adopt pending account");
        assert_eq!(acct_b.name, "副号");
        assert_eq!(s1.current_account_id, acct_b.id);

        // 6. 切回主号，恢复轮换后的最新凭据
        let (switched, changed) = switch_with_backend(&store.0, &backend, &acct_a.id).unwrap();
        assert!(changed);
        assert_eq!(switched.id, acct_a.id);
        assert_eq!(
            backend.read_live().unwrap().unwrap().keychain_payload,
            "payload-a-rotated"
        );

        // 7. 编辑副号并清空节点
        let (updated, changed, node_changed) = update_with_backend(
            &store.0,
            &backend,
            &acct_b.id,
            "副号-改",
            &ClashFastNodeBinding {
                node_id: "2".repeat(64),
                node_name: "JP-1".to_string(),
                node_source: "订阅".to_string(),
            },
        )
        .unwrap();
        assert!(changed);
        assert!(node_changed);
        assert_eq!(updated.name, "副号-改");
        assert_eq!(updated.clashfast_node.node_name, "JP-1");

        // 8. 当前活跃账号禁止删除，闲置账号可正常删除
        assert!(delete_with_backend(&store.0, &backend, &acct_a.id).is_err());
        let deleted = delete_with_backend(&store.0, &backend, &acct_b.id).unwrap();
        assert_eq!(deleted.id, acct_b.id);
    }

    #[test]
    fn begin_add_works_when_logged_out_and_switch_rolls_back_on_error() {
        let store = make_store("rollback");
        let backend = FakeBackend::new(None);

        // 未登录态可直接进入添加流程
        let pending = begin_add_with_backend(
            &store.0,
            &backend,
            "首号",
            "",
            &ClashFastNodeBinding::default(),
        )
        .unwrap();
        assert_eq!(pending.name, "首号");

        backend.set_live(Some(snapshot("u-1", "1@gmail.com", "p-1")));
        let s1 = state_with_backend(&store.0, &backend).unwrap();
        let a1 = s1.captured_account.unwrap();

        begin_add_with_backend(
            &store.0,
            &backend,
            "二号",
            "",
            &ClashFastNodeBinding::default(),
        )
        .unwrap();
        backend.set_live(Some(snapshot("u-2", "2@gmail.com", "p-2")));
        let s2 = state_with_backend(&store.0, &backend).unwrap();
        let a2 = s2.captured_account.unwrap();
        assert_eq!(s2.current_account_id, a2.id);

        // 模拟写入 Keychain 失败，必须保留原实时凭据与原 selection
        *backend.fail_write.borrow_mut() = true;
        assert!(switch_with_backend(&store.0, &backend, &a1.id).is_err());
        *backend.fail_write.borrow_mut() = false;
        assert_eq!(backend.read_live().unwrap().unwrap().user_scope, "u-2");
    }

    #[test]
    fn switching_never_overwrites_an_unarchived_login() {
        let store = make_store("unsaved");
        let backend = FakeBackend::new(Some(snapshot("a", "a@example.test", "first")));
        let a = capture_current_with_backend(&store.0, &backend, "A", &Default::default()).unwrap();
        let unsaved = snapshot("b", "b@example.test", "second");
        backend.set_live(Some(unsaved.clone()));
        assert!(switch_with_backend(&store.0, &backend, &a.id).is_err());
        assert_eq!(backend.read_live().unwrap(), Some(unsaved));
        assert_eq!(
            read_archive(&store.0, &a.id).unwrap().keychain_payload,
            "first"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_switch_keeps_the_session_flag_in_sync_with_the_keychain() {
        use std::os::unix::fs::PermissionsExt;

        let home = make_store("session-flag");
        let backend = keychain::isolated_backend(&home.0);
        let flag = home.0.join(".gemini/antigravity-unified-session");
        let store = store_dir(&home.0);
        let binding = ClashFastNodeBinding::default();
        let mut legacy = snapshot("u-old", "old@example.test", "old");
        legacy.keychain_account = keychain::KEYCHAIN_ACCOUNT_LEGACY.into();
        let unified = snapshot("u-new", "new@example.test", "new");
        backend.write_live(&legacy).unwrap();
        let old = capture_current_with_backend(&store, &backend, "Old", &binding).unwrap();
        backend.write_live(&unified).unwrap();
        let new = capture_current_with_backend(&store, &backend, "New", &binding).unwrap();

        for _ in 0..2 {
            switch_with_backend(&store, &backend, &old.id).unwrap();
            assert!(!flag.exists());
            assert_eq!(backend.read_live().unwrap().as_ref(), Some(&legacy));
            assert!(backend.inactive_payload().unwrap().is_none());
            switch_with_backend(&store, &backend, &new.id).unwrap();
            let meta = fs::metadata(&flag).unwrap();
            assert_eq!(meta.len(), 0);
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
            assert_eq!(backend.read_live().unwrap().as_ref(), Some(&unified));
            assert!(backend.inactive_payload().unwrap().is_none());
        }

        // 切换后若元数据保存失败，回滚也必须恢复原标记和登录。
        backend.write_live(&legacy).unwrap();
        let error = rollback_live(&backend, Some(&unified), "failed".into());
        assert_eq!(error, "failed");
        assert!(flag.is_file());
        assert_eq!(backend.read_live().unwrap(), Some(unified));
        begin_add_with_backend(&store, &backend, "Third", "", &binding).unwrap();
        assert!(!flag.exists());
        assert!(backend.read_live().unwrap().is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_stale_flag_does_not_fake_a_login_or_lose_unarchived_credentials() {
        let home = make_store("stale-flag");
        let backend = keychain::isolated_backend(&home.0);
        let flag = home.0.join(".gemini/antigravity-unified-session");
        let store = store_dir(&home.0);
        let binding = ClashFastNodeBinding::default();
        let mut legacy = snapshot("u-old", "old@example.test", "old");
        legacy.keychain_account = keychain::KEYCHAIN_ACCOUNT_LEGACY.into();
        backend.write_live(&legacy).unwrap();
        let old = capture_current_with_backend(&store, &backend, "Old", &binding).unwrap();

        // 复现旧版 TokBar 留下统一标记、钥匙串只剩旧账号的状态。
        atomic_write_private(&flag, b"").unwrap();
        assert!(state_with_backend(&store, &backend)
            .unwrap()
            .live_account_id
            .is_empty());
        assert!(!refresh_live_archive_with_backend(&store, &backend));
        assert!(switch_with_backend(&store, &backend, &old.id).unwrap().1);
        assert!(!flag.exists());
        assert_eq!(backend.read_live().unwrap(), Some(legacy.clone()));

        legacy.keychain_payload = "unarchived".into();
        backend.write_live(&legacy).unwrap();
        atomic_write_private(&flag, b"").unwrap();
        assert!(switch_with_backend(&store, &backend, &old.id).is_err());
        assert!(begin_add_with_backend(&store, &backend, "New", "", &binding).is_err());
        assert_eq!(
            backend.inactive_payload().unwrap().as_deref(),
            Some("unarchived")
        );
        assert_eq!(
            read_archive(&store, &old.id).unwrap().keychain_payload,
            "old"
        );

        fs::write(&flag, b"unexpected").unwrap();
        assert!(switch_with_backend(&store, &backend, &old.id).is_err());
        assert_eq!(fs::read(&flag).unwrap(), b"unexpected");
        fs::remove_file(&flag).unwrap();
        assert_eq!(backend.read_live().unwrap(), Some(legacy));
    }

    #[test]
    fn switches_between_legacy_bundle_and_unified_slot_and_refreshes_slot() {
        let store = make_store("dual-slot");
        let legacy_id = "legacy-account-id".to_string();
        let pending_id = "unified-pending-id".to_string();

        // 1. 写入一份缺失 keychainAccount 字段的历史旧格式归档与待登录占位
        let metadata = Metadata {
            accounts: vec![AntigravityAccount {
                id: legacy_id.clone(),
                name: "Legacy".to_string(),
                clashfast_node: ClashFastNodeBinding::default(),
            }],
            selection: Some(AntigravitySelection {
                id: legacy_id.clone(),
                name: "Legacy".to_string(),
            }),
            pending_account: Some(AntigravityPendingAccount {
                id: pending_id.clone(),
                name: "Unified".to_string(),
                clashfast_node: ClashFastNodeBinding::default(),
            }),
        };
        save_metadata(&store.0, &metadata).unwrap();
        let legacy_json = r#"{
            "keychainPayload": "legacy-blob",
            "userScope": "u-legacy",
            "lastLoginUsername": "legacy@example.test",
            "lastLoginIsGcpTos": "false"
        }"#;
        atomic_write_private(&archive_path(&store.0, &legacy_id), legacy_json.as_bytes()).unwrap();

        // 2. 新账号通过 antigravity-unified 槽位登录后，状态轮询自动收录
        let backend = FakeBackend::new(Some(snapshot(
            "u-unified",
            "unified@example.test",
            "go-keyring-base64:unified-blob",
        )));
        let s1 = state_with_backend(&store.0, &backend).unwrap();
        let adopted = s1.captured_account.expect("should adopt unified account");
        assert_eq!(adopted.id, pending_id);
        assert_eq!(s1.current_account_id, pending_id);
        assert_eq!(
            read_archive(&store.0, &pending_id)
                .unwrap()
                .keychain_account,
            keychain::KEYCHAIN_ACCOUNT_UNIFIED
        );

        // 3. 切回历史旧账号，写回旧槽位并保留原载荷
        let (switched, changed) = switch_with_backend(&store.0, &backend, &legacy_id).unwrap();
        assert!(changed);
        assert_eq!(switched.id, legacy_id);
        let live_after_switch = backend.read_live().unwrap().unwrap();
        assert_eq!(
            keychain::target_keychain_account(&live_after_switch.keychain_account).unwrap(),
            keychain::KEYCHAIN_ACCOUNT_LEGACY
        );

        // 4. 若 Antigravity 客户端后续将旧账号原地迁移至 unified 槽位，归档应按稳定 scope 自动更新槽位
        backend.set_live(Some(snapshot(
            "u-legacy",
            "legacy@example.test",
            "go-keyring-base64:migrated-blob",
        )));
        assert!(refresh_live_archive_with_backend(&store.0, &backend));
        let upgraded = read_archive(&store.0, &legacy_id).unwrap();
        assert_eq!(
            upgraded.keychain_account,
            keychain::KEYCHAIN_ACCOUNT_UNIFIED
        );
        assert_eq!(upgraded.keychain_payload, "go-keyring-base64:migrated-blob");
    }
}
