//! 桌面客户端（Codex / Antigravity）进程生命周期管理：探测运行态、优雅退出与带代理/调试参数重启。

use crate::clashfast::{ProxyRelayManager, ProxyTarget};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 优雅退出等待超时，确保旧进程及其后台子进程完全释放后再切换凭据或拉起新实例。
const QUIT_TIMEOUT: Duration = Duration::from_secs(20);
/// 退出完成后给 macOS LaunchServices 预留的短暂缓冲时间。
const POST_QUIT_SETTLE: Duration = Duration::from_millis(450);

/// 代理绕过列表（环境变量 `NO_PROXY` 格式），保证本机 IPC 与局域网流量直连。
const NO_PROXY_ENV: &str = "localhost,127.0.0.1,::1,*.local,*.localhost";
/// Chromium / Electron `--proxy-bypass-list` 参数格式。
const CHROMIUM_BYPASS_LIST: &str = "<local>;localhost;127.0.0.1;::1;*.local;*.localhost";

/// 启动桌面应用时可选注入的运行参数。
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    /// TokBar 本地固定混合代理端口；`None` 表示不注入代理参数。
    pub proxy_port: Option<u16>,
    /// Electron 远程调试端口（如 Codex 侧边栏注入所需的 9229）；`None` 表示不开启。
    pub debug_port: Option<u16>,
}

/// 解析本机 Codex 桌面应用路径（优先自定义覆盖，其次按 `/Applications/ChatGPT.app`、`Codex.app` 查找）。
#[cfg(target_os = "macos")]
pub fn resolve_codex_app(override_path: &str) -> Option<PathBuf> {
    let trimmed = override_path.trim();
    if !trimmed.is_empty() {
        let path = PathBuf::from(trimmed);
        return path.exists().then_some(path);
    }
    let mut candidates = vec![
        PathBuf::from("/Applications/ChatGPT.app"),
        PathBuf::from("/Applications/Codex.app"),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Applications/ChatGPT.app"));
        candidates.push(home.join("Applications/Codex.app"));
    }
    candidates.into_iter().find(|path| path.exists())
}

/// 非 macOS 平台的 Codex 路径占位解析。
#[cfg(not(target_os = "macos"))]
pub fn resolve_codex_app(override_path: &str) -> Option<PathBuf> {
    let trimmed = override_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    path.exists().then_some(path)
}

/// 解析本机 Antigravity 桌面应用路径（`/Applications/Antigravity.app` 或 `~/Applications/Antigravity.app`）。
#[cfg(target_os = "macos")]
pub fn resolve_antigravity_app() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from("/Applications/Antigravity.app")];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Applications/Antigravity.app"));
    }
    candidates.into_iter().find(|path| path.exists())
}

/// 非 macOS 平台的 Antigravity 路径占位解析。
#[cfg(not(target_os = "macos"))]
pub fn resolve_antigravity_app() -> Option<PathBuf> {
    None
}

/// 提取 macOS `.app` 包的显示名用于 AppleScript 控制。
#[cfg(target_os = "macos")]
fn app_display_name(app_path: &Path) -> String {
    app_path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string()
}

/// 检查 macOS 应用主进程或其关键后台子进程（排除 crashpad 守护进程）是否仍在运行。
#[cfg(target_os = "macos")]
pub fn is_app_running(app_path: &Path) -> Result<bool, String> {
    let name = app_display_name(app_path);
    if !name.is_empty() {
        let script = format!(r#"application "{}" is running"#, name.replace('"', "\\\""));
        let output = std::process::Command::new("osascript")
            .arg("-e")
            .arg(script)
            .output()
            .map_err(|error| format!("检查 {} 运行状态失败: {error}", app_path.display()))?;
        if output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .trim()
                .eq_ignore_ascii_case("true")
        {
            return Ok(true);
        }
    }

    // 主窗口退出后，Codex 的 app-server 或 Antigravity 的 language_server 可能仍滞留数秒，必须一并确认退出。
    has_live_bundle_processes(app_path)
}

/// 扫描进程列表，检查是否仍有隶属于目标 `.app` 包的活动进程（忽略 crashpad 报告进程）。
#[cfg(target_os = "macos")]
fn has_live_bundle_processes(app_path: &Path) -> Result<bool, String> {
    let prefix = format!(
        "{}/Contents/",
        app_path.to_string_lossy().trim_end_matches('/')
    );
    let output = std::process::Command::new("ps")
        .args(["-axo", "args="])
        .output()
        .map_err(|error| format!("检查应用子进程失败: {error}"))?;
    if !output.status.success() {
        return Err("无法确认旧客户端子进程已退出，已中止切换".into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let running = stdout.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.contains(&prefix) && !trimmed.contains("crashpad_handler")
    });
    Ok(running)
}

/// 优雅退出目标 macOS 应用并等待主进程及核心子进程全部退出。
///
/// 返回 `Ok(true)` 表示原本处于运行状态且已退出，`Ok(false)` 表示原本未运行。
#[cfg(target_os = "macos")]
pub fn quit_app_if_running(app_path: &Path) -> Result<bool, String> {
    if !is_app_running(app_path)? {
        return Ok(false);
    }
    let name = app_display_name(app_path);
    if !name.is_empty() {
        let script = format!(
            r#"tell application "{}" to quit"#,
            name.replace('"', "\\\"")
        );
        let _ = std::process::Command::new("osascript")
            .arg("-e")
            .arg(script)
            .status();
    }

    let deadline = Instant::now() + QUIT_TIMEOUT;
    while Instant::now() < deadline {
        if !is_app_running(app_path)? {
            std::thread::sleep(POST_QUIT_SETTLE);
            if !is_app_running(app_path)? {
                return Ok(true);
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    Err(format!(
        "{} 在 {} 秒内未完成退出，请手动关闭后重试",
        if name.is_empty() {
            app_path.display().to_string()
        } else {
            name
        },
        QUIT_TIMEOUT.as_secs()
    ))
}

/// 非 macOS 平台退出占位。
#[cfg(not(target_os = "macos"))]
pub fn quit_app_if_running(_app_path: &Path) -> Result<bool, String> {
    Ok(false)
}

/// 通过 macOS `open -n` 启动应用，并按需注入代理环境变量与 Electron 启动参数。
#[cfg(target_os = "macos")]
pub fn launch_app(app_path: &Path, options: &LaunchOptions) -> Result<(), String> {
    let mut cmd = std::process::Command::new("open");
    cmd.arg("-n");

    // 按需注入代理环境变量，覆盖 Electron、language_server、codex app-server 等所有子进程。
    if let Some(port) = options.proxy_port {
        let http_proxy = format!("http://127.0.0.1:{port}");
        let socks_proxy = format!("socks5h://127.0.0.1:{port}");
        for pair in [
            format!("HTTP_PROXY={http_proxy}"),
            format!("HTTPS_PROXY={http_proxy}"),
            format!("ALL_PROXY={socks_proxy}"),
            format!("http_proxy={http_proxy}"),
            format!("https_proxy={http_proxy}"),
            format!("all_proxy={socks_proxy}"),
            format!("NO_PROXY={NO_PROXY_ENV}"),
            format!("no_proxy={NO_PROXY_ENV}"),
        ] {
            cmd.arg("--env").arg(pair);
        }
    }

    cmd.arg(app_path);

    let mut args = Vec::new();
    if let Some(port) = options.proxy_port {
        args.push(format!("--proxy-server=http://127.0.0.1:{port}"));
        args.push(format!("--proxy-bypass-list={CHROMIUM_BYPASS_LIST}"));
    }
    if let Some(debug_port) = options.debug_port {
        args.push(format!("--remote-debugging-port={debug_port}"));
        args.push(format!(
            "--remote-allow-origins=http://127.0.0.1:{debug_port}"
        ));
    }
    if !args.is_empty() {
        cmd.arg("--args");
        cmd.args(args);
    }

    let status = cmd
        .status()
        .map_err(|error| format!("启动 {} 失败: {error}", app_path.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "启动 {} 失败（退出码 {:?}）",
            app_path.display(),
            status.code()
        ))
    }
}

/// 非 macOS 平台启动占位。
#[cfg(not(target_os = "macos"))]
pub fn launch_app(_app_path: &Path, _options: &LaunchOptions) -> Result<(), String> {
    Ok(())
}

/// 切换或添加账号总是启动客户端。编辑当前账号时仅重启原本运行中的客户端。
#[derive(Clone, Copy)]
pub(crate) enum Restart {
    Always,
    IfRunning,
}

pub(crate) struct ClientSwitch<'a> {
    pub manager: &'a ProxyRelayManager,
    pub target: ProxyTarget,
    pub bundle: Option<PathBuf>,
    pub debug_port: Option<u16>,
}

impl ClientSwitch<'_> {
    /// 调用方持有本应用的切换锁。预检期间旧进程仍使用旧节点，退出失败不得改动登录或代理。
    pub fn run<T>(
        &self,
        node_id: &str,
        restart: Restart,
        change: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.run_with(node_id, restart, change, quit_app_if_running, launch_app)
    }

    pub(crate) fn run_with<T>(
        &self,
        node_id: &str,
        restart: Restart,
        change: impl FnOnce() -> Result<T, String>,
        quit: impl FnOnce(&Path) -> Result<bool, String>,
        launch: impl FnOnce(&Path, &LaunchOptions) -> Result<(), String>,
    ) -> Result<T, String> {
        self.manager.preflight(node_id)?;
        let Some(bundle) = self.bundle.as_deref() else {
            if self.target == ProxyTarget::Antigravity
                || !node_id.is_empty()
                || self.manager.active_local_port(self.target).is_some()
            {
                return Err("找不到桌面客户端，无法安全切换代理，请检查应用路径".into());
            }
            // 保留无桌面端、未绑定代理的 Codex CLI 用法。
            return change();
        };
        let was_running = quit(bundle)?;
        // 直到主进程和后台子进程全部退出，才向内核申请目标节点的端口。
        let prepared = self.manager.prepare(self.target, node_id)?;
        let result = change()?;
        let proxy_port = prepared.commit();
        if was_running || matches!(restart, Restart::Always) {
            launch(bundle, &LaunchOptions { proxy_port, debug_port: self.debug_port })
                .map_err(|e| format!("账号或配置已保存，但客户端启动失败。请检查应用路径，绑定节点的账号请从本面板重启。{e}"))?;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(
                std::env::temp_dir()
                    .join(format!("tokbar-switch-{}", crate::switch_util::new_id())),
            )
        }

        fn manager(&self) -> ProxyRelayManager {
            ProxyRelayManager::with_binder(&self.0, |node, _| {
                u16::from_str_radix(node, 16).map_err(|_| "节点不可用".to_string())
            })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn client(manager: &ProxyRelayManager, target: ProxyTarget) -> ClientSwitch<'_> {
        ClientSwitch {
            manager,
            target,
            bundle: Some("mock.app".into()),
            debug_port: Some(9229),
        }
    }

    // 每个模拟上游只返回自己的标记。验证实际 TCP 连接的去向，不依赖管理器内部状态。
    fn upstream(marker: u8) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut hello = [0];
            stream.read_exact(&mut hello).unwrap();
            assert_eq!(hello, [5]);
            stream.write_all(&[marker]).unwrap();
        });
        format!("{port:064x}")
    }

    fn request(port: u16) -> u8 {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(&[5]).unwrap();
        let mut response = [0];
        stream.read_exact(&mut response).unwrap();
        response[0]
    }

    #[test]
    fn old_client_keeps_its_route_until_exit_then_new_client_uses_new_route() {
        let fixture = Fixture::new();
        let manager = fixture.manager();
        for target in [ProxyTarget::Codex, ProxyTarget::Antigravity] {
            let port = manager
                .prepare(target, &upstream(b'A'))
                .unwrap()
                .commit()
                .unwrap();
            let phase = Cell::new("running");
            client(&manager, target)
                .run_with(
                    &upstream(b'B'),
                    Restart::Always,
                    || {
                        assert_eq!(phase.get(), "closed");
                        phase.set("credentials saved");
                        Ok(())
                    },
                    |_| {
                        assert_eq!(phase.get(), "running");
                        assert_eq!(request(port), b'A');
                        phase.set("closed");
                        Ok(true)
                    },
                    |_, options| {
                        assert_eq!(phase.get(), "credentials saved");
                        assert_eq!(options.proxy_port, Some(port));
                        assert_eq!(options.debug_port, Some(9229));
                        assert_eq!(request(port), b'B');
                        phase.set("launch requested");
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(phase.get(), "launch requested");
        }
    }

    #[test]
    fn offline_node_quit_timeout_and_failed_write_keep_old_route() {
        let fixture = Fixture::new();
        let manager = fixture.manager();
        let target = ProxyTarget::Codex;
        let client = client(&manager, target);
        let port = manager
            .prepare(target, &upstream(b'A'))
            .unwrap()
            .commit()
            .unwrap();
        let offline = client.run_with::<()>(
            &"f".repeat(64),
            Restart::Always,
            || panic!("must not write"),
            |_| Ok(false),
            |_, _| panic!("must not launch"),
        );
        assert!(offline.is_err());
        let timeout = client.run_with::<()>(
            &"f".repeat(64),
            Restart::Always,
            || panic!("must not write"),
            |_| Err("timeout".into()),
            |_, _| panic!("must not launch"),
        );
        assert_eq!(timeout.unwrap_err(), "timeout");
        let failed = client.run_with::<()>(
            &format!("{:064x}", 20002),
            Restart::IfRunning,
            || Err("duplicate".into()),
            |_| Ok(true),
            |_, _| panic!("must not start with target proxy"),
        );
        assert!(failed.is_err());
        assert_eq!(request(port), b'A');
    }

    #[test]
    fn launch_failure_reports_committed_change_and_keeps_matching_proxy() {
        let fixture = Fixture::new();
        let manager = fixture.manager();
        let target = ProxyTarget::Antigravity;
        let saved = Cell::new(false);
        let err = client(&manager, target)
            .run_with(
                &upstream(b'B'),
                Restart::Always,
                || {
                    saved.set(true);
                    Ok(())
                },
                |_| Ok(false),
                |_, _| Err("open failed".into()),
            )
            .unwrap_err();
        assert!(saved.get());
        assert!(err.contains("已保存") && err.contains("启动失败"));
        assert_eq!(request(manager.active_local_port(target).unwrap()), b'B');
    }
}
