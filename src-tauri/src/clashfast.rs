//! ClashFast 本地内核 IPC 接入（复用 clashfastplugin v3 协议）与固定本地代理端口中转。
//!
//! 职责划分：
//! 1. 通过本机 Unix Socket 发现运行中的 ClashFast 内核，调用 `/wayline/nodesV3` 读取完整节点目录；
//! 2. 调用 `/wayline/bindV3` 按 `global` 模式为指定节点申请动态本机 SOCKS5 端口；
//! 3. 为 Codex / Antigravity 各自维护一个本地固定端口的混合代理中转（同时支持 HTTP CONNECT 与 SOCKS5），
//!    后台每 30 秒续租心跳，动态端口变化时透明切换上游；节点掉线或内核离线时保持 fail-closed 拒连防泄漏。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::switch_util::{atomic_write_private, is_valid_node_digest};

/// ClashFast 内核每次分页读取的上限（256 * 128 = 32768 节点）。
const MAX_NODE_PAGES: u32 = 256;
/// 单个节点分页响应允许的最大字节数（512 KiB）。
const MAX_CATALOG_BYTES: usize = 512 * 1024;
/// 绑定响应允许的最大字节数（4 KiB）。
const MAX_BIND_BYTES: usize = 4 * 1024;
/// HTTP/IPC 读写超时时间，防止阻塞 UI 或后台心跳。
const IPC_TIMEOUT: Duration = Duration::from_secs(2);
/// 中转连接上游握手超时时间。
const RELAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// ClashFast 租约心跳续租周期（内核 TTL 为 2 分钟，30 秒续租留足余量）。
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// ClashFast 协议保留端口，禁止作为绑定端口返回。
const RESERVED_PORT_A: u16 = 18643;
const RESERVED_PORT_B: u16 = 18644;

/// 代理中转的目标应用枚举，确保 Codex 与 Antigravity 各自拥有独立本地端口，互不干扰。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProxyTarget {
    Codex,
    Antigravity,
}

/// ClashFast 节点目录中的单个节点（对应 `/wayline/nodesV3` 节点结构）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClashFastNode {
    /// 64 位十六进制不透明节点 ID。
    pub id: String,
    /// 节点展示名。
    pub name: String,
    /// 来源标签（如“当前配置”或动态订阅名称）。
    pub source: String,
}

/// 返回给前端的 ClashFast 节点目录快照。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClashFastCatalog {
    /// 内核是否就绪。
    pub ready: bool,
    /// 目录修订摘要；不可用时为空字符串。
    pub revision: String,
    /// 所有可用节点列表（含静态节点与动态订阅节点）。
    pub nodes: Vec<ClashFastNode>,
    /// 错误信息；正常时为空字符串。
    pub error: String,
}

/// ClashFast `/wayline/nodesV3` 原始返回体结构体（严格反序列化，禁止裸 JSON 取值）。
#[derive(Debug, Deserialize)]
struct NodesV3Response {
    version: u8,
    ready: bool,
    revision: String,
    more: bool,
    nodes: Vec<ClashFastNode>,
}

/// ClashFast `/wayline/bindV3` 请求体结构体。
#[derive(Debug, Serialize)]
struct BindV3Request<'a> {
    mode: &'a str,
    id: &'a str,
}

/// ClashFast `/wayline/bindV3` 原始返回体结构体。
#[derive(Debug, Deserialize)]
struct BindV3Response {
    version: u8,
    ready: bool,
    port: Option<u16>,
}

/// 旧客户端退出后才申请租约。此时还未改变中转上游，写入凭据成功后才提交。
pub(crate) struct PreparedBinding<'a> {
    manager: &'a ProxyRelayManager,
    target: ProxyTarget,
    node: Option<Arc<str>>,
    upstream: u16,
}

impl PreparedBinding<'_> {
    pub(crate) fn commit(self) -> Option<u16> {
        let mut slots = self.manager.slots.lock().unwrap_or_else(|e| e.into_inner());
        // 非空绑定在 prepare 时已经创建槽位，槽位在整个进程生命周期内不删除。
        let slot = slots.get_mut(&self.target)?;
        slot.desired = self.node;
        slot.upstream_port.store(self.upstream, Ordering::Release);
        slot.desired.as_ref().map(|_| slot.local_port)
    }
}

/// 单个应用的本地固定端口中转槽位。
struct RelaySlot {
    /// 本地固定监听端口（一旦绑定成功，整个 TokBar 生命周期内保持不变）。
    local_port: u16,
    /// 当前生效的 ClashFast `bindV3` 上游 SOCKS5 端口；0 表示断开/拒连（fail-closed）。
    upstream_port: Arc<AtomicU16>,
    /// 期望保持的节点绑定；`None` 表示当前账号不指定节点。
    desired: Option<Arc<str>>,
}

/// ClashFast 节点中转管理器，由 `AppState` 持有并供 Codex / Antigravity 复用。
pub struct ProxyRelayManager {
    slots: Mutex<HashMap<ProxyTarget, RelaySlot>>,
    cache_dir: PathBuf,
    check_node: fn(&str) -> Result<(), String>,
    bind: fn(&str, &str) -> Result<u16, String>,
}

impl ProxyRelayManager {
    pub fn new(cache_dir: &Path) -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            cache_dir: cache_dir.to_owned(),
            check_node: |id| {
                if fetch_nodes_v3()?.nodes.iter().any(|node| node.id == id) {
                    Ok(())
                } else {
                    Err("所选 ClashFast 节点已不可用，请刷新节点列表".into())
                }
            },
            bind: bind_node_v3,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_binder(
        cache_dir: &Path,
        bind: fn(&str, &str) -> Result<u16, String>,
    ) -> Self {
        Self {
            check_node: |_| Ok(()),
            bind,
            ..Self::new(cache_dir)
        }
    }

    /// 拉取 ClashFast 运行中内核的全部可用节点目录。
    pub fn list_nodes(&self) -> ClashFastCatalog {
        match fetch_nodes_v3() {
            Ok(catalog) => catalog,
            Err(error) => ClashFastCatalog {
                ready: false,
                revision: String::new(),
                nodes: Vec::new(),
                error,
            },
        }
    }

    /// 退出前只能读取节点目录，禁止提前调用 bindV3 或更改正在服务旧进程的端口。
    pub(crate) fn preflight(&self, node_id: &str) -> Result<(), String> {
        if node_id.is_empty() {
            return Ok(());
        }
        if !is_valid_node_digest(node_id) {
            return Err("ClashFast 节点标识无效，请重新选择节点".into());
        }
        (self.check_node)(node_id)
    }

    pub(crate) fn prepare(
        &self,
        target: ProxyTarget,
        node_id: &str,
    ) -> Result<PreparedBinding<'_>, String> {
        let node_id = node_id.trim();
        let mut prepared = PreparedBinding {
            manager: self,
            target,
            node: None,
            upstream: 0,
        };
        if !node_id.is_empty() {
            if !is_valid_node_digest(node_id) {
                return Err("ClashFast 节点标识无效，请重新选择节点".into());
            }
            prepared.upstream = (self.bind)(node_id, "global")?;
            self.ensure_port(target)?;
            prepared.node = Some(Arc::from(node_id));
        }
        Ok(prepared)
    }

    pub fn active_local_port(&self, target: ProxyTarget) -> Option<u16> {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let slot = slots.get(&target)?;
        slot.desired.as_ref().map(|_| slot.local_port)
    }

    /// 只能在对应应用的切换锁内调用。内核暂不可用时保留期望节点，拒连直到续租成功。
    pub(crate) fn restore_saved(&self, target: ProxyTarget, node_id: &str) -> Result<(), String> {
        let node_id = node_id.trim();
        if node_id.is_empty() {
            self.prepare(target, "")?.commit();
            return Ok(());
        }
        self.ensure_port(target)?;
        if !is_valid_node_digest(node_id) {
            return Err("ClashFast 节点标识无效，请重新选择节点".into());
        }
        let upstream = (self.bind)(node_id, "global").unwrap_or(0);
        PreparedBinding {
            manager: self,
            target,
            node: Some(Arc::from(node_id)),
            upstream,
        }
        .commit();
        Ok(())
    }

    pub fn renew_all(&self) {
        let targets: Vec<_> = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|(target, slot)| Some((*target, slot.desired.clone()?)))
            .collect();
        for (target, desired) in targets {
            let next_port = (self.bind)(&desired, "global").unwrap_or(0);
            self.finish_renewal(target, &desired, next_port);
        }
    }

    fn finish_renewal(&self, target: ProxyTarget, desired: &Arc<str>, port: u16) {
        let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = slots.get(&target) {
            // 同一节点重新激活也属于新租约。检查与写入共用锁，不能被迟到的旧心跳覆盖。
            if slot
                .desired
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, desired))
            {
                slot.upstream_port.store(port, Ordering::Release);
            }
        }
    }

    /// 客户端的启动参数在 TokBar 重启后仍指向原端口，禁止静默改用随机端口。
    fn ensure_port(&self, target: ProxyTarget) -> Result<(), String> {
        let mut slots = self.slots.lock().map_err(|_| "ClashFast 中转锁不可用")?;
        if let std::collections::hash_map::Entry::Vacant(entry) = slots.entry(target) {
            let dir = match target {
                ProxyTarget::Codex => "codex-switch",
                ProxyTarget::Antigravity => "antigravity-switch",
            };
            let listener = bind_local_port(&self.cache_dir.join(dir).join("relay-port"))?;
            let local_port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let upstream_port = Arc::new(AtomicU16::new(0));
            spawn_relay_listener(listener, Arc::clone(&upstream_port))?;
            entry.insert(RelaySlot {
                local_port,
                upstream_port,
                desired: None,
            });
        }
        Ok(())
    }
}

fn bind_local_port(path: &Path) -> Result<TcpListener, String> {
    let port = match std::fs::read_to_string(path) {
        Ok(value) => value
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p >= 1024)
            .ok_or_else(|| format!("代理端口记录无效，请检查 {}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(format!("读取代理端口失败: {e}")),
    };
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("无法监听本地代理端口 {port}，请释放端口并重启 TokBar 后重试: {e}"))?;
    if port == 0 {
        let assigned = listener.local_addr().map_err(|e| e.to_string())?.port();
        atomic_write_private(path, assigned.to_string().as_bytes())
            .map_err(|e| format!("保存代理端口失败: {e}"))?;
    }
    Ok(listener)
}

/// 后台 accept 循环：接收应用发起的 HTTP/SOCKS5 代理连接并分发到独立处理线程。
fn spawn_relay_listener(
    listener: TcpListener,
    upstream_port: Arc<AtomicU16>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("clashfast-relay".to_string())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else {
                    continue;
                };
                let upstream = upstream_port.load(Ordering::Acquire);
                if upstream == 0 {
                    // Fail-closed：上游节点未就绪或掉线时直接断开，绝不回落直连。
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                std::thread::spawn(move || {
                    let _ = handle_relay_connection(stream, upstream);
                });
            }
        })
        .map(|_| ())
        .map_err(|e| format!("启动代理监听线程失败: {e}"))
}

/// 处理单条本地中转连接：自动识别首字节，SOCKS5 直通透传，HTTP/HTTPS CONNECT 转为 SOCKS5 上游拨号。
fn handle_relay_connection(mut client: TcpStream, upstream_port: u16) -> std::io::Result<()> {
    let _ = client.set_nodelay(true);
    let _ = client.set_read_timeout(Some(RELAY_HANDSHAKE_TIMEOUT));
    let _ = client.set_write_timeout(Some(RELAY_HANDSHAKE_TIMEOUT));

    let mut first = [0u8; 1];
    client.read_exact(&mut first)?;

    if first[0] == 0x05 {
        // SOCKS5 客户端（如 ALL_PROXY=socks5h://...）：直接转发给 ClashFast bindV3 的 SOCKS5 端口。
        let mut upstream = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], upstream_port)),
            RELAY_HANDSHAKE_TIMEOUT,
        )?;
        let _ = upstream.set_nodelay(true);
        upstream.write_all(&first)?;
        let _ = client.set_read_timeout(None);
        let _ = client.set_write_timeout(None);
        return splice_streams(client, upstream);
    }

    // HTTP / HTTPS CONNECT 代理协议（兼容 Electron、grpc-go、Node、Rust reqwest 等）。
    handle_http_proxy(client, first[0], upstream_port)
}

/// 处理 HTTP 代理请求（含 HTTPS `CONNECT` 隧道与明文 HTTP 代理转发），上游统一走 ClashFast SOCKS5。
fn handle_http_proxy(
    mut client: TcpStream,
    first_byte: u8,
    upstream_port: u16,
) -> std::io::Result<()> {
    let mut header_buf = vec![first_byte];
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = find_header_end(&header_buf) {
            break pos;
        }
        if header_buf.len() >= 16 * 1024 {
            let _ = client.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\n\r\n");
            return Ok(());
        }
        let n = client.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        header_buf.extend_from_slice(&chunk[..n]);
    };

    let head = std::str::from_utf8(&header_buf[..header_end])
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid http header"))?;
    let leftover = &header_buf[header_end + 4..];

    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or("HTTP/1.1");

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_authority(target, 443) else {
            let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            return Ok(());
        };
        let mut upstream = match socks5_connect(upstream_port, &host, port) {
            Ok(stream) => stream,
            Err(_) => {
                let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                return Ok(());
            }
        };
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        if !leftover.is_empty() {
            upstream.write_all(leftover)?;
        }
        let _ = client.set_read_timeout(None);
        let _ = client.set_write_timeout(None);
        let _ = upstream.set_read_timeout(None);
        let _ = upstream.set_write_timeout(None);
        return splice_streams(client, upstream);
    }

    // 普通明文 HTTP 代理请求：将绝对 URL 还原为相对路径并剔除 Proxy-* 头后转发。
    let Some((host, port, origin_path)) = parse_http_proxy_url(target) else {
        let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        return Ok(());
    };
    let mut upstream = match socks5_connect(upstream_port, &host, port) {
        Ok(stream) => stream,
        Err(_) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
            return Ok(());
        }
    };
    let mut rebuilt = format!("{method} {origin_path} {version}\r\n");
    let mut has_host = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:") || lower.starts_with("proxy-authorization:") {
            continue;
        }
        if lower.starts_with("host:") {
            has_host = true;
        }
        rebuilt.push_str(line);
        rebuilt.push_str("\r\n");
    }
    if !has_host {
        rebuilt.push_str(&format!("Host: {host}:{port}\r\n"));
    }
    rebuilt.push_str("\r\n");
    upstream.write_all(rebuilt.as_bytes())?;
    if !leftover.is_empty() {
        upstream.write_all(leftover)?;
    }
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);
    let _ = upstream.set_read_timeout(None);
    let _ = upstream.set_write_timeout(None);
    splice_streams(client, upstream)
}

/// 向 ClashFast 的本地 SOCKS5 端口发起无认证 CONNECT 握手（域名走 ATYP=0x03，由 ClashFast 远端解析）。
fn socks5_connect(upstream_port: u16, host: &str, port: u16) -> std::io::Result<TcpStream> {
    let mut stream = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], upstream_port)),
        RELAY_HANDSHAKE_TIMEOUT,
    )?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(RELAY_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RELAY_HANDSHAKE_TIMEOUT));

    // 1. 认证协商：VER=5, NMETHODS=1, NO AUTH(0x00)
    stream.write_all(&[0x05, 0x01, 0x00])?;
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting)?;
    if greeting != [0x05, 0x00] {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "socks5 auth rejected",
        ));
    }

    // 2. CONNECT 请求：优先识别 IP 字面量，其余按域名（ATYP=0x03）发送。
    let mut req = Vec::with_capacity(10 + host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(ip) = host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else {
        let host_bytes = host.as_bytes();
        if host_bytes.is_empty() || host_bytes.len() > 255 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid host length",
            ));
        }
        req.push(0x03);
        req.push(host_bytes.len() as u8);
        req.extend_from_slice(host_bytes);
    }
    req.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&req)?;

    // 3. 读取响应头及绑定地址（必须消费完整，否则会污染后续业务字节流）。
    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply)?;
    if reply[0] != 0x05 || reply[1] != 0x00 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            format!("socks5 connect failed with code {}", reply[1]),
        ));
    }
    match reply[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip)?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len)?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut skip)?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip)?;
        }
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unknown socks5 atyp",
            ));
        }
    }
    Ok(stream)
}

/// 双向透传两条 TCP 流，任一方向结束后关闭对应半连接，避免线程泄漏。
fn splice_streams(mut client: TcpStream, mut upstream: TcpStream) -> std::io::Result<()> {
    let mut client_rx = client.try_clone()?;
    let mut upstream_tx = upstream.try_clone()?;
    let forward = std::thread::spawn(move || {
        let _ = std::io::copy(&mut client_rx, &mut upstream_tx);
        let _ = upstream_tx.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = forward.join();
    Ok(())
}

/// 查找 HTTP 请求头结束标志 `\r\n\r\n` 的起始偏移。
fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

/// 解析 `host:port` 或 `[ipv6]:port` 形式的 authority。
fn parse_authority(raw: &str, default_port: u16) -> Option<(String, u16)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = if let Some(port_str) = after.strip_prefix(':') {
            port_str.parse::<u16>().ok()?
        } else if after.is_empty() {
            default_port
        } else {
            return None;
        };
        return (!host.is_empty() && port > 0).then(|| (host.to_string(), port));
    }
    match raw.rsplit_once(':') {
        Some((host, port_str)) if !host.contains(':') => {
            let port = port_str.parse::<u16>().ok()?;
            (!host.is_empty() && port > 0).then(|| (host.to_string(), port))
        }
        _ => Some((raw.to_string(), default_port)),
    }
}

/// 解析明文 HTTP 代理请求中的绝对 URL，返回 `(host, port, origin_form_path)`。
fn parse_http_proxy_url(raw: &str) -> Option<(String, u16, String)> {
    let rest = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("HTTP://"))?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (host, port) = parse_authority(authority, 80)?;
    Some((host, port, path.to_string()))
}

// --- ClashFast Unix Socket IPC 协议通信 -----------------------------------

/// 通过本机 IPC 分页读取 ClashFast 全部可代理节点（含静态与动态订阅节点）。
fn fetch_nodes_v3() -> Result<ClashFastCatalog, String> {
    let mut nodes = Vec::new();
    let mut seen = HashSet::new();
    let mut revision = String::new();

    for page in 0..MAX_NODE_PAGES {
        let path = format!("/wayline/nodesV3?page={page}");
        let body = ipc_request("GET", &path, None, MAX_CATALOG_BYTES)?;
        let parsed: NodesV3Response = serde_json::from_slice(&body)
            .map_err(|_| "ClashFast 节点列表响应格式无效".to_string())?;
        if parsed.version != 3 || !parsed.ready || !is_valid_node_digest(&parsed.revision) {
            return Err("ClashFast 内核尚未就绪".to_string());
        }
        if page > 0 && parsed.revision != revision {
            return Err("ClashFast 节点列表正在更新，请重试".to_string());
        }
        revision = parsed.revision;
        for node in parsed.nodes {
            if !is_valid_node_digest(&node.id) || !seen.insert(node.id.clone()) {
                continue;
            }
            nodes.push(node);
        }
        if !parsed.more {
            return Ok(ClashFastCatalog {
                ready: true,
                revision,
                nodes,
                error: String::new(),
            });
        }
    }
    Err("ClashFast 节点分页超出上限".to_string())
}

/// 为单次后台请求申请独立 SOCKS5 端口，不读取或更改桌面端的中转。
pub(crate) fn lease_node(node_id: &str) -> Result<u16, String> {
    if !is_valid_node_digest(node_id) {
        return Err("ClashFast 节点标识无效，请重新选择节点".into());
    }
    bind_node_v3(node_id, "global")
}

/// 调用 ClashFast `/wayline/bindV3` 为指定节点申请或续租本机 SOCKS5 端口。
fn bind_node_v3(node_id: &str, mode: &str) -> Result<u16, String> {
    let payload = serde_json::to_vec(&BindV3Request { mode, id: node_id })
        .map_err(|error| format!("序列化 ClashFast 绑定请求失败: {error}"))?;
    let body = ipc_request("POST", "/wayline/bindV3", Some(&payload), MAX_BIND_BYTES)?;
    let parsed: BindV3Response =
        serde_json::from_slice(&body).map_err(|_| "ClashFast 绑定响应格式无效".to_string())?;
    if parsed.version != 3 || !parsed.ready {
        return Err("所选 ClashFast 节点当前不可用，请刷新节点列表".to_string());
    }
    let Some(port) = parsed.port else {
        return Err("ClashFast 未返回可用代理端口".to_string());
    };
    if port < 1024 || port == RESERVED_PORT_A || port == RESERVED_PORT_B {
        return Err("ClashFast 返回了无效端口".to_string());
    }
    Ok(port)
}

/// 通过本机 Unix Socket 发送单个 HTTP/1.1 请求并读取完整 JSON 正文（兼容 Content-Length 与 chunked）。
#[cfg(unix)]
fn ipc_request(
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut stream = connect_clashfast_socket()?;
    let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_TIMEOUT));

    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if let Some(payload) = body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n\r\n", payload.len()));
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.write_all(payload))
            .map_err(|error| format!("发送 ClashFast 请求失败: {error}"))?;
    } else {
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .map_err(|error| format!("发送 ClashFast 请求失败: {error}"))?;
    }

    read_http_json_body(stream, max_bytes)
}

/// 非 Unix 平台暂不支持 Unix Socket 发现，返回明确提示以保持跨平台编译通过。
#[cfg(not(unix))]
fn ipc_request(
    _method: &str,
    _path: &str,
    _body: Option<&[u8]>,
    _max_bytes: usize,
) -> Result<Vec<u8>, String> {
    Err("当前平台暂不支持直连 ClashFast 本地 IPC".to_string())
}

/// 发现并连接当前用户的 ClashFast 内核 Unix Socket，严格校验证书/目录与对端 UID（与 clashfast-host 一致）。
#[cfg(unix)]
fn connect_clashfast_socket() -> Result<std::os::unix::net::UnixStream, String> {
    let uid = current_euid();
    let candidates = [
        (std::env::temp_dir().join("wv-mihomo.sock"), false),
        (
            std::path::PathBuf::from(format!("/var/run/wv-service/users/{uid}/wv-mihomo.sock")),
            true,
        ),
    ];

    let mut active: Option<std::os::unix::net::UnixStream> = None;
    for (path, is_service) in candidates {
        let Some(stream) = try_dial_unix(&path, uid, is_service)? else {
            continue;
        };
        if active.is_some() {
            // 与 clashfast-host 保持一致：内核切换过渡期若双端点并存，等待归属明确后再连接。
            return Err("ClashFast 内核正在切换中，请稍后重试".to_string());
        }
        active = Some(stream);
    }

    active.ok_or_else(|| "无法连接 ClashFast，请确认 ClashFast 已启动".to_string())
}

/// 校验单个 Unix Socket 的目录权限、文件属主与对端进程 UID 后建立连接。
#[cfg(unix)]
fn try_dial_unix(
    path: &std::path::Path,
    uid: u32,
    is_service: bool,
) -> Result<Option<std::os::unix::net::UnixStream>, String> {
    use std::io::ErrorKind;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixStream;

    let socket_meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("检查 ClashFast 套接字失败: {error}")),
    };
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let dir_meta = std::fs::symlink_metadata(parent)
        .map_err(|error| format!("检查 ClashFast 套接字目录失败: {error}"))?;

    let dir_perm_ok =
        dir_meta.is_dir() && (dir_meta.permissions().mode() & 0o077) == 0 && dir_meta.uid() == uid;
    let sock_perm_ok = socket_meta.file_type().is_socket()
        && socket_meta.uid() == uid
        && (!is_service || (socket_meta.permissions().mode() & 0o077) == 0);
    if !dir_perm_ok || !sock_perm_ok {
        return Err("ClashFast 本地套接字权限校验未通过".to_string());
    }

    let stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::NotFound
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(format!("连接 ClashFast 套接字失败: {error}")),
    };

    if !verify_peer_uid(&stream, uid, is_service) {
        return Err("ClashFast 对端进程身份校验未通过".to_string());
    }
    Ok(Some(stream))
}

/// 获取当前进程有效 UID（macOS / Unix 标准 libc 调用）。
#[cfg(unix)]
fn current_euid() -> u32 {
    extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

/// macOS 通过 `getpeereid` 校验 Unix Socket 对端 UID（sidecar 必须为当前用户，service 必须为 root）。
#[cfg(target_os = "macos")]
fn verify_peer_uid(stream: &std::os::unix::net::UnixStream, uid: u32, is_service: bool) -> bool {
    use std::os::unix::io::AsRawFd;

    extern "C" {
        fn getpeereid(fd: i32, euid: *mut u32, egid: *mut u32) -> i32;
    }
    let mut peer_uid: u32 = u32::MAX;
    let mut peer_gid: u32 = u32::MAX;
    let rc = unsafe { getpeereid(stream.as_raw_fd(), &mut peer_uid, &mut peer_gid) };
    rc == 0 && ((!is_service && peer_uid == uid) || (is_service && peer_uid == 0))
}

/// 其他 Unix 平台兜底校验。
#[cfg(all(unix, not(target_os = "macos")))]
fn verify_peer_uid(_stream: &std::os::unix::net::UnixStream, _uid: u32, _is_service: bool) -> bool {
    true
}

/// 解析来自本地 IPC 的 HTTP/1.1 JSON 响应，支持 `Content-Length`、`Transfer-Encoding: chunked` 与 EOF 读取。
fn read_http_json_body<R: Read>(stream: R, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|error| format!("读取 ClashFast 响应状态失败: {error}"))?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status_code != 200 {
        return Err(format!("ClashFast 接口返回异常状态 HTTP {status_code}"));
    }

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|error| format!("读取 ClashFast 响应头失败: {error}"))?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if key == "content-length" {
                content_length = value.parse::<usize>().ok();
            } else if key == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
        }
    }

    if is_chunked {
        return read_chunked_body(&mut reader, max_bytes);
    }
    if let Some(len) = content_length {
        if len > max_bytes {
            return Err("ClashFast 响应体超出大小限制".to_string());
        }
        let mut body = vec![0u8; len];
        reader
            .read_exact(&mut body)
            .map_err(|error| format!("读取 ClashFast 响应体失败: {error}"))?;
        return Ok(body);
    }
    let mut body = Vec::new();
    reader
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|error| format!("读取 ClashFast 响应体失败: {error}"))?;
    if body.len() > max_bytes {
        return Err("ClashFast 响应体超出大小限制".to_string());
    }
    Ok(body)
}

/// 解码 HTTP/1.1 chunked 分块传输正文。
fn read_chunked_body<R: BufRead>(reader: &mut R, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .map_err(|error| format!("读取分块大小失败: {error}"))?;
        if n == 0 {
            break;
        }
        let hex_part = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| "ClashFast 分块编码格式无效".to_string())?;
        if size == 0 {
            break;
        }
        if body.len().saturating_add(size) > max_bytes {
            return Err("ClashFast 响应体超出大小限制".to_string());
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader
            .read_exact(&mut body[start..])
            .map_err(|error| format!("读取分块正文失败: {error}"))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|error| format!("读取分块换行失败: {error}"))?;
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_chunked_http_json_response() {
        let payload = br#"{"version":3,"ready":true,"port":12345}"#;
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            payload.len(),
            std::str::from_utf8(payload).unwrap()
        );
        let body = read_http_json_body(Cursor::new(raw.as_bytes()), 1024).unwrap();
        let parsed: BindV3Response = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed.version, 3);
        assert!(parsed.ready);
        assert_eq!(parsed.port, Some(12345));
    }

    #[test]
    fn parses_http_authority_and_urls() {
        assert_eq!(
            parse_authority("example.com:8443", 443),
            Some(("example.com".to_string(), 8443))
        );
        assert_eq!(
            parse_authority("[::1]:8080", 443),
            Some(("::1".to_string(), 8080))
        );
        assert_eq!(
            parse_http_proxy_url("http://example.com/v1/test?a=1"),
            Some(("example.com".to_string(), 80, "/v1/test?a=1".to_string()))
        );
    }

    #[test]
    fn mixed_relay_bridges_http_connect_to_mock_socks5() {
        // 模拟 ClashFast bindV3 的本地 SOCKS5 服务端
        let socks_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socks_port = socks_listener.local_addr().unwrap().port();
        let socks_server = std::thread::spawn(move || {
            let (mut conn, _) = socks_listener.accept().unwrap();
            let mut hello = [0u8; 3];
            conn.read_exact(&mut hello).unwrap();
            assert_eq!(hello, [0x05, 0x01, 0x00]);
            conn.write_all(&[0x05, 0x00]).unwrap();

            let mut head = [0u8; 5];
            conn.read_exact(&mut head).unwrap();
            assert_eq!(&head[..4], &[0x05, 0x01, 0x00, 0x03]);
            let domain_len = head[4] as usize;
            let mut rest = vec![0u8; domain_len + 2];
            conn.read_exact(&mut rest).unwrap();
            assert_eq!(&rest[..domain_len], b"api.example.test");
            assert_eq!(
                u16::from_be_bytes([rest[domain_len], rest[domain_len + 1]]),
                443
            );

            conn.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .unwrap();
            let mut ping = [0u8; 4];
            conn.read_exact(&mut ping).unwrap();
            assert_eq!(&ping, b"PING");
            conn.write_all(b"PONG").unwrap();
        });

        let relay_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_port = relay_listener.local_addr().unwrap().port();
        let upstream = Arc::new(AtomicU16::new(socks_port));
        spawn_relay_listener(relay_listener, upstream).unwrap();

        let mut client = TcpStream::connect(("127.0.0.1", relay_port)).unwrap();
        client
            .write_all(
                b"CONNECT api.example.test:443 HTTP/1.1\r\nHost: api.example.test:443\r\n\r\n",
            )
            .unwrap();
        let mut resp = [0u8; 39];
        client.read_exact(&mut resp).unwrap();
        assert!(std::str::from_utf8(&resp)
            .unwrap()
            .contains("200 Connection Established"));

        client.write_all(b"PING").unwrap();
        let mut pong = [0u8; 4];
        client.read_exact(&mut pong).unwrap();
        assert_eq!(&pong, b"PONG");
        socks_server.join().unwrap();
    }

    /// 实机只读冒烟测试（默认忽略，手动运行）：校验本机运行中的 ClashFast Unix Socket 节点读取。
    #[test]
    #[ignore]
    fn live_clashfast_catalog_smoke() {
        let manager = ProxyRelayManager::new(&std::env::temp_dir());
        let catalog = manager.list_nodes();
        assert!(catalog.ready, "ClashFast catalog error: {}", catalog.error);
        assert!(
            !catalog.nodes.is_empty(),
            "expected at least one ClashFast node"
        );
        println!(
            "live ClashFast catalog ok: ready={}, nodes={}",
            catalog.ready,
            catalog.nodes.len()
        );
    }

    #[test]
    fn restored_listener_reuses_port_and_refuses_a_conflicting_port() {
        let dir = std::env::temp_dir().join(crate::switch_util::new_id());
        let path = dir.join("relay-port");
        let first = bind_local_port(&path).unwrap();
        let original = first.local_addr().unwrap();
        assert!(bind_local_port(&path).is_err());
        drop(first);
        let next = bind_local_port(&path).unwrap();
        assert_eq!(next.local_addr().unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn heartbeat_from_previous_lease_cannot_override_rebinding_or_unbinding() {
        let dir = std::env::temp_dir().join(crate::switch_util::new_id());
        let manager = ProxyRelayManager::with_binder(&dir, |_, _| Ok(20001));
        let target = ProxyTarget::Codex;
        let node = "a".repeat(64);
        manager.restore_saved(target, &node).unwrap();
        let previous = manager.slots.lock().unwrap()[&target]
            .desired
            .clone()
            .unwrap();
        let port = || {
            manager.slots.lock().unwrap()[&target]
                .upstream_port
                .load(Ordering::Acquire)
        };
        manager.prepare(target, &node).unwrap().commit();
        manager.finish_renewal(target, &previous, 20002);
        assert_eq!(port(), 20001);
        manager.prepare(target, "").unwrap().commit();
        manager.finish_renewal(target, &previous, 20003);
        assert_eq!(port(), 0);
        assert!(manager.active_local_port(target).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
