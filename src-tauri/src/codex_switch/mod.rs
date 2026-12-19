//! Codex 账号与供应商切换总控模块。
//!
//! 架构职责：
//! 1. 使用全局互斥锁 `SWITCH_LOCK` 串行化所有前台切换、待登录收录与后台刷新操作，消除并发竞态；
//! 2. 切换/添加/更新绑定节点时只预检节点目录，确认旧进程退出并落盘成功后再切换上游；
//! 3. 写盘前优雅退出运行中的 Codex 桌面端，避免旧进程将旧凭据回写覆盖，写盘完成后按需携带
//!    代理端口与调试端口（若启用了侧边栏注入）重启生效。

pub mod accounts;
pub mod config;
pub mod probe;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;

use accounts::{AccountOption, PendingAccount, Selection, SelectionKind};
use config::ProviderOption;

use crate::app_control::{self, ClientSwitch, Restart};
use crate::clashfast::{ProxyRelayManager, ProxyTarget};
use crate::switch_util::ClashFastNodeBinding;

/// 全局互斥锁：串行化所有对 `codex-switch/` 元数据、归档和 `$CODEX_HOME` 的读写操作。
static SWITCH_LOCK: Mutex<()> = Mutex::new(());

/// 获取全局 Codex 切换互斥锁。
pub(crate) fn lock_switch() -> Result<MutexGuard<'static, ()>, String> {
    SWITCH_LOCK
        .lock()
        .map_err(|_| "Codex 切换锁不可用".to_string())
}

/// 切换执行所需的外部运行上下文（ClashFast 管理器、Codex 应用路径覆盖、是否保留调试端口）。
pub struct RuntimeContext<'a> {
    pub clashfast: &'a ProxyRelayManager,
    pub codex_app_path: &'a str,
    pub preserve_debug_port: Option<u16>,
}

/// 前端面板一次拉取所需的完整切换状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickSwitchState {
    pub accounts: Vec<AccountOption>,
    pub providers: Vec<ProviderOption>,
    /// 当前供应商 ID；空字符串表示官方 ChatGPT 模式。
    pub current_provider: String,
    /// `current_provider.is_empty()` 便捷字段。
    pub official_mode: bool,
    /// 当前 `auth.json` 对应的账号 ID（切到供应商模式后仍保留）。
    pub live_account_id: String,
    /// 当前官方模式下的活跃账号 ID；供应商模式下为空串。
    pub current_account_id: String,
    pub pending_account: Option<PendingAccount>,
    /// 存在未收录的实时 ChatGPT 登录，需要提示先收录。
    pub requires_current_account_name: bool,
    pub selection: Option<Selection>,
    pub display_name: String,
    pub codex_home: String,
    /// 本次轮询刚刚自动收录的新账号。
    pub captured_account: Option<AccountOption>,
    /// CodexPlusPlus 目录中可导入的未收录账号数量。
    pub importable_accounts: usize,
}

/// 每次变更操作返回给前端的标准结果结构。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchResult {
    pub state: QuickSwitchState,
    pub changed: bool,
    pub message: String,
}

/// 获取主 Codex Home 目录。
pub fn codex_home() -> PathBuf {
    crate::adapters::codex::primary_home()
}

/// 获取 CodexPlusPlus 外部快速切换目录（仅按用户显式导入请求只读访问）。
pub fn codexplusplus_store() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".codex-session-delete")
        .join("quick-switch")
}

/// 获取 TokBar 内部存储的 `codex-switch` 目录。
pub fn store_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("codex-switch")
}

/// 读取当前完整切换状态（若待登录账号已完成登录，则同步自动收录）。
pub fn state(cache_dir: &Path, manager: &ProxyRelayManager) -> Result<QuickSwitchState, String> {
    let _guard = lock_switch()?;
    let state = state_unlocked(cache_dir)?;
    if state.official_mode
        && !state.login_node_id().is_empty()
        && manager.active_local_port(ProxyTarget::Codex).is_none()
    {
        manager.restore_saved(ProxyTarget::Codex, state.login_node_id())?;
    }
    Ok(state)
}

/// 无锁内部版本：供已持有 `SWITCH_LOCK` 的写命令在完成后构造最新状态快照。
fn state_unlocked(cache_dir: &Path) -> Result<QuickSwitchState, String> {
    let home = codex_home();
    let store = store_dir(cache_dir);
    let captured = accounts::reconcile_pending(&home, &store)?;
    let mut state = read_state(&home, &store)?;
    state.captured_account = captured;
    Ok(state)
}

impl QuickSwitchState {
    /// 切回官方前仍处于供应商模式，必须按真实登录查找绑定。
    fn login_node_id(&self) -> &str {
        if self.live_account_id.is_empty() {
            return self
                .pending_account
                .as_ref()
                .map_or("", |p| &p.clashfast_node.node_id);
        }
        self.accounts
            .iter()
            .find(|a| a.id == self.live_account_id)
            .map_or("", |a| &a.clashfast_node.node_id)
    }
}

impl RuntimeContext<'_> {
    fn client(&self) -> Result<ClientSwitch<'_>, String> {
        let bundle = app_control::resolve_codex_app(self.codex_app_path);
        if bundle.is_none() && !self.codex_app_path.trim().is_empty() {
            return Err("指定的 Codex 应用路径不存在，无法确认旧进程已退出".into());
        }
        Ok(ClientSwitch {
            manager: self.clashfast,
            target: ProxyTarget::Codex,
            bundle,
            debug_port: self.preserve_debug_port,
        })
    }
}

pub(crate) fn sync_relay(
    cache: &Path,
    manager: &ProxyRelayManager,
    enabled: impl Fn() -> bool,
) -> Result<(), String> {
    let _guard = lock_switch()?;
    let target = ProxyTarget::Codex;
    if !enabled() {
        return manager.restore_saved(target, "");
    }
    let state = read_state(&codex_home(), &store_dir(cache))?;
    manager.restore_saved(
        target,
        if state.official_mode {
            state.login_node_id()
        } else {
            ""
        },
    )
}

/// 组装指定目录对应的 `QuickSwitchState`。
fn read_state(home: &Path, store: &Path) -> Result<QuickSwitchState, String> {
    let metadata = accounts::load_metadata(store)?;
    let (current_provider, providers) = config::read_state(home)?;
    let selection =
        accounts::valid_selection(metadata.selection.clone(), &metadata.accounts, &providers);
    let official_mode = current_provider.is_empty();

    // 无论处于官方还是供应商模式，均同步已登录账号最新令牌到归档，防止久未切换导致令牌滞后。
    let live = accounts::read_optional(&home.join("auth.json"))?;
    accounts::refresh_archive(
        store,
        &metadata.accounts,
        selection.as_ref(),
        live.as_deref(),
    );

    let live_account_id =
        accounts::live_account_id(home, store, &metadata.accounts, selection.as_ref());
    let current_account_id = if official_mode {
        live_account_id.clone()
    } else {
        String::new()
    };
    let display_name = providers
        .iter()
        .find(|provider| provider.id == current_provider)
        .map(|provider| provider.name.clone())
        .or_else(|| {
            metadata
                .accounts
                .iter()
                .find(|account| account.id == live_account_id)
                .map(|account| account.name.clone())
        })
        .or_else(|| selection.as_ref().map(|selection| selection.name.clone()))
        .unwrap_or_else(|| "ChatGPT".to_string());

    let metadata_accounts = metadata.accounts.clone();
    Ok(QuickSwitchState {
        accounts: metadata.accounts,
        providers,
        current_provider,
        official_mode,
        requires_current_account_name: accounts::has_live_auth(home) && live_account_id.is_empty(),
        live_account_id,
        current_account_id,
        pending_account: metadata.pending_account,
        selection,
        display_name,
        codex_home: home.to_string_lossy().to_string(),
        captured_account: None,
        importable_accounts: accounts::importable_count(
            &codexplusplus_store(),
            store,
            &metadata_accounts,
        ),
    })
}

/// 切换到指定官方账号或第三方供应商，并在存在桌面端时先退出再重启以使新凭据与代理立即生效。
pub fn select(
    cache_dir: &Path,
    kind: &str,
    id: &str,
    runtime: &RuntimeContext<'_>,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let home = codex_home();
    let store = store_dir(cache_dir);
    let client = runtime.client()?;
    let (changed, message) = match kind {
        "account" => {
            let target = accounts::load_switch_target(&store, id)?;
            accounts::check_live_login(&home, &store, true)?;
            let (account, changed) =
                client.run(&target.clashfast_node.node_id, Restart::Always, || {
                    accounts::switch(&home, &store, id)
                })?;
            if !changed && client.bundle.is_some() {
                (true, format!("已请求重启 Codex，当前账号 {}", account.name))
            } else {
                (changed, format!("已切换到账号 {}", account.name))
            }
        }
        "provider" => {
            let (_, providers) = config::read_state(&home)?;
            let provider = providers
                .iter()
                .find(|provider| provider.id == id)
                .ok_or("provider no longer exists")?;
            let result = client.run("", Restart::Always, || {
                config::with_rollback(&home, || {
                    let result = config::switch(&home, id)?;
                    accounts::record_selection(
                        &store,
                        Selection {
                            kind: SelectionKind::Provider,
                            id: provider.id.clone(),
                            name: provider.name.clone(),
                        },
                    )?;
                    Ok(result)
                })
            })?;
            (result.changed, format!("已切换到供应商 {}", provider.name))
        }
        other => return Err(format!("unsupported switch target \"{other}\"")),
    };

    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed,
        message,
    })
}

/// 切回官方 ChatGPT 模式（不覆盖实时 `auth.json`）。
pub fn select_official(
    cache_dir: &Path,
    runtime: &RuntimeContext<'_>,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let home = codex_home();
    let before = read_state(&home, &store_dir(cache_dir))?;
    let result = runtime
        .client()?
        .run(before.login_node_id(), Restart::Always, || {
            let after = read_state(&home, &store_dir(cache_dir))?;
            if before.live_account_id != after.live_account_id
                || before.login_node_id() != after.login_node_id()
            {
                return Err("退出期间 Codex 登录已变化，请刷新后重试".into());
            }
            config::with_rollback(&home, || config::switch(&home, ""))
        })?;
    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed: result.changed,
        message: "已切回官方 ChatGPT".to_string(),
    })
}

/// 新增自定义模型供应商。
pub fn create_provider(
    cache_dir: &Path,
    name: &str,
    base_url: &str,
    bearer_token: &str,
    model: &str,
    runtime: &RuntimeContext<'_>,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let home = codex_home();
    let store = store_dir(cache_dir);
    let create = || {
        config::with_rollback(&home, || {
            let provider = config::create(&home, name, base_url, bearer_token, model)?;
            accounts::record_selection(
                &store,
                Selection {
                    kind: SelectionKind::Provider,
                    id: provider.id.clone(),
                    name: provider.name.clone(),
                },
            )?;
            Ok(provider)
        })
    };
    // 新建供应商也会自动选中它，不能继承原官方账号的代理。
    let provider = runtime.client()?.run("", Restart::IfRunning, create)?;
    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed: true,
        message: format!("已添加供应商 {}", provider.name),
    })
}

/// 修改自定义模型供应商。
pub fn update_provider(
    cache_dir: &Path,
    provider_id: &str,
    name: &str,
    base_url: &str,
    bearer_token: &str,
    model: &str,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let home = codex_home();
    let (provider, changed) =
        config::update(&home, provider_id, name, base_url, bearer_token, model)?;
    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed,
        message: format!("已更新供应商 {}", provider.name),
    })
}

/// 删除未激活的自定义模型供应商。
pub fn delete_provider(cache_dir: &Path, provider_id: &str) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let provider = config::delete(&codex_home(), provider_id)?;
    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed: true,
        message: format!("已删除供应商 {}", provider.name),
    })
}

/// 从 CodexPlusPlus 外部目录导入未收录账号。
pub fn import_accounts(cache_dir: &Path) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let outcome =
        accounts::import_from(&codexplusplus_store(), &codex_home(), &store_dir(cache_dir))?;
    let names = outcome
        .imported
        .iter()
        .map(|account| account.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let message = if outcome.imported.is_empty() {
        format!(
            "无新增可导入账号（跳过已有 {} 个，无效 {} 个）",
            outcome.skipped_existing, outcome.skipped_invalid
        )
    } else {
        format!("已导入 {names}")
    };
    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed: !outcome.imported.is_empty(),
        message,
    })
}

/// 收录当前实时登录的 Codex 账号（不退出登录，若绑定节点则按需生效）。
pub fn capture_account(
    cache_dir: &Path,
    name: &str,
    model: &str,
    clashfast_node: &ClashFastNodeBinding,
    runtime: &RuntimeContext<'_>,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let normalized = clashfast_node.normalized();
    let capture = || {
        accounts::capture_current(
            &codex_home(),
            &store_dir(cache_dir),
            name,
            model,
            &normalized,
        )
    };
    let official = config::read_state(&codex_home())?.0.is_empty();
    let account = if !official
        || (normalized.is_empty()
            && runtime
                .clashfast
                .active_local_port(ProxyTarget::Codex)
                .is_none())
    {
        capture()?
    } else {
        runtime
            .client()?
            .run(&normalized.node_id, Restart::IfRunning, capture)?
    };

    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed: true,
        message: format!("已收录账号 {}", account.name),
    })
}

/// 添加新账号：退出 Codex 后备份并清空登录，提交新节点后再拉起客户端。
pub fn begin_add_account(
    cache_dir: &Path,
    name: &str,
    current_account_name: &str,
    model: &str,
    clashfast_node: &ClashFastNodeBinding,
    runtime: &RuntimeContext<'_>,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let home = codex_home();
    let store = store_dir(cache_dir);
    let normalized = clashfast_node.normalized();
    accounts::check_live_login(&home, &store, current_account_name.trim().is_empty())?;
    let pending = runtime
        .client()?
        .run(&normalized.node_id, Restart::Always, || {
            accounts::begin_add(
                &home,
                &store,
                name,
                current_account_name,
                model,
                &normalized,
            )
        })?;

    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed: true,
        message: format!("请在 Codex 中登录 {}", pending.name),
    })
}

/// 修改已有账号的名称、模型与 ClashFast 节点；若修改了当前活跃账号的节点，立即更新中转并重启 Codex。
pub fn update_account(
    cache_dir: &Path,
    account_id: &str,
    name: &str,
    model: &str,
    clashfast_node: &ClashFastNodeBinding,
    runtime: &RuntimeContext<'_>,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let home = codex_home();
    let store = store_dir(cache_dir);
    let normalized = clashfast_node.normalized();

    let before = read_state(&home, &store)?;
    let current = before.official_mode && before.current_account_id == account_id;
    let pending = before.official_mode
        && before.current_account_id.is_empty()
        && before
            .pending_account
            .as_ref()
            .is_some_and(|p| p.id == account_id);
    let switch_node = (current || pending) && before.login_node_id() != normalized.node_id;
    let switch_model =
        current && !model.trim().is_empty() && config::top_level_model(&home) != model.trim();
    let update = || {
        if switch_node || switch_model {
            let after = read_state(&home, &store)?;
            if before.live_account_id != after.live_account_id
                || before.current_provider != after.current_provider
            {
                return Err("退出期间 Codex 登录或供应商已变化，请刷新后重试".into());
            }
        }
        accounts::update(&home, &store, account_id, name, model, &normalized)
    };
    let (account, changed, _) = if switch_node || switch_model {
        runtime
            .client()?
            .run(&normalized.node_id, Restart::IfRunning, update)?
    } else {
        update()?
    };

    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed,
        message: format!("已更新账号 {}", account.name),
    })
}

/// 删除非活跃账号或取消待登录占位。
pub fn delete_account(
    cache_dir: &Path,
    account_id: &str,
    runtime: &RuntimeContext<'_>,
) -> Result<SwitchResult, String> {
    let _guard = lock_switch()?;
    let home = codex_home();
    let store = store_dir(cache_dir);
    let before = read_state(&home, &store)?;
    let cancel_bound = before
        .pending_account
        .as_ref()
        .is_some_and(|p| p.id == account_id && !p.clashfast_node.is_empty());
    let delete = || accounts::delete(&home, &store, account_id);
    let account = if cancel_bound && before.official_mode {
        let node = if before.live_account_id.is_empty() {
            ""
        } else {
            before.login_node_id()
        };
        runtime.client()?.run(node, Restart::IfRunning, delete)?
    } else {
        delete()?
    };
    Ok(SwitchResult {
        state: state_unlocked(cache_dir)?,
        changed: true,
        message: format!("已删除账号 {}", account.name),
    })
}

/// 复用统一工具库的唯一临时文件原子写（供子模块 `config` 与 `probe` 调用）。
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    crate::switch_util::atomic_write(path, bytes)
}

/// 复用统一工具库的全局唯一 ID 生成。
pub(crate) fn new_id() -> String {
    crate::switch_util::new_id()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        home: PathBuf,
        store: PathBuf,
        _root: TempRoot,
    }

    struct TempRoot(PathBuf);

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "tokbar-codex-switch-{tag}-{}-{}",
                std::process::id(),
                new_id()
            ));
            let home = root.join("codex");
            let store = root.join("store");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&store).unwrap();
            Self {
                home,
                store,
                _root: TempRoot(root),
            }
        }

        fn state(&self) -> QuickSwitchState {
            read_state(&self.home, &self.store).unwrap()
        }

        fn write_auth(&self, account_id: &str) {
            fs::write(self.home.join("auth.json"), chatgpt_auth(account_id)).unwrap();
        }

        fn archive(&self, account_id: &str) -> Vec<u8> {
            fs::read(
                self.store
                    .join("accounts")
                    .join(format!("{account_id}.auth.json")),
            )
            .unwrap()
        }

        fn add_idle_account(&self, name: &str, auth: &[u8]) -> String {
            let id = new_id();
            fs::create_dir_all(self.store.join("accounts")).unwrap();
            fs::write(
                self.store.join("accounts").join(format!("{id}.auth.json")),
                auth,
            )
            .unwrap();
            let path = self.store.join("metadata.json");
            let mut metadata: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            metadata["accounts"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({ "id": id, "name": name, "model": "" }));
            fs::write(&path, serde_json::to_vec_pretty(&metadata).unwrap()).unwrap();
            id
        }

        fn config(&self) -> String {
            fs::read_to_string(self.home.join("config.toml")).unwrap_or_default()
        }
    }

    fn empty_node() -> ClashFastNodeBinding {
        ClashFastNodeBinding::default()
    }

    fn chatgpt_auth(account_id: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": { "account_id": account_id, "access_token": "token-value" }
        }))
        .unwrap()
    }

    fn rotated_auth(account_id: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "auth_mode": "chatgpt",
            "last_refresh": "2026-08-23T15:43:00Z",
            "tokens": { "account_id": account_id, "access_token": "rotated-token" }
        }))
        .unwrap()
    }

    fn add_provider(fixture: &Fixture, name: &str) -> config::ProviderOption {
        config::create(
            &fixture.home,
            name,
            "https://example.test/v1",
            "sk-test-token",
            "provider-model",
        )
        .unwrap()
    }

    #[test]
    fn provider_mode_keeps_the_signed_in_account_switchable() {
        let fixture = Fixture::new("provider-mode");
        fixture.write_auth("account-a");
        let account = accounts::capture_current(
            &fixture.home,
            &fixture.store,
            "pro",
            "account-model",
            &empty_node(),
        )
        .unwrap();
        let provider = add_provider(&fixture, "relay");

        let state = fixture.state();

        assert_eq!(state.current_provider, provider.id);
        assert!(!state.official_mode);
        assert_eq!(state.live_account_id, account.id);
        assert_eq!(state.current_account_id, "");
        assert_eq!(state.display_name, "relay");
    }

    #[test]
    fn empty_model_on_capture_does_not_freeze_or_overwrite_config_model() {
        let fixture = Fixture::new("no-freeze-model");
        fs::write(
            fixture.home.join("config.toml"),
            "model = \"gpt-5.6-sol\"\n",
        )
        .unwrap();
        fixture.write_auth("account-a");
        let a = accounts::capture_current(&fixture.home, &fixture.store, "a", "", &empty_node())
            .unwrap();
        assert_eq!(a.model, "");

        let b = fixture.add_idle_account("b", &chatgpt_auth("account-b"));
        // 用户后续将全局模型升级为 gpt-6.2-sol
        fs::write(
            fixture.home.join("config.toml"),
            "model = \"gpt-6.2-sol\"\n",
        )
        .unwrap();

        accounts::switch(&fixture.home, &fixture.store, &b).unwrap();
        assert!(
            fixture.config().contains("gpt-6.2-sol"),
            "{}",
            fixture.config()
        );
        accounts::switch(&fixture.home, &fixture.store, &a.id).unwrap();
        assert!(
            fixture.config().contains("gpt-6.2-sol"),
            "{}",
            fixture.config()
        );
    }

    #[test]
    fn begin_add_succeeds_even_when_logged_out() {
        let fixture = Fixture::new("add-logged-out");
        let node = ClashFastNodeBinding {
            node_id: "a".repeat(64),
            node_name: "US".to_string(),
            node_source: "当前配置".to_string(),
        };
        let pending =
            accounts::begin_add(&fixture.home, &fixture.store, "newbie", "", "", &node).unwrap();
        assert_eq!(pending.name, "newbie");
        assert_eq!(pending.clashfast_node.node_id, "a".repeat(64));

        // 模拟用户完成登录，reconcile_pending 自动收录并保留节点绑定
        fixture.write_auth("fresh-account");
        let adopted = accounts::reconcile_pending(&fixture.home, &fixture.store)
            .unwrap()
            .unwrap();
        assert_eq!(adopted.name, "newbie");
        assert_eq!(adopted.clashfast_node.node_name, "US");
    }

    #[test]
    fn switching_to_an_account_from_provider_mode_returns_to_official() {
        let fixture = Fixture::new("back-to-account");
        fixture.write_auth("account-a");
        let account = accounts::capture_current(
            &fixture.home,
            &fixture.store,
            "pro",
            "account-model",
            &empty_node(),
        )
        .unwrap();
        add_provider(&fixture, "relay");
        assert!(!fixture.state().official_mode);

        let (switched, changed) =
            accounts::switch(&fixture.home, &fixture.store, &account.id).unwrap();

        assert_eq!(switched.id, account.id);
        assert!(changed);
        let state = fixture.state();
        assert!(state.official_mode);
        assert_eq!(state.current_account_id, account.id);
        assert_eq!(config::read_state(&fixture.home).unwrap().0, "");
    }

    #[test]
    fn freshness_updates_only_the_signed_in_account() {
        let fixture = Fixture::new("freshness");
        fixture.write_auth("account-a");
        let live =
            accounts::capture_current(&fixture.home, &fixture.store, "live", "", &empty_node())
                .unwrap();
        let idle_bytes = chatgpt_auth("account-b");
        let idle = fixture.add_idle_account("idle", &idle_bytes);

        let rotated = rotated_auth("account-a");
        fs::write(fixture.home.join("auth.json"), &rotated).unwrap();
        assert!(accounts::refresh_live_archive_unlocked(
            &fixture.home,
            &fixture.store
        ));

        assert_eq!(fixture.archive(&live.id), rotated);
        assert_eq!(fixture.archive(&idle), idle_bytes);
    }

    #[test]
    fn deleting_the_signed_in_account_is_refused() {
        let fixture = Fixture::new("delete-live");
        fixture.write_auth("account-a");
        let account =
            accounts::capture_current(&fixture.home, &fixture.store, "pro", "", &empty_node())
                .unwrap();
        let error = accounts::delete(&fixture.home, &fixture.store, &account.id).unwrap_err();
        assert!(error.contains("cannot be deleted"), "{error}");
    }

    #[test]
    fn never_clear_or_replace_an_unrecoverable_login() {
        let f = Fixture::new("protected-auth");
        f.write_auth("first");
        let saved =
            accounts::capture_current(&f.home, &f.store, "first", "", &empty_node()).unwrap();
        let path = f.home.join("auth.json");
        for bytes in [
            br#"{"auth_mode":"apikey","OPENAI_API_KEY":"dummy"}"#.to_vec(),
            b"invalid".to_vec(),
            chatgpt_auth("not-saved"),
        ] {
            fs::write(&path, &bytes).unwrap();
            assert!(accounts::begin_add(&f.home, &f.store, "next", "", "", &empty_node()).is_err());
            assert!(accounts::switch(&f.home, &f.store, &saved.id).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert!(accounts::load_metadata(&f.store)
                .unwrap()
                .pending_account
                .is_none());
        }
    }

    #[test]
    fn returning_to_official_uses_login_binding_and_latest_rotated_token() {
        let f = Fixture::new("official-binding");
        f.write_auth("account-a");
        let node = ClashFastNodeBinding {
            node_id: "a".repeat(64),
            ..Default::default()
        };
        let account = accounts::capture_current(&f.home, &f.store, "pro", "", &node).unwrap();
        let provider = add_provider(&f, "relay");
        let before = f.state();
        assert!(before.current_account_id.is_empty());
        assert_eq!(before.login_node_id(), node.node_id);
        let manager = ProxyRelayManager::with_binder(&f.store, |_, _| Err("offline".into()));
        let client = ClientSwitch {
            manager: &manager,
            target: ProxyTarget::Codex,
            bundle: Some("mock.app".into()),
            debug_port: None,
        };
        let error = client
            .run_with(
                before.login_node_id(),
                Restart::Always,
                || config::switch(&f.home, ""),
                |_| Ok(true),
                |_, _| panic!("不能回落直连"),
            )
            .unwrap_err();
        assert_eq!(error, "offline");
        assert_eq!(f.state().current_provider, provider.id);
        let rotated = rotated_auth("account-a");
        fs::write(f.home.join("auth.json"), &rotated).unwrap();
        accounts::switch(&f.home, &f.store, &account.id).unwrap();
        assert_eq!(fs::read(f.home.join("auth.json")).unwrap(), rotated);
        assert_eq!(f.archive(&account.id), rotated);
    }

    #[test]
    fn model_retry_repairs_an_earlier_partial_update() {
        let f = Fixture::new("model-retry");
        f.write_auth("account-a");
        fs::write(f.home.join("config.toml"), "model = \"old\"\n").unwrap();
        let account =
            accounts::capture_current(&f.home, &f.store, "pro", "new", &empty_node()).unwrap();
        let (_, changed, _) =
            accounts::update(&f.home, &f.store, &account.id, "pro", "new", &empty_node()).unwrap();
        assert!(changed);
        assert_eq!(config::top_level_model(&f.home), "new");
    }

    #[test]
    fn provider_metadata_error_restores_config_and_model_backup() {
        let f = Fixture::new("provider-rollback");
        fs::write(f.home.join("config.toml"), "model = \"official\"\n").unwrap();
        add_provider(&f, "relay");
        let before = f.config();
        let result = config::with_rollback(&f.home, || {
            config::switch(&f.home, "")?;
            Err::<(), _>("selection write failed".to_string())
        });
        assert!(result.is_err());
        assert_eq!(f.config(), before);
        assert_eq!(
            fs::read_to_string(config::official_model_backup_path(&f.home)).unwrap(),
            "official"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_only_archive_and_config_abort_without_losing_login_or_metadata() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new("io-errors");
        f.write_auth("first");
        fs::write(f.home.join("config.toml"), "model = \"old\"\n").unwrap();
        let first =
            accounts::capture_current(&f.home, &f.store, "first", "old", &empty_node()).unwrap();
        let second = f.add_idle_account("second", &chatgpt_auth("second"));
        let rotated = rotated_auth("first");
        let auth = f.home.join("auth.json");
        fs::write(&auth, &rotated).unwrap();
        let path = f.store.join("metadata.json");
        let metadata = fs::read(&path).unwrap();
        let readonly = |dir: &Path, action: &dyn Fn()| {
            let original = fs::metadata(dir).unwrap().permissions();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o500)).unwrap();
            // root 可以绕过权限，只在确认目录实际不可写时断言权限错误。
            let probe = dir.join("write-check");
            if fs::write(&probe, []).is_err() {
                action();
            }
            fs::set_permissions(dir, original).unwrap();
            let _ = fs::remove_file(probe);
        };
        readonly(&f.store.join("accounts"), &|| {
            assert!(
                accounts::begin_add(&f.home, &f.store, "third", "", "", &empty_node()).is_err()
            );
            assert!(accounts::switch(&f.home, &f.store, &second).is_err());
            assert_eq!(fs::read(&auth).unwrap(), rotated);
            assert_eq!(fs::read(&path).unwrap(), metadata);
        });
        let update = || {
            accounts::update(
                &f.home,
                &f.store,
                &first.id,
                "renamed",
                "new",
                &empty_node(),
            )
        };
        for dir in [&f.home, &f.store] {
            readonly(dir, &|| {
                assert!(update().is_err());
                assert_eq!(fs::read(&path).unwrap(), metadata);
                assert_eq!(config::top_level_model(&f.home), "old");
            });
        }
        assert!(update().unwrap().1);
        assert_eq!(config::top_level_model(&f.home), "new");
    }
}
