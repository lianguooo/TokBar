//! Explicit live smoke test: cargo run --example account_probe_live -- plus
//! Uses the real backend and a private temporary journal; never changes live auth.
use std::{fs, path::PathBuf};
use tokbar_lib::codex_switch::{accounts, probe};
struct Temp(PathBuf);
impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let name = std::env::args().nth(1).ok_or("Specify an existing account name")?;
    let source = dirs::home_dir().ok_or("No home")?.join("Library/Application Support/com.tokbar.app/codex-switch");
    let metadata = accounts::load_metadata(&source)?;
    let account = metadata.accounts.iter().find(|a| a.name == name).ok_or("Account not found")?;
    let root = Temp(std::env::temp_dir().join(format!("tokbar-live-probe-{}", std::process::id())));
    let store = root.0.join("codex-switch");
    fs::create_dir_all(store.join("accounts"))?;
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700))?;
    }
    let archive = format!("{}.auth.json", account.id);
    fs::copy(source.join("accounts").join(&archive), store.join("accounts").join(&archive))?;
    fs::write(store.join("metadata.json"), serde_json::to_vec(&serde_json::json!({"accounts":[account]}))?)?;
    let state = probe::action(&root.0, &account.id, "refresh", None)?;
    println!("quota: {}", serde_json::to_string(&state)?);
    if state.error.is_some() { return Err("Live quota check failed".into()); }
    let enabled = probe::action(&root.0, &account.id, "enable", Some(true))?;
    if enabled.error.is_some() { return Err("Live scheduling failed".into()); }
    assert!(enabled.enabled && enabled.next_run_at.is_some());
    let manual = probe::action(&root.0, &account.id, "test", None)?;
    println!("manual: {}", serde_json::to_string(&manual)?);
    if manual.status != "success" && manual.status != "skipped" { return Err("Live manual test failed".into()); }
    // Accelerate only the local due timestamp to exercise the real scheduler
    // without claiming that the upstream five-hour clock has elapsed.
    let mut journal = probe::states(&root.0)?;
    journal.get_mut(&account.id).unwrap().next_run_at = Some(chrono::Utc::now().timestamp()-1);
    fs::write(store.join("probes.json"), serde_json::to_vec(&journal)?)?;
    probe::tick(&root.0)?;
    let after = probe::states(&root.0)?;
    println!("scheduled: {}", serde_json::to_string(&after[&account.id])?);
    assert!(matches!(after[&account.id].status.as_str(), "success" | "skipped"));
    let saved_attempt = after[&account.id].attempted_at;
    probe::tick(&root.0)?;
    assert_eq!(probe::states(&root.0)?[&account.id].attempted_at, saved_attempt);
    let disabled = probe::action(&root.0, &account.id, "enable", Some(false))?;
    assert!(!disabled.enabled && disabled.next_run_at.is_none());
    println!("PASS: real quota, manual request/skip, accelerated due scheduler, repeat guard, disable");
    Ok(())
}
