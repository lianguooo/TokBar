//! Codex 账号归档与切换核心逻辑：管理 `auth.json` 冷备份、元数据持久化与原子回滚。
//!
//! 修复要点：
//! 1. 不再自动冻结 `config.toml` 的旧模型；仅当账号显式配置非空 `model` 时才写回；
//! 2. 支持未登录态直接进入 `begin_add` 等待新账号登录流程；
//! 3. 切换/添加失败时按原始字节完整还原 `auth.json`、`config.toml` 与 `.tokbar-official-model.bak`；
//! 4. 支持按账号保存可选的 ClashFast 节点绑定（空串表示不指定节点）；
//! 5. 写入全部走唯一临时文件的 0600 原子写，并配合上层互斥锁消除并发竞态。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::config;
use crate::switch_util::{atomic_write_private, new_id, ClashFastNodeBinding};

const METADATA_FILE: &str = "metadata.json";
const ACCOUNTS_DIR: &str = "accounts";

/// 已收录的 Codex ChatGPT 官方账号条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountOption {
    pub id: String,
    pub name: String,
    /// 切换到该账号时写入 `config.toml` 顶层 `model`；空字符串表示不改动当前模型。
    #[serde(default)]
    pub model: String,
    /// 该账号绑定的 ClashFast 节点；`node_id` 为空表示不指定节点。
    #[serde(default)]
    pub clashfast_node: ClashFastNodeBinding,
}

/// 正在等待用户于 Codex 登录的新账号占位记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAccount {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub clashfast_node: ClashFastNodeBinding,
}

/// 切换目标类型枚举：官方账号或自定义供应商。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SelectionKind {
    Account,
    Provider,
}

/// 最近一次主动选择记录，仅作为展示与同账号消歧提示，不替代 `auth.json` 真实身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub kind: SelectionKind,
    pub id: String,
    pub name: String,
}

/// 持久化于 `codex-switch/metadata.json` 的账号元数据。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    #[serde(default)]
    pub accounts: Vec<AccountOption>,
    #[serde(default)]
    pub selection: Option<Selection>,
    #[serde(default)]
    pub pending_account: Option<PendingAccount>,
}

/// 切换前的文件字节快照，用于任一步骤失败时精确回滚到原始磁盘状态。
struct DiskSnapshot {
    auth: Option<Vec<u8>>,
    config: Option<Vec<u8>>,
    official_model_backup: Option<Vec<u8>>,
}

impl DiskSnapshot {
    /// 读取 `auth.json`、`config.toml` 与官方模型备份文件的当前字节。
    fn capture(codex_home: &Path) -> Result<Self, String> {
        Ok(Self {
            auth: read_optional(&codex_home.join("auth.json"))?,
            config: read_optional(&codex_home.join("config.toml"))?,
            official_model_backup: read_optional(&config::official_model_backup_path(codex_home))?,
        })
    }

    fn rollback(&self, home: &Path, error: String) -> String {
        let mut errors = vec![error];
        for (path, before) in [
            (home.join("auth.json"), self.auth.as_deref()),
            (home.join("config.toml"), self.config.as_deref()),
            (
                config::official_model_backup_path(home),
                self.official_model_backup.as_deref(),
            ),
        ] {
            if let Err(err) = restore_file(&path, before) {
                errors.push(err);
            }
        }
        errors.join("；")
    }
}

pub(super) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("读取 {} 失败: {e}", path.display())),
    }
}

fn validate_live(bytes: &[u8]) -> Result<(), String> {
    validate_chatgpt_auth(bytes).map_err(|_| {
        "当前 auth.json 并非可归档的 ChatGPT 登录，已保留原文件。请先在 Codex 中确认登录方式或退出登录".into()
    })
}

/// 只读预检避免因不支持的登录方式或未收录就关闭客户端。退出后写入前仍会重新核验。
pub(super) fn check_live_login(
    home: &Path,
    store: &Path,
    require_saved: bool,
) -> Result<(), String> {
    if let Some(live) = read_optional(&home.join("auth.json"))? {
        validate_live(&live)?;
        if require_saved
            && matching_account(store, &load_metadata(store)?.accounts, None, &live).is_none()
        {
            return Err("当前登录尚未收录，请先收录当前账号再切换".into());
        }
    }
    Ok(())
}

/// 切换前的强制归档不能复用后台尽力刷新的失败语义。
fn ensure_archived(store: &Path, id: &str, live: &[u8]) -> Result<(), String> {
    if read_optional(&archive_path(store, id))?.as_deref() != Some(live) {
        write_archive(store, id, live)?;
    }
    Ok(())
}

/// 收录当前已登录账号（不退出当前会话）。
pub fn capture_current(
    codex_home: &Path,
    store_dir: &Path,
    name: &str,
    model: &str,
    clashfast_node: &ClashFastNodeBinding,
) -> Result<AccountOption, String> {
    let name = name.trim();
    let model = model.trim();
    if name.is_empty() {
        return Err("account name is required".to_string());
    }
    let mut metadata = load_metadata(store_dir)?;
    let (_, providers) = config::read_state(codex_home)?;
    validate_unique_name(name, None, &metadata, &providers)?;

    let auth_path = codex_home.join("auth.json");
    let auth_bytes =
        fs::read(&auth_path).map_err(|e| format!("failed to read {}: {e}", auth_path.display()))?;
    validate_chatgpt_auth(&auth_bytes)?;
    if let Some(existing) = matching_account(store_dir, &metadata.accounts, None, &auth_bytes) {
        return Err(format!(
            "this login is already saved as \"{}\"",
            existing.name
        ));
    }

    // 留空模型时保持空串，避免把当前 config.toml 的模型冻结后在后续切换时覆盖用户新模型。
    let account = AccountOption {
        id: new_id(),
        name: name.to_string(),
        model: model.to_string(),
        clashfast_node: clashfast_node.normalized(),
    };
    write_archive(store_dir, &account.id, &auth_bytes)?;

    metadata.accounts.push(account.clone());
    metadata.selection = Some(Selection {
        kind: SelectionKind::Account,
        id: account.id.clone(),
        name: account.name.clone(),
    });
    if let Err(error) = save_metadata(store_dir, &metadata) {
        let _ = fs::remove_file(archive_path(store_dir, &account.id));
        return Err(error);
    }
    Ok(account)
}

/// 进入添加新账号流程：若当前存在已登录的 ChatGPT 账号则先归档保底再清除 `auth.json`；
/// 仅当文件不存在时视为未登录，其他格式或读取失败时保留原文件。
pub fn begin_add(
    codex_home: &Path,
    store_dir: &Path,
    name: &str,
    current_account_name: &str,
    model: &str,
    clashfast_node: &ClashFastNodeBinding,
) -> Result<PendingAccount, String> {
    let target_name = name.trim();
    if target_name.is_empty() {
        return Err("new account name is required".to_string());
    }
    let mut metadata = load_metadata(store_dir)?;
    if metadata.pending_account.is_some() {
        return Err("an account is already waiting for sign-in".to_string());
    }
    let (_, providers) = config::read_state(codex_home)?;
    validate_unique_name(target_name, None, &metadata, &providers)?;

    let auth_path = codex_home.join("auth.json");
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts, &providers);
    let previous_metadata = metadata.clone();
    let snapshot = DiskSnapshot::capture(codex_home)?;
    let mut created_archive: Option<PathBuf> = None;

    if let Some(auth_bytes) = snapshot.auth.as_deref() {
        validate_live(auth_bytes)?;
        // 若当前已登录 ChatGPT 账号，必须先确保其有可恢复的归档备份再登出。
        let preserved = match matching_account(
            store_dir,
            &metadata.accounts,
            selection.as_ref(),
            auth_bytes,
        ) {
            Some(account) => account,
            None => {
                let preserved_name = current_account_name.trim();
                if preserved_name.is_empty() {
                    return Err("the current login is not saved yet; name it first".to_string());
                }
                if preserved_name.eq_ignore_ascii_case(target_name) {
                    return Err("the current and new account names must differ".to_string());
                }
                validate_unique_name(preserved_name, None, &metadata, &providers)?;
                let account = AccountOption {
                    id: new_id(),
                    name: preserved_name.to_string(),
                    model: String::new(),
                    clashfast_node: ClashFastNodeBinding::default(),
                };
                write_archive(store_dir, &account.id, auth_bytes)?;
                metadata.accounts.push(account.clone());
                created_archive = Some(archive_path(store_dir, &account.id));
                account
            }
        };
        ensure_archived(store_dir, &preserved.id, auth_bytes)?;
        metadata.selection = Some(Selection {
            kind: SelectionKind::Account,
            id: preserved.id.clone(),
            name: preserved.name.clone(),
        });
    }

    let pending = PendingAccount {
        id: new_id(),
        name: target_name.to_string(),
        model: model.trim().to_string(),
        clashfast_node: clashfast_node.normalized(),
    };
    metadata.pending_account = Some(pending.clone());
    if let Err(error) = save_metadata(store_dir, &metadata) {
        if let Some(path) = created_archive {
            let _ = fs::remove_file(path);
        }
        return Err(error);
    }

    let clear = || -> Result<(), String> {
        config::switch(codex_home, "")?;
        if snapshot.auth.is_some() {
            fs::remove_file(&auth_path)
                .map_err(|e| format!("failed to remove {}: {e}", auth_path.display()))?;
        }
        Ok(())
    };
    if let Err(error) = clear() {
        let error = snapshot.rollback(codex_home, error);
        if let Err(rollback) = save_metadata(store_dir, &previous_metadata) {
            return Err(format!("{error}；恢复账号记录失败: {rollback}"));
        }
        // 回滚失败时不可删除原登录的唯一备份。
        if let Some(path) = created_archive {
            if read_optional(&auth_path).ok().flatten() == snapshot.auth {
                let _ = fs::remove_file(path);
            }
        }
        return Err(error);
    }
    Ok(pending)
}

/// 检查待登录占位是否已在 Codex 完成新账号登录；若检测到新 `account_id`，自动收录归档。
pub fn reconcile_pending(
    codex_home: &Path,
    store_dir: &Path,
) -> Result<Option<AccountOption>, String> {
    let mut metadata = load_metadata(store_dir)?;
    let Some(pending) = metadata.pending_account.clone() else {
        return Ok(None);
    };
    let auth_path = codex_home.join("auth.json");
    let auth_bytes = match fs::read(&auth_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("failed to read {}: {error}", auth_path.display())),
    };
    // 半写文件或非 ChatGPT 凭据说明登录尚未完成，继续等待。
    if validate_chatgpt_auth(&auth_bytes).is_err() || chatgpt_account_id(&auth_bytes).is_none() {
        return Ok(None);
    }
    // 身份与已有归档重合说明用户重新登录回了旧账号，不能误收录为新账号。
    if matching_account(store_dir, &metadata.accounts, None, &auth_bytes).is_some() {
        return Ok(None);
    }

    let account = AccountOption {
        id: pending.id,
        name: pending.name,
        model: pending.model,
        clashfast_node: pending.clashfast_node,
    };
    let apply_model = !account.model.is_empty() && config::read_state(codex_home)?.0.is_empty();
    write_archive(store_dir, &account.id, &auth_bytes)?;
    metadata.accounts.push(account.clone());
    metadata.selection = Some(Selection {
        kind: SelectionKind::Account,
        id: account.id.clone(),
        name: account.name.clone(),
    });
    metadata.pending_account = None;
    if let Err(error) = save_with_model(
        codex_home,
        store_dir,
        &metadata,
        apply_model.then_some(account.model.as_str()),
    ) {
        let _ = fs::remove_file(archive_path(store_dir, &account.id));
        return Err(error);
    }
    Ok(Some(account))
}

/// 校验目标账号及其归档凭据存在且合法（供上层在退出应用与激活代理前提前做前置检查）。
pub fn load_switch_target(store_dir: &Path, account_id: &str) -> Result<AccountOption, String> {
    let metadata = load_metadata(store_dir)?;
    let account = metadata
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .cloned()
        .ok_or("account no longer exists")?;
    let path = archive_path(store_dir, &account.id);
    let auth_bytes =
        fs::read(&path).map_err(|e| format!("failed to read backup {}: {e}", path.display()))?;
    validate_chatgpt_auth(&auth_bytes)?;
    Ok(account)
}

/// 恢复指定账号的 `auth.json` 并切回官方模式；任何一步失败均精确回滚磁盘与元数据。
pub fn switch(
    codex_home: &Path,
    store_dir: &Path,
    account_id: &str,
) -> Result<(AccountOption, bool), String> {
    let mut metadata = load_metadata(store_dir)?;
    let account = metadata
        .accounts
        .iter()
        .find(|account| account.id == account_id)
        .cloned()
        .ok_or("account no longer exists")?;
    let path = archive_path(store_dir, &account.id);
    let auth_bytes =
        fs::read(&path).map_err(|e| format!("failed to read backup {}: {e}", path.display()))?;
    validate_chatgpt_auth(&auth_bytes)?;

    let auth_path = codex_home.join("auth.json");
    let snapshot = DiskSnapshot::capture(codex_home)?;
    let (previous_provider, providers) = config::read_state(codex_home)?;
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts, &providers);
    let already_selected = metadata.selection.as_ref().is_some_and(|selection| {
        selection.kind == SelectionKind::Account && selection.id == account.id
    });
    let live_same = if let Some(live) = snapshot.auth.as_deref() {
        validate_live(live)?;
        let current = matching_account(store_dir, &metadata.accounts, selection.as_ref(), live)
            .ok_or("当前登录尚未收录，请先收录当前账号再切换")?;
        ensure_archived(store_dir, &current.id, live)?;
        current.id == account.id
    } else {
        false
    };
    let model_needs_sync =
        !account.model.is_empty() && config::top_level_model(codex_home) != account.model;

    if previous_provider.is_empty() && already_selected && live_same && !model_needs_sync {
        return Ok((account, false));
    }

    // 同一账号从供应商模式切回时，不能用刷新前读到的旧归档覆盖轮换后的令牌。
    if !live_same {
        write_private_file(&auth_path, &auth_bytes)?;
    }
    let mut apply = || -> Result<(), String> {
        config::switch(codex_home, "")?;
        if !account.model.is_empty() {
            config::set_top_level_model_in_home(codex_home, &account.model)?;
        }
        metadata.selection = Some(Selection {
            kind: SelectionKind::Account,
            id: account.id.clone(),
            name: account.name.clone(),
        });
        save_metadata(store_dir, &metadata)
    };
    apply().map_err(|error| snapshot.rollback(codex_home, error))?;
    Ok((account, true))
}

/// 修改账号名称、模型与可选 ClashFast 节点绑定，返回 `(更新后账号, 是否有变更, 是否需要重启生效)`。
pub fn update(
    codex_home: &Path,
    store_dir: &Path,
    account_id: &str,
    name: &str,
    model: &str,
    clashfast_node: &ClashFastNodeBinding,
) -> Result<(AccountOption, bool, bool), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("account name is required".to_string());
    }
    let model = model.trim();
    let normalized_node = clashfast_node.normalized();
    let mut metadata = load_metadata(store_dir)?;
    let (current_provider, providers) = config::read_state(codex_home)?;
    validate_unique_name(name, Some(account_id), &metadata, &providers)?;

    // 待登录占位尚未产生归档，但仍允许编辑其名称、模型和节点。
    if let Some(pending) = metadata
        .pending_account
        .as_mut()
        .filter(|pending| pending.id == account_id)
    {
        let node_changed = pending.clashfast_node != normalized_node;
        if pending.name == name && pending.model == model && !node_changed {
            let account = AccountOption {
                id: pending.id.clone(),
                name: pending.name.clone(),
                model: pending.model.clone(),
                clashfast_node: pending.clashfast_node.clone(),
            };
            return Ok((account, false, false));
        }
        pending.name = name.to_string();
        pending.model = model.to_string();
        pending.clashfast_node = normalized_node;
        let account = AccountOption {
            id: pending.id.clone(),
            name: pending.name.clone(),
            model: pending.model.clone(),
            clashfast_node: pending.clashfast_node.clone(),
        };
        save_metadata(store_dir, &metadata)?;
        return Ok((account, true, node_changed));
    }

    let index = metadata
        .accounts
        .iter()
        .position(|account| account.id == account_id)
        .ok_or("account no longer exists")?;
    let previous = metadata.accounts[index].clone();
    let node_changed = previous.clashfast_node != normalized_node;
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts, &providers);
    let is_live = current_provider.is_empty()
        && read_optional(&codex_home.join("auth.json"))?.is_some_and(|auth| {
            matching_account(store_dir, &metadata.accounts, selection.as_ref(), &auth)
                .is_some_and(|matched| matched.id == account_id)
        });
    let sync_model = is_live && !model.is_empty() && config::top_level_model(codex_home) != model;
    if previous.name == name && previous.model == model && !node_changed && !sync_model {
        return Ok((previous, false, false));
    }

    metadata.accounts[index].name = name.to_string();
    metadata.accounts[index].model = model.to_string();
    metadata.accounts[index].clashfast_node = normalized_node;
    let account = metadata.accounts[index].clone();
    if let Some(selection) = metadata
        .selection
        .as_mut()
        .filter(|s| s.kind == SelectionKind::Account && s.id == account.id)
    {
        selection.name = account.name.clone();
    }
    save_with_model(
        codex_home,
        store_dir,
        &metadata,
        sync_model.then_some(account.model.as_str()),
    )?;
    Ok((account, true, is_live && (node_changed || sync_model)))
}

/// 模型先写，元数据作为最后一步。元数据原子写失败时撤回模型变更，允许原参数重试。
fn save_with_model(
    home: &Path,
    store: &Path,
    metadata: &Metadata,
    model: Option<&str>,
) -> Result<(), String> {
    let Some(model) = model else {
        return save_metadata(store, metadata);
    };
    let path = home.join("config.toml");
    let before = read_optional(&path)?;
    config::set_top_level_model_in_home(home, model)?;
    save_metadata(store, metadata).map_err(|error| match restore_file(&path, before.as_deref()) {
        Ok(()) => error,
        Err(rollback) => format!("{error}；{rollback}"),
    })
}

/// 删除未激活的归档账号（或取消待登录占位）；禁止删除当前已登录账号。
pub fn delete(
    codex_home: &Path,
    store_dir: &Path,
    account_id: &str,
) -> Result<AccountOption, String> {
    let mut metadata = load_metadata(store_dir)?;
    if metadata
        .pending_account
        .as_ref()
        .is_some_and(|pending| pending.id == account_id)
    {
        let pending = metadata.pending_account.take().expect("checked above");
        save_metadata(store_dir, &metadata)?;
        return Ok(AccountOption {
            id: pending.id,
            name: pending.name,
            model: pending.model,
            clashfast_node: pending.clashfast_node,
        });
    }

    let (_, providers) = config::read_state(codex_home)?;
    let selection = valid_selection(metadata.selection.clone(), &metadata.accounts, &providers);
    let live_id = live_account_id(
        codex_home,
        store_dir,
        &metadata.accounts,
        selection.as_ref(),
    );
    if live_id == account_id {
        return Err("the signed-in account cannot be deleted; switch away first".to_string());
    }
    if metadata.pending_account.is_some()
        && selection
            .as_ref()
            .is_some_and(|s| s.kind == SelectionKind::Account && s.id == account_id)
    {
        return Err("this account is protecting a pending sign-in".to_string());
    }

    let index = metadata
        .accounts
        .iter()
        .position(|account| account.id == account_id)
        .ok_or("account no longer exists")?;
    let account = metadata.accounts[index].clone();
    let path = archive_path(store_dir, &account.id);
    let archived = fs::read(&path).unwrap_or_default();
    let previous_metadata = metadata.clone();
    metadata.accounts.remove(index);
    if metadata
        .selection
        .as_ref()
        .is_some_and(|s| s.kind == SelectionKind::Account && s.id == account.id)
    {
        metadata.selection = None;
    }
    save_metadata(store_dir, &metadata)?;
    if path.exists() {
        if let Err(error) = fs::remove_file(&path) {
            let _ = save_metadata(store_dir, &previous_metadata);
            if !archived.is_empty() {
                let _ = write_private_file(&path, &archived);
            }
            return Err(format!(
                "failed to delete backup {}: {error}",
                path.display()
            ));
        }
    }
    Ok(account)
}

/// 从 CodexPlusPlus 外部目录导入账号的结果统计。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOutcome {
    pub imported: Vec<AccountOption>,
    pub skipped_existing: usize,
    pub skipped_invalid: usize,
}

/// 按 ChatGPT `account_id` 去重导入 CodexPlusPlus 归档账号。
pub fn import_from(
    source_store: &Path,
    codex_home: &Path,
    store_dir: &Path,
) -> Result<ImportOutcome, String> {
    let source = load_metadata(source_store)?;
    if source.accounts.is_empty() {
        return Err("no accounts found in the source store".to_string());
    }
    let mut metadata = load_metadata(store_dir)?;
    let (_, providers) = config::read_state(codex_home)?;

    let mut outcome = ImportOutcome {
        imported: Vec::new(),
        skipped_existing: 0,
        skipped_invalid: 0,
    };
    for candidate in &source.accounts {
        let bytes = match fs::read(archive_path(source_store, &candidate.id)) {
            Ok(bytes) => bytes,
            Err(_) => {
                outcome.skipped_invalid += 1;
                continue;
            }
        };
        if validate_chatgpt_auth(&bytes).is_err() {
            outcome.skipped_invalid += 1;
            continue;
        }
        if matching_account(store_dir, &metadata.accounts, None, &bytes).is_some() {
            outcome.skipped_existing += 1;
            continue;
        }

        let account = AccountOption {
            id: new_id(),
            name: unique_name(&candidate.name, &metadata, &providers),
            model: candidate.model.clone(),
            clashfast_node: ClashFastNodeBinding::default(),
        };
        if write_archive(store_dir, &account.id, &bytes).is_err() {
            outcome.skipped_invalid += 1;
            continue;
        }
        metadata.accounts.push(account.clone());
        outcome.imported.push(account);
    }

    if !outcome.imported.is_empty() {
        if let Err(error) = save_metadata(store_dir, &metadata) {
            for account in &outcome.imported {
                let _ = fs::remove_file(archive_path(store_dir, &account.id));
            }
            return Err(error);
        }
    }
    Ok(outcome)
}

/// 统计外部 CodexPlusPlus 目录中尚未收录的账号数量。
pub fn importable_count(
    source_store: &Path,
    store_dir: &Path,
    accounts: &[AccountOption],
) -> usize {
    load_metadata(source_store)
        .map(|source| {
            source
                .accounts
                .iter()
                .filter(|candidate| {
                    fs::read(archive_path(source_store, &candidate.id))
                        .ok()
                        .filter(|bytes| validate_chatgpt_auth(bytes).is_ok())
                        .is_some_and(|bytes| {
                            matching_account(store_dir, accounts, None, &bytes).is_none()
                        })
                })
                .count()
        })
        .unwrap_or(0)
}

/// 为导入时重名的账号生成不冲突的后缀名称。
fn unique_name(
    preferred: &str,
    metadata: &Metadata,
    providers: &[config::ProviderOption],
) -> String {
    let preferred = preferred.trim();
    let base = if preferred.is_empty() {
        "account"
    } else {
        preferred
    };
    if validate_unique_name(base, None, metadata, providers).is_ok() {
        return base.to_string();
    }
    for suffix in 2..100 {
        let candidate = format!("{base} {suffix}");
        if validate_unique_name(&candidate, None, metadata, providers).is_ok() {
            return candidate;
        }
    }
    format!("{base} {}", new_id())
}

/// 记录最近一次选择项到元数据中。
pub fn record_selection(store_dir: &Path, selection: Selection) -> Result<(), String> {
    let mut metadata = load_metadata(store_dir)?;
    metadata.selection = Some(selection);
    save_metadata(store_dir, &metadata)
}

/// 获取当前 `auth.json` 对应的已收录账号 ID，未匹配时返回空字符串。
pub fn live_account_id(
    codex_home: &Path,
    store_dir: &Path,
    accounts: &[AccountOption],
    selection: Option<&Selection>,
) -> String {
    fs::read(codex_home.join("auth.json"))
        .ok()
        .filter(|bytes| validate_chatgpt_auth(bytes).is_ok())
        .and_then(|bytes| matching_account(store_dir, accounts, selection, &bytes))
        .map(|account| account.id)
        .unwrap_or_default()
}

/// 检查 `$CODEX_HOME/auth.json` 是否存在有效的 ChatGPT 登录凭据。
pub fn has_live_auth(codex_home: &Path) -> bool {
    fs::read(codex_home.join("auth.json"))
        .ok()
        .is_some_and(|bytes| validate_chatgpt_auth(&bytes).is_ok())
}

/// 过滤掉已被删除的失效 selection 记录。
pub fn valid_selection(
    selection: Option<Selection>,
    accounts: &[AccountOption],
    providers: &[config::ProviderOption],
) -> Option<Selection> {
    selection.filter(|selection| match selection.kind {
        SelectionKind::Account => accounts.iter().any(|a| a.id == selection.id),
        SelectionKind::Provider => providers.iter().any(|p| p.id == selection.id),
    })
}

/// 将实时 `auth.json` 同步回其对应归档文件，保持轮换后的令牌最新（仅写已匹配归档）。
pub fn refresh_archive(
    store_dir: &Path,
    accounts: &[AccountOption],
    selection: Option<&Selection>,
    auth_bytes: Option<&[u8]>,
) {
    let Some(auth_bytes) = auth_bytes else {
        return;
    };
    if validate_chatgpt_auth(auth_bytes).is_err() || chatgpt_account_id(auth_bytes).is_none() {
        return;
    }
    let Some(account) = matching_account(store_dir, accounts, selection, auth_bytes) else {
        return;
    };
    let path = archive_path(store_dir, &account.id);
    if fs::read(&path)
        .ok()
        .is_some_and(|bytes| bytes == auth_bytes)
    {
        return;
    }
    let _ = write_private_file(&path, auth_bytes);
}

/// 无锁内部版本：将当前活跃登录同步回对应归档，返回是否实际发生更新。
pub(super) fn refresh_live_archive_unlocked(codex_home: &Path, store_dir: &Path) -> bool {
    let Ok(metadata) = load_metadata(store_dir) else {
        return false;
    };
    if metadata.accounts.is_empty() {
        return false;
    }
    let Ok(live) = fs::read(codex_home.join("auth.json")) else {
        return false;
    };
    let selection = metadata.selection.clone();
    let before = matching_account(store_dir, &metadata.accounts, selection.as_ref(), &live)
        .map(|account| archive_path(store_dir, &account.id))
        .and_then(|path| fs::read(path).ok());
    refresh_archive(
        store_dir,
        &metadata.accounts,
        selection.as_ref(),
        Some(&live),
    );
    before.is_some_and(|bytes| bytes != live)
}

/// 线程安全入口：在全局切换锁保护下刷新当前已登录账号的归档，避免与前台切换产生竞态。
pub fn refresh_live_archive(codex_home: &Path, store_dir: &Path) -> bool {
    let Ok(_guard) = super::lock_switch() else {
        return false;
    };
    refresh_live_archive_unlocked(codex_home, store_dir)
}

/// 读取 `metadata.json`；文件不存在时返回空默认值。
pub fn load_metadata(store_dir: &Path) -> Result<Metadata, String> {
    let path = store_dir.join(METADATA_FILE);
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map_err(|e| format!("failed to parse {}: {e}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Metadata::default()),
        Err(error) => Err(format!("failed to read {}: {error}", path.display())),
    }
}

/// 原子写入 `metadata.json`（0600 权限）。
fn save_metadata(store_dir: &Path, metadata: &Metadata) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(metadata).map_err(|e| e.to_string())?;
    write_private_file(&store_dir.join(METADATA_FILE), &bytes)
}

/// 校验账号名称在所有账号、供应商与待登录项中不区分大小写唯一。
fn validate_unique_name(
    name: &str,
    excluded_id: Option<&str>,
    metadata: &Metadata,
    providers: &[config::ProviderOption],
) -> Result<(), String> {
    if metadata
        .accounts
        .iter()
        .any(|a| Some(a.id.as_str()) != excluded_id && a.name.eq_ignore_ascii_case(name))
    {
        return Err(format!("\"{name}\" is already used by an account"));
    }
    if providers
        .iter()
        .any(|p| Some(p.id.as_str()) != excluded_id && p.name.eq_ignore_ascii_case(name))
    {
        return Err(format!("\"{name}\" is already used by a provider"));
    }
    if metadata
        .pending_account
        .as_ref()
        .is_some_and(|p| Some(p.id.as_str()) != excluded_id && p.name.eq_ignore_ascii_case(name))
    {
        return Err(format!("\"{name}\" is waiting for sign-in"));
    }
    Ok(())
}

/// 按 ChatGPT 身份匹配实时凭据对应的归档账号，同身份多条目时优先 `selection`。
fn matching_account(
    store_dir: &Path,
    accounts: &[AccountOption],
    selection: Option<&Selection>,
    auth_bytes: &[u8],
) -> Option<AccountOption> {
    let archived_matches = |account: &AccountOption| {
        fs::read(archive_path(store_dir, &account.id))
            .ok()
            .is_some_and(|bytes| same_chatgpt_account(&bytes, auth_bytes))
    };
    if let Some(selected) = selection
        .filter(|selection| selection.kind == SelectionKind::Account)
        .and_then(|selection| accounts.iter().find(|a| a.id == selection.id))
        .filter(|account| archived_matches(account))
    {
        return Some(selected.clone());
    }
    accounts.iter().find(|a| archived_matches(a)).cloned()
}

/// 比较两份凭据是否属于同一 ChatGPT 账号：优先按稳定 `account_id`，缺失时退回字节全等。
fn same_chatgpt_account(left: &[u8], right: &[u8]) -> bool {
    match (chatgpt_account_id(left), chatgpt_account_id(right)) {
        (Some(left_id), Some(right_id)) => left_id == right_id,
        _ => left == right,
    }
}

/// 从 `auth.json` 提取 `tokens.account_id`。
fn chatgpt_account_id(auth_bytes: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(auth_bytes).ok()?;
    value
        .get("tokens")
        .and_then(Value::as_object)
        .and_then(|tokens| tokens.get("account_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// 校验 `auth.json` 是否为有效的 ChatGPT 登录凭据。
fn validate_chatgpt_auth(auth_bytes: &[u8]) -> Result<(), String> {
    let value: Value = serde_json::from_slice(auth_bytes)
        .map_err(|_| "auth.json is not valid JSON".to_string())?;
    let object = value
        .as_object()
        .ok_or("auth.json must be a JSON object".to_string())?;
    let is_chatgpt = object
        .get("auth_mode")
        .and_then(Value::as_str)
        .is_some_and(|mode| mode.eq_ignore_ascii_case("chatgpt"));
    let has_token = object
        .get("tokens")
        .and_then(Value::as_object)
        .is_some_and(|tokens| {
            ["access_token", "id_token", "refresh_token"]
                .iter()
                .any(|key| {
                    tokens
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|token| !token.trim().is_empty())
                })
        });
    if !is_chatgpt || !has_token {
        return Err("auth.json is not a signed-in ChatGPT account".to_string());
    }
    Ok(())
}

/// 写入账号归档并立即回读校验字节一致，防止半写损坏备份。
fn write_archive(store_dir: &Path, account_id: &str, auth_bytes: &[u8]) -> Result<(), String> {
    let path = archive_path(store_dir, account_id);
    write_private_file(&path, auth_bytes)?;
    let written =
        fs::read(&path).map_err(|e| format!("failed to verify backup {}: {e}", path.display()))?;
    if written != auth_bytes {
        let _ = fs::remove_file(&path);
        return Err("account backup failed verification".to_string());
    }
    Ok(())
}

/// 私有敏感文件原子写入（0600 权限 + 唯一临时文件）。
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_write_private(path, bytes)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// 对未变化的文件不做写操作。配置也可能含供应商密钥，按私有权限恢复。
pub(super) fn restore_file(path: &Path, bytes: Option<&[u8]>) -> Result<(), String> {
    if read_optional(path)?.as_deref() == bytes {
        return Ok(());
    }
    match bytes {
        Some(bytes) => atomic_write_private(path, bytes),
        None => fs::remove_file(path),
    }
    .map_err(|e| format!("恢复 {} 失败: {e}", path.display()))
}

/// 按内部生成的账号 ID 拼接归档文件路径（不接收用户输入路径）。
pub(super) fn archive_path(store_dir: &Path, account_id: &str) -> PathBuf {
    store_dir
        .join(ACCOUNTS_DIR)
        .join(format!("{account_id}.auth.json"))
}
