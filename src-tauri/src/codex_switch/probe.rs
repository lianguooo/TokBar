//! Account-scoped quota checks and opt-in reset probes. Never switches live auth.
//! The separate journal is serialized across UI/background work; an attempt is
//! persisted BEFORE POST so restart/timeouts cannot send the same probe again.
use super::{accounts, atomic_write, codex_home, store_dir};
use crate::clashfast::lease_node;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
    sync::Mutex,
    time::Duration,
};

static LOCK: Mutex<()> = Mutex::new(());
const FIVE_HOURS: i64 = 18_000;
const DELAY: i64 = 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProbeState {
    pub enabled: bool,
    pub quota: Option<Quota>,
    pub next_run_at: Option<i64>,
    pub checked_at: Option<i64>,
    pub attempted_at: Option<i64>,
    pub status: String,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    pub primary: Window,
    pub secondary: Option<Window>,
    pub allowed: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    /// The server-reported duration; absence is unknown, never assumed weekly.
    #[serde(default)]
    pub window_seconds: Option<i64>,
    pub remaining_percent: f64,
    pub reset_at: Option<i64>,
}
type Journal = BTreeMap<String, ProbeState>;
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn load(store: &Path) -> Result<Journal, String> {
    match fs::read(store.join("probes.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "Invalid probe settings".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal::new()),
        Err(_) => Err("Cannot read probe settings".into()),
    }
}
fn save(store: &Path, journal: &Journal) -> Result<(), String> {
    atomic_write(
        &store.join("probes.json"),
        &serde_json::to_vec_pretty(journal).map_err(|e| e.to_string())?,
    )
    .map_err(|_| "Cannot save probe settings".into())
}
fn validate(store: &Path, id: &str) -> Result<accounts::AccountOption, String> {
    // Even a manually edited metadata file must not allow traversal.
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Invalid account id".into());
    }
    accounts::load_metadata(store)?
        .accounts
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| "Account no longer exists".into())
}

pub fn states(cache: &Path) -> Result<Journal, String> {
    let _guard = LOCK.lock().map_err(|_| "Probe lock unavailable")?;
    let store = store_dir(cache);
    let accounts = accounts::load_metadata(&store)?.accounts;
    let mut journal = load(&store)?;
    journal.retain(|id, _| accounts.iter().any(|a| a.id == *id));
    Ok(journal)
}

// Only access_token + account_id stay in Rust. Do not include remote response
// bodies or credentials in errors/journal/UI. Idle expired logins need re-login.
struct Credentials {
    token: String,
    account: String,
    node_id: String,
}
fn credentials(home: &Path, store: &Path, id: &str) -> Result<Credentials, String> {
    // 在同一把切换锁下读取账号绑定和凭据，网络请求不占用切换锁。
    let _guard = super::lock_switch()?;
    let account = validate(store, id)?;
    accounts::refresh_live_archive_unlocked(home, store);
    let bytes =
        fs::read(accounts::archive_path(store, id)).map_err(|_| "Cannot read account backup")?;
    let auth: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid account backup")?;
    let field = |name: &str| {
        auth["tokens"][name]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "Account credentials missing; sign in again in Codex".to_string())
    };
    Ok(Credentials {
        token: field("access_token")?,
        account: field("account_id")?,
        node_id: account.clashfast_node.node_id,
    })
}
fn client(
    node_id: &str,
    lease: impl FnOnce(&str) -> Result<u16, String>,
) -> Result<ureq::Agent, String> {
    let mut builder = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(60))
        .redirects(0);
    if !node_id.is_empty() {
        // 不能借用随桌面账号切换的固定端口。绑定失败必须终止请求。
        let port = lease(node_id)?;
        let proxy = ureq::Proxy::new(format!("socks5://127.0.0.1:{port}"))
            .map_err(|_| "Invalid ClashFast proxy")?;
        builder = builder.proxy(proxy);
    }
    Ok(builder.build())
}
fn request(agent: &ureq::Agent, method: &str, url: &str, auth: &Credentials) -> ureq::Request {
    agent
        .request(method, url)
        .set("Authorization", &format!("Bearer {}", auth.token))
        .set("ChatGPT-Account-Id", &auth.account)
        .set("originator", "codex_cli_rs")
}
fn http_error(error: ureq::Error) -> String {
    match error {
        ureq::Error::Status(401 | 403, _) => {
            "Account authorization expired or denied; sign in again in Codex".into()
        }
        ureq::Error::Status(code, _) => format!("OpenAI request failed (HTTP {code})"),
        ureq::Error::Transport(_) => "OpenAI connection failed or timed out".into(),
    }
}
fn window(value: &Value) -> Result<Window, String> {
    let used = value["used_percent"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or("Quota percentage unavailable; probe skipped")?;
    Ok(Window {
        window_seconds: value["limit_window_seconds"].as_i64().filter(|seconds| *seconds > 0),
        remaining_percent: (100.0 - used).clamp(0.0, 100.0),
        reset_at: value["reset_at"].as_i64().filter(|t| *t > 0),
    })
}
fn parse_quota(value: &Value) -> Result<Quota, String> {
    let rate = &value["rate_limit"];
    let primary = &rate["primary_window"];
    if primary["limit_window_seconds"].as_i64() != Some(FIVE_HOURS) {
        return Err("Five-hour quota unavailable; probe skipped".into());
    }
    Ok(Quota {
        primary: window(primary)?,
        secondary: if rate["secondary_window"].is_null() {
            None
        } else {
            Some(window(&rate["secondary_window"])?)
        },
        allowed: rate["allowed"]
            .as_bool()
            .ok_or("Quota availability unknown; probe skipped")?
            && rate["limit_reached"].as_bool() != Some(true),
    })
}
fn fetch_quota(agent: &ureq::Agent, auth: &Credentials) -> Result<Quota, String> {
    let response = request(
        agent,
        "GET",
        "https://chatgpt.com/backend-api/wham/usage",
        auth,
    )
    .call()
    .map_err(http_error)?;
    let value: Value = serde_json::from_reader(response.into_reader().take(1024 * 1024))
        .map_err(|_| "Invalid quota response; probe skipped")?;
    parse_quota(&value)
}
fn exhausted(q: &Quota) -> bool {
    !q.allowed
        || q.primary.remaining_percent <= 0.0
        || q.secondary
            .as_ref()
            .is_some_and(|w| w.remaining_percent <= 0.0)
}
fn next_run(q: &Quota, time: i64, attempted: Option<i64>) -> i64 {
    let floor = attempted.map_or(time + if exhausted(q) { 300 } else { DELAY }, |t| {
        t + FIVE_HOURS + DELAY
    });
    let mut next = q
        .primary
        .reset_at
        .filter(|t| *t > time)
        .map_or(floor, |t| t + DELAY);
    if let Some(secondary) = q.secondary.as_ref().filter(|w| w.remaining_percent <= 0.0) {
        next = next.max(
            secondary
                .reset_at
                .filter(|t| *t > time)
                .map_or(time + 300, |t| t + DELAY),
        );
    }
    // Stale reset timestamps must not create a tight loop after a request.
    next.max(time + DELAY)
}
fn body() -> Value {
    json!({"model":"gpt-5.6-luna", "reasoning":{"effort":"low"},
        "instructions":"Reply briefly to the greeting.",
        "input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}],
        "tools":[], "tool_choice":"auto", "parallel_tool_calls":false,
        "store":false, "stream":true, "include":[]})
}
fn consume_stream(reader: impl Read) -> Result<(), String> {
    let mut data = String::new();
    for line in BufReader::new(reader.take(1024 * 1024)).lines() {
        let line = line.map_err(|_| "Test response interrupted; delivery may have occurred")?;
        if line.is_empty() {
            if !data.is_empty() && data != "[DONE]" {
                let event: Value =
                    serde_json::from_str(&data).map_err(|_| "Invalid test response")?;
                match event["type"].as_str() {
                    Some("response.completed") if event["response"]["status"] == "completed" => {
                        return Ok(())
                    }
                    Some("response.failed" | "response.incomplete" | "error") => {
                        return Err("Model test failed; check account/model availability".into())
                    }
                    _ => {}
                }
            }
            data.clear();
        } else if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.trim_start());
        }
    }
    Err("Test stream ended without completion; delivery may have occurred".into())
}
fn send_hi(agent: &ureq::Agent, auth: &Credentials) -> Result<(), String> {
    let response = request(
        agent,
        "POST",
        "https://chatgpt.com/backend-api/codex/responses",
        auth,
    )
    .set("Accept", "text/event-stream")
    .send_json(body())
    .map_err(http_error)?;
    consume_stream(response.into_reader())
}

/// refresh only reads quota; test also sends hi; enable persists before its
/// initial quota read. Disabling never requires a successful network request.
pub fn action(
    cache: &Path,
    id: &str,
    action: &str,
    enabled: Option<bool>,
) -> Result<ProbeState, String> {
    let _guard = LOCK.lock().map_err(|_| "Probe lock unavailable")?;
    let store = store_dir(cache);
    validate(&store, id)?;
    let mut journal = load(&store)?;
    match action {
        "enable" => {
            let entry = journal.entry(id.into()).or_default();
            entry.enabled = enabled.ok_or("Missing enabled value")?;
            if entry.enabled {
                // A failed initial query must retry scheduling, not send using old quota.
                entry.quota = None;
            }
            entry.next_run_at = if entry.enabled { Some(now()) } else { None };
            save(&store, &journal)?;
            if !journal[id].enabled {
                return Ok(journal[id].clone());
            }
        }
        "refresh" | "test" => {}
        _ => return Err("Unknown probe action".into()),
    }
    execute(&store, id, &mut journal, action == "test")?;
    Ok(journal[id].clone())
}
trait Transport {
    fn quota(&self) -> Result<Quota, String>;
    fn send(&self) -> Result<(), String>;
}
struct LiveTransport {
    auth: Credentials,
}
impl Transport for LiveTransport {
    fn quota(&self) -> Result<Quota, String> {
        fetch_quota(&client(&self.auth.node_id, lease_node)?, &self.auth)
    }
    fn send(&self) -> Result<(), String> {
        send_hi(&client(&self.auth.node_id, lease_node)?, &self.auth)
    }
}
fn execute(store: &Path, id: &str, journal: &mut Journal, send: bool) -> Result<(), String> {
    execute_with(store, id, journal, send, || {
        Ok(LiveTransport {
            auth: credentials(&codex_home(), store, id)?,
        })
    })
}
fn execute_with<T: Transport>(
    store: &Path,
    id: &str,
    journal: &mut Journal,
    send: bool,
    connect: impl FnOnce() -> Result<T, String>,
) -> Result<(), String> {
    let time = now();
    let result = (|| {
        let transport = connect()?;
        let quota = transport.quota()?;
        let entry = journal.entry(id.into()).or_default();
        entry.checked_at = Some(time);
        entry.error = None;
        entry.quota = Some(quota.clone());
        entry.status = if exhausted(&quota) {
            "skipped"
        } else {
            "ready"
        }
        .into();
        if entry.enabled {
            entry.next_run_at = Some(next_run(&quota, time, entry.attempted_at));
        }
        if !send || exhausted(&quota) {
            return Ok(());
        }
        // Persist the cooldown before sending, even if the process dies mid-stream.
        entry.attempted_at = Some(time);
        entry.status = "interrupted".into();
        if entry.enabled {
            entry.next_run_at = Some(time + FIVE_HOURS + DELAY);
        }
        save(store, journal)?;
        transport.send()?;
        let entry = journal.get_mut(id).expect("inserted above");
        entry.status = "success".into();
        // The first response can start a new window. Prefer that server clock.
        if let Ok(updated) = transport.quota() {
            if entry.enabled {
                entry.next_run_at = Some(next_run(&updated, now(), entry.attempted_at));
            }
            entry.quota = Some(updated);
            entry.checked_at = Some(now());
        }
        Ok::<(), String>(())
    })();
    if let Err(error) = result {
        let entry = journal.entry(id.into()).or_default();
        entry.status = "error".into();
        entry.error = Some(error);
        // Retry failed quota checks after five minutes; never blindly retry a POST.
        if entry.enabled && entry.next_run_at.is_none_or(|t| t <= time) {
            entry.next_run_at = Some(time + 300);
        }
    }
    save(store, journal)
}

fn due(state: &ProbeState, time: i64) -> bool {
    state.enabled && state.next_run_at.is_none_or(|t| t <= time)
}

pub fn tick(cache: &Path) -> Result<(), String> {
    let Ok(_guard) = LOCK.try_lock() else {
        return Ok(());
    };
    let store = store_dir(cache);
    let mut journal = load(&store)?;
    let metadata = accounts::load_metadata(&store)?;
    journal.retain(|id, _| metadata.accounts.iter().any(|a| a.id == *id));
    let due: Vec<_> = journal
        .iter()
        .filter(|(_, s)| due(s, now()))
        .map(|(id, s)| (id.clone(), s.quota.is_some()))
        .collect();
    for (id, initialized) in due {
        execute(&store, &id, &mut journal, initialized)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn quota(primary: f64, secondary: f64, reset: i64) -> Quota {
        Quota {
            primary: Window {
                window_seconds: Some(FIVE_HOURS),
                remaining_percent: primary,
                reset_at: Some(reset),
            },
            secondary: Some(Window {
                window_seconds: Some(604_800),
                remaining_percent: secondary,
                reset_at: Some(reset + 600_000),
            }),
            allowed: true,
        }
    }
    #[test]
    fn official_quota_uses_reported_percent_and_duration_not_api_cost() {
        let response = json!({"rate_limit":{"allowed":true,
            "primary_window":{"used_percent":12.5,"limit_window_seconds":18000,"reset_at":3600},
            "secondary_window":{"used_percent":30,"limit_window_seconds":86400,"reset_at":86400}}});
        let q = parse_quota(&response).unwrap();
        assert_eq!(q.primary.remaining_percent, 87.5);
        assert_eq!(q.secondary.as_ref().unwrap().window_seconds, Some(86400));
        assert_eq!(q.secondary.as_ref().unwrap().remaining_percent, 70.0);
        let mut missing = response;
        missing["rate_limit"]["primary_window"]["used_percent"] = Value::Null;
        assert!(parse_quota(&missing).is_err());
        let legacy: Window = serde_json::from_value(json!({"remainingPercent":50,"resetAt":3600})).unwrap();
        assert_eq!(legacy.window_seconds, None);
    }

    #[test]
    fn zero_in_either_window_skips_even_with_allowed_true() {
        assert!(exhausted(&quota(0.0, 50.0, 1000)));
        assert!(exhausted(&quota(50.0, 0.0, 1000)));
        assert!(!exhausted(&quota(0.1, 0.1, 1000)));
    }
    #[test]
    fn schedule_uses_reset_plus_one_minute_and_weekly_exhaustion() {
        assert_eq!(next_run(&quota(50.0, 50.0, 3600), 100, None), 3660);
        assert_eq!(next_run(&quota(50.0, 0.0, 3600), 100, None), 603660);
        assert_eq!(next_run(&quota(50.0, 50.0, 10), 100, Some(90)), 18150);
    }
    #[test]
    fn quota_requires_known_five_hour_window() {
        assert!(parse_quota(&json!({})).is_err());
        assert!(parse_quota(&json!({"rate_limit":{"allowed":true,"primary_window":{"used_percent":20,"limit_window_seconds":604800}}})).is_err());
        let q = parse_quota(&json!({"rate_limit":{"allowed":true,"primary_window":{"used_percent":100,"limit_window_seconds":18000,"reset_at":3600}}})).unwrap();
        assert!(exhausted(&q));
    }
    #[test]
    fn stream_needs_completed_event_not_just_http_success() {
        assert!(consume_stream(b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\r\n\r\n".as_slice()).is_ok());
        assert!(consume_stream(b"data: [DONE]\n\n".as_slice()).is_err());
        assert!(consume_stream(b"data: {\"type\":\"response.failed\"}\n\n".as_slice()).is_err());
    }
    #[test]
    fn request_is_fixed_and_has_no_tools() {
        let b = body();
        assert_eq!(b["model"], "gpt-5.6-luna");
        assert_eq!(b["reasoning"]["effort"], "low");
        assert_eq!(b["input"][0]["content"][0]["text"], "hi");
        assert_eq!(b["tools"], json!([]));
    }
    struct FakeTransport<'a> {
        quota: Quota,
        sent: &'a std::cell::Cell<usize>,
        store: &'a Path,
        fail: bool,
    }
    impl Transport for FakeTransport<'_> {
        fn quota(&self) -> Result<Quota, String> {
            Ok(self.quota.clone())
        }
        fn send(&self) -> Result<(), String> {
            let persisted = load(self.store).unwrap();
            assert!(persisted["account"].attempted_at.is_some());
            assert!(!due(&persisted["account"], now()));
            self.sent.set(self.sent.get() + 1);
            if self.fail {
                Err("Timed out".into())
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn exhausted_quota_never_posts_and_failed_post_survives_restart_without_immediate_retry() {
        let store = std::env::temp_dir().join(format!("tokbar-probe-{}", super::super::new_id()));
        let sent = std::cell::Cell::new(0);
        let mut journal = Journal::new();
        journal.insert(
            "account".into(),
            ProbeState {
                enabled: true,
                ..Default::default()
            },
        );
        for q in [
            quota(0.0, 50.0, now() + 1000),
            quota(50.0, 0.0, now() + 1000),
        ] {
            execute_with(&store, "account", &mut journal, true, || {
                Ok(FakeTransport {
                    quota: q,
                    sent: &sent,
                    store: &store,
                    fail: false,
                })
            })
            .unwrap();
            assert_eq!(journal["account"].status, "skipped");
        }
        assert_eq!(sent.get(), 0);
        execute_with(&store, "account", &mut journal, true, || {
            Ok(FakeTransport {
                quota: quota(50.0, 50.0, now() + 1000),
                sent: &sent,
                store: &store,
                fail: true,
            })
        })
        .unwrap();
        assert_eq!(sent.get(), 1);
        let restarted = load(&store).unwrap();
        assert_eq!(restarted["account"].status, "error");
        assert!(!due(&restarted["account"], now() + 300));
        assert!(due(&restarted["account"], now() + FIVE_HOURS + DELAY + 1));
        fs::remove_dir_all(store).unwrap();
    }
    #[test]
    fn disabled_scheduler_and_refresh_only_do_not_send() {
        let store = std::env::temp_dir().join(format!("tokbar-probe-{}", super::super::new_id()));
        let sent = std::cell::Cell::new(0);
        let mut journal = Journal::new();
        execute_with(&store, "account", &mut journal, false, || {
            Ok(FakeTransport {
                quota: quota(50.0, 50.0, now() + 1000),
                sent: &sent,
                store: &store,
                fail: false,
            })
        })
        .unwrap();
        assert_eq!(sent.get(), 0);
        assert!(!due(&journal["account"], now() + FIVE_HOURS));
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn probe_uses_archived_accounts_own_socks_route_and_never_rebinds_desktop() {
        use std::io::Write;
        use std::net::TcpListener;

        let cache = std::env::temp_dir().join(format!("tokbar-probe-{}", super::super::new_id()));
        let store = store_dir(&cache);
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let node_id = format!("{:064x}", listener.local_addr().unwrap().port());
        let metadata = json!({
            "accounts": [
                {"id": "desktop", "name": "A"},
                {"id": "idle", "name": "B", "clashfastNode": {
                    "nodeId": node_id, "nodeName": "test", "nodeSource": "test"
                }}
            ]
        });
        atomic_write(
            &store.join("metadata.json"),
            metadata.to_string().as_bytes(),
        )
        .unwrap();
        atomic_write(
            &accounts::archive_path(&store, "idle"),
            br#"{"tokens":{"account_id":"B","access_token":"fixture"}}"#,
        )
        .unwrap();
        let auth = credentials(&cache.join("home"), &store, "idle").unwrap();
        assert_eq!(auth.account, "B");
        assert_eq!(auth.node_id, node_id);

        let mock = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut hello = [0; 3];
            stream.read_exact(&mut hello).unwrap();
            assert_eq!(hello, [5, 1, 0]);
            stream.write_all(&[5, 0]).unwrap();
            let mut header = [0; 5];
            stream.read_exact(&mut header).unwrap();
            assert_eq!(&header[..4], &[5, 1, 0, 3]);
            let mut domain = vec![0; header[4] as usize];
            stream.read_exact(&mut domain).unwrap();
            assert_eq!(domain, b"probe.invalid");
            let mut port = [0; 2];
            stream.read_exact(&mut port).unwrap();
            assert_eq!(u16::from_be_bytes(port), 80);
            stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut request).unwrap() > 0);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nB")
                .unwrap();
        });
        let response = client(&auth.node_id, |requested| {
            assert_eq!(requested, node_id);
            Ok(u16::from_str_radix(requested, 16).unwrap())
        })
        .unwrap()
        .get("http://probe.invalid/")
        .timeout(Duration::from_secs(4))
        .call()
        .unwrap();
        assert_eq!(response.into_string().unwrap(), "B");
        mock.join().unwrap();
        assert!(client(&auth.node_id, |_| Err("offline".into())).is_err());
        assert!(client("invalid", lease_node).is_err());
        assert!(client("", |_| panic!("unbound account leased a node")).is_ok());
        assert!(!store.join("relay-port").exists());
        fs::remove_dir_all(cache).unwrap();
    }
}
