//! 局域网直连同步（HMAC-SHA256 鉴权 + 防 DoS + 线程存活恢复）。

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};

type HmacSha256 = Hmac<Sha256>;

pub const DISCOVERY_PORT: u16 = 47831;
pub const SERVICE_PORT: u16 = 47832;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 72, 31);
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(3);
const PEER_TTL: Duration = Duration::from_secs(12);

const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const PROBE_IO_TIMEOUT: Duration = Duration::from_millis(2500);
const PUBLISH_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const PUBLISH_IO_TIMEOUT: Duration = Duration::from_secs(15);

const INBOX_MAX_RECORDS: usize = 2000;
const INBOX_MAX_BYTES: usize = 96 * 1024 * 1024;
/// 单条 TCP JSON 帧上限（24 MB），防止同网段未鉴权连接发送无换行流打爆内存。
const MAX_TCP_FRAME_BYTES: u64 = 24 * 1024 * 1024;
/// 单包记录条数上限。
const MAX_ITEMS_PER_PACKET: usize = 500;
/// 最大并发入站 TCP 连接数，防止线程耗尽 DoS。
const MAX_CONCURRENT_CONNS: usize = 16;
/// 最大邻居数，防止伪造 UDP 广播撑爆节点表并阻塞顺序同步。
const MAX_PEERS: usize = 32;
/// 鉴权报文时间窗（±120 秒），抵御局域网重放攻击。
const MAC_TIME_WINDOW_MS: i64 = 120_000;
/// 本机网卡 IP 缓存时间，避免每个 UDP 包重复枚举系统网卡。
const LOCAL_IPS_CACHE_TTL: Duration = Duration::from_secs(10);

#[derive(Clone, Serialize, Deserialize)]
pub struct LanRecord {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    pub iv: String,
    pub ct: String,
    #[serde(default)]
    pub ts: i64,
}

impl LanRecord {
    fn approx_bytes(&self) -> usize {
        self.id.len() + self.kind.len() + self.iv.len() + self.ct.len() + 64
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanPeer {
    pub addr: String,
    pub device: String,
    pub last_seen_ms: i64,
    pub manual: bool,
}

#[derive(Clone, Serialize)]
pub struct PeerProbe {
    pub addr: String,
    pub device: String,
    pub ok: bool,
    pub error: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishResult {
    /// 成功接收本批记录的对端地址列表（供前端按对端独立推进水位）
    pub accepted_addrs: Vec<String>,
    /// 失败的对端及原因（部分失败时不丢错误信息）
    pub failures: Vec<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanDiagnosis {
    pub started: bool,
    pub room_configured: bool,
    pub device: String,
    pub service_port: u16,
    pub discovery_port: u16,
    pub local_addrs: Vec<String>,
    pub last_error: String,
    pub peers: Vec<PeerProbe>,
    pub inbox: usize,
}

#[derive(Serialize, Deserialize)]
struct Packet {
    op: String,
    #[serde(default)]
    room: String,
    #[serde(default)]
    device: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    iid: String,
    #[serde(default)]
    ts: i64,
    #[serde(default)]
    mac: String,
    #[serde(default)]
    items: Vec<LanRecord>,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default)]
    count: usize,
}

struct Peer {
    device: String,
    last_seen: Instant,
    manual: bool,
}

struct Inner {
    room: String,
    /// 房间专属 LAN 鉴权密钥（由前端基于同步密钥通过 HKDF 派生，不随明文广播发送）
    auth_key: Vec<u8>,
    device: String,
    iid: String,
    peers: HashMap<String, Peer>,
    inbox: VecDeque<LanRecord>,
    inbox_bytes: usize,
    last_error: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            room: String::new(),
            auth_key: Vec::new(),
            device: "Device".to_string(),
            iid: format!("{}-{}", now_ms(), std::process::id()),
            peers: HashMap::new(),
            inbox: VecDeque::new(),
            inbox_bytes: 0,
            last_error: String::new(),
        }
    }
}

pub struct LanSync {
    inner: Mutex<Inner>,
    server_alive: AtomicBool,
    discovery_alive: AtomicBool,
    active_conns: AtomicUsize,
}

impl Default for LanSync {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            server_alive: AtomicBool::new(false),
            discovery_alive: AtomicBool::new(false),
            active_conns: AtomicUsize::new(0),
        }
    }
}

fn lock_inner(sync: &LanSync) -> std::sync::MutexGuard<'_, Inner> {
    sync.inner.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 计算报文的 HMAC-SHA256 认证标签（覆盖关键头部、时间戳与所有密文记录摘要）。
fn compute_packet_mac(key: &[u8], packet: &Packet) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let mut items_hasher = Sha256::new();
    items_hasher.update((packet.items.len() as u64).to_le_bytes());
    for item in &packet.items {
        items_hasher.update(item.id.as_bytes());
        items_hasher.update([0u8]);
        items_hasher.update(item.iv.as_bytes());
        items_hasher.update([0u8]);
        items_hasher.update(item.ct.as_bytes());
        items_hasher.update([0u8]);
    }
    let items_digest = items_hasher.finalize();

    let mut mac = HmacSha256::new_from_slice(key).ok()?;
    mac.update(packet.op.as_bytes());
    mac.update(b"|");
    mac.update(packet.room.as_bytes());
    mac.update(b"|");
    mac.update(packet.device.as_bytes());
    mac.update(b"|");
    mac.update(&packet.port.to_le_bytes());
    mac.update(b"|");
    mac.update(packet.iid.as_bytes());
    mac.update(b"|");
    mac.update(&packet.ts.to_le_bytes());
    mac.update(b"|");
    mac.update(&items_digest);
    Some(hex::encode(mac.finalize().into_bytes()))
}

fn verify_packet_mac(key: &[u8], packet: &Packet) -> bool {
    // 若配置了 auth_key，严格要求合法 MAC 且时间戳在 ±120s 窗口内，防伪造与重放。
    if key.is_empty() {
        return true;
    }
    if packet.mac.is_empty() {
        return false;
    }
    let now = now_ms();
    if (now - packet.ts).abs() > MAC_TIME_WINDOW_MS {
        return false;
    }
    let Ok(provided) = hex::decode(&packet.mac) else {
        return false;
    };
    let Some(expected_hex) = compute_packet_mac(key, packet) else {
        return false;
    };
    let Ok(expected) = hex::decode(expected_hex) else {
        return false;
    };
    // 恒定时间比对
    if provided.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in provided.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn build_signed_packet(
    op: &str,
    room: String,
    auth_key: &[u8],
    device: String,
    iid: String,
    items: Vec<LanRecord>,
) -> Packet {
    let mut packet = Packet {
        op: op.to_string(),
        room,
        device,
        port: SERVICE_PORT,
        iid,
        ts: now_ms(),
        mac: String::new(),
        items,
    };
    if let Some(mac) = compute_packet_mac(auth_key, &packet) {
        packet.mac = mac;
    }
    packet
}

impl LanSync {
    /// 记录当前房间与鉴权密钥并确保后台线程运行；换房间时清空旧收件箱与自动发现节点。
    pub fn configure(&self, room: &str, device: &str, auth_key_hex: Option<&str>) -> Result<(), String> {
        let parsed_key = match auth_key_hex.map(str::trim).filter(|s| !s.is_empty()) {
            Some(hex_str) => hex::decode(hex_str).map_err(|_| "局域网鉴权密钥格式无效".to_string())?,
            None => Vec::new(),
        };
        {
            let mut inner = lock_inner(self);
            let room_changed = inner.room != room || inner.auth_key != parsed_key;
            inner.room = room.to_string();
            inner.auth_key = parsed_key;
            inner.device = device.to_string();
            if inner.room.is_empty() {
                inner.peers.clear();
                inner.inbox.clear();
                inner.inbox_bytes = 0;
            } else if room_changed {
                // 切换同步码/房间后立即清掉旧房间的密文与自动发现节点，保留手动地址供重连
                inner.peers.retain(|_, peer| peer.manual);
                inner.inbox.clear();
                inner.inbox_bytes = 0;
                inner.last_error.clear();
            }
        }
        self.ensure_threads();
        Ok(())
    }

    pub fn stop(&self) {
        let mut inner = lock_inner(self);
        inner.room.clear();
        inner.auth_key.clear();
        inner.peers.clear();
        inner.inbox.clear();
        inner.inbox_bytes = 0;
        inner.last_error.clear();
    }

    pub fn peers(&self) -> Vec<LanPeer> {
        let mut inner = lock_inner(self);
        inner.prune();
        let mut list: Vec<LanPeer> = inner
            .peers
            .iter()
            .map(|(addr, peer)| LanPeer {
                addr: addr.clone(),
                device: peer.device.clone(),
                last_seen_ms: now_ms() - peer.last_seen.elapsed().as_millis() as i64,
                manual: peer.manual,
            })
            .collect();
        list.sort_by(|a, b| b.manual.cmp(&a.manual).then(a.addr.cmp(&b.addr)));
        list
    }

    pub fn add_peer(&self, addr: &str) -> Result<String, String> {
        let parsed = parse_peer_addr(addr)?;
        if parsed.ip().is_loopback() {
            return Err("不能填本机地址，请填另一台电脑的 IP".to_string());
        }
        if is_local_ip(parsed.ip()) {
            return Err("这是本机网卡地址，请填另一台电脑的 IP".to_string());
        }
        let mut inner = lock_inner(self);
        let key = parsed.to_string();
        if !inner.peers.contains_key(&key) && inner.peers.len() >= MAX_PEERS {
            return Err(format!("设备数量已达上限（{MAX_PEERS} 台）"));
        }
        inner
            .peers
            .entry(key.clone())
            .and_modify(|peer| {
                peer.manual = true;
                peer.last_seen = Instant::now();
            })
            .or_insert(Peer {
                device: String::new(),
                last_seen: Instant::now(),
                manual: true,
            });
        Ok(key)
    }

    pub fn remove_peer(&self, addr: &str) -> bool {
        let Ok(parsed) = parse_peer_addr(addr) else {
            return false;
        };
        let mut inner = lock_inner(self);
        let key = parsed.to_string();
        match inner.peers.get(&key) {
            Some(peer) if peer.manual => {
                inner.peers.remove(&key);
                true
            }
            _ => false,
        }
    }

    /// 把密文记录推给指定或全部邻居，返回逐台成功地址与失败原因（支持按对端独立水位）。
    pub fn publish_to(
        &self,
        items: Vec<LanRecord>,
        only_addrs: Option<Vec<String>>,
    ) -> Result<PublishResult, String> {
        if items.is_empty() {
            return Ok(PublishResult {
                accepted_addrs: Vec::new(),
                failures: Vec::new(),
            });
        }
        let (targets, room, auth_key, device) = {
            let mut inner = lock_inner(self);
            if inner.room.is_empty() {
                return Err("局域网同步未开启".to_string());
            }
            inner.prune();
            let list: Vec<SocketAddr> = match only_addrs {
                Some(filter) => filter
                    .into_iter()
                    .filter(|addr| inner.peers.contains_key(addr))
                    .filter_map(|addr| addr.parse::<SocketAddr>().ok())
                    .collect(),
                None => inner
                    .peers
                    .keys()
                    .filter_map(|addr| addr.parse::<SocketAddr>().ok())
                    .collect(),
            };
            (list, inner.room.clone(), inner.auth_key.clone(), inner.device.clone())
        };
        if targets.is_empty() {
            return Ok(PublishResult {
                accepted_addrs: Vec::new(),
                failures: Vec::new(),
            });
        }

        let packet = build_signed_packet("push", room, &auth_key, device, String::new(), items);
        let Ok(line) = serde_json::to_string(&packet) else {
            return Err("记录序列化失败".to_string());
        };

        let mut accepted_addrs = Vec::new();
        let mut failures = Vec::new();
        for addr in targets {
            let mut result = send_line_with(addr, &line, PUBLISH_CONNECT_TIMEOUT, PUBLISH_IO_TIMEOUT);
            if result.is_err() {
                std::thread::sleep(Duration::from_millis(150));
                result = send_line_with(addr, &line, PUBLISH_CONNECT_TIMEOUT, PUBLISH_IO_TIMEOUT);
            }
            match result {
                Ok(true) => {
                    let key = addr.to_string();
                    accepted_addrs.push(key.clone());
                    let mut inner = lock_inner(self);
                    if let Some(peer) = inner.peers.get_mut(&key) {
                        peer.last_seen = Instant::now();
                    }
                }
                Ok(false) => failures.push(format!("{addr} 拒绝接收（同步码可能不一致）")),
                Err(err) => failures.push(format!("{addr} {err}")),
            }
        }

        let mut inner = lock_inner(self);
        // 只要存在失败节点就保留错误信息，不再因部分成功而悄悄吞掉
        inner.last_error = failures.join("；");
        Ok(PublishResult {
            accepted_addrs,
            failures,
        })
    }

    pub fn probe(&self) -> Vec<PeerProbe> {
        let (targets, room, auth_key, device) = {
            let mut inner = lock_inner(self);
            inner.prune();
            let list = inner
                .peers
                .iter()
                .filter_map(|(addr, peer)| {
                    addr.parse::<SocketAddr>()
                        .ok()
                        .map(|parsed| (parsed, peer.device.clone()))
                })
                .collect::<Vec<_>>();
            (list, inner.room.clone(), inner.auth_key.clone(), inner.device.clone())
        };
        if targets.is_empty() || room.is_empty() {
            return Vec::new();
        }

        let packet = build_signed_packet("push", room, &auth_key, device, String::new(), Vec::new());
        let Ok(line) = serde_json::to_string(&packet) else {
            return Vec::new();
        };

        targets
            .into_iter()
            .map(|(addr, device)| {
                let result = send_line(addr, &line);
                PeerProbe {
                    addr: addr.to_string(),
                    device,
                    ok: matches!(result, Ok(true)),
                    error: match result {
                        Ok(true) => String::new(),
                        Ok(false) => "对端拒绝接收：两台的同步码可能不一致".to_string(),
                        Err(err) => err,
                    },
                }
            })
            .collect()
    }

    pub fn take(&self) -> Vec<LanRecord> {
        let mut inner = lock_inner(self);
        inner.inbox_bytes = 0;
        inner.inbox.drain(..).collect()
    }

    pub fn note_error(&self, message: String) {
        lock_inner(self).last_error = message;
    }

    pub fn last_error(&self) -> String {
        lock_inner(self).last_error.clone()
    }

    pub fn is_started(&self) -> bool {
        self.server_alive.load(Ordering::SeqCst)
    }

    pub fn diagnose(&self) -> LanDiagnosis {
        let (room_configured, device, last_error, inbox) = {
            let inner = lock_inner(self);
            (
                !inner.room.is_empty(),
                inner.device.clone(),
                inner.last_error.clone(),
                inner.inbox.len(),
            )
        };
        LanDiagnosis {
            started: self.is_started(),
            room_configured,
            device,
            service_port: SERVICE_PORT,
            discovery_port: DISCOVERY_PORT,
            local_addrs: local_addresses(),
            last_error,
            peers: if room_configured { self.probe() } else { Vec::new() },
            inbox,
        }
    }

    fn ensure_threads(&self) {
        if !self.server_alive.load(Ordering::SeqCst)
            && !self.server_alive.swap(true, Ordering::SeqCst)
        {
            lock_inner(self).last_error.clear();
            let spawned = std::thread::Builder::new()
                .name("xpaste-lan-server".into())
                .spawn(move || {
                    struct AliveGuard;
                    impl Drop for AliveGuard {
                        fn drop(&mut self) {
                            global().server_alive.store(false, Ordering::SeqCst);
                        }
                    }
                    let _guard = AliveGuard;
                    if let Err(err) = serve_loop() {
                        crate::clipboard::log_line(&format!("[lan-sync] server: {err}"));
                        global().note_error(err);
                    }
                });
            if spawned.is_err() {
                self.server_alive.store(false, Ordering::SeqCst);
            }
        }

        if !self.discovery_alive.load(Ordering::SeqCst)
            && !self.discovery_alive.swap(true, Ordering::SeqCst)
        {
            let spawned = std::thread::Builder::new()
                .name("xpaste-lan-discovery".into())
                .spawn(move || {
                    struct AliveGuard;
                    impl Drop for AliveGuard {
                        fn drop(&mut self) {
                            global().discovery_alive.store(false, Ordering::SeqCst);
                        }
                    }
                    let _guard = AliveGuard;
                    if let Err(err) = discovery_loop() {
                        crate::clipboard::log_line(&format!("[lan-sync] discovery: {err}"));
                        global().note_error(err);
                    }
                });
            if spawned.is_err() {
                self.discovery_alive.store(false, Ordering::SeqCst);
            }
        }
    }
}

static GLOBAL: OnceLock<&'static LanSync> = OnceLock::new();

pub fn global() -> &'static LanSync {
    GLOBAL.get_or_init(|| Box::leak(Box::new(LanSync::default())))
}

impl Inner {
    fn prune(&mut self) {
        self.peers
            .retain(|_, peer| peer.manual || peer.last_seen.elapsed() < PEER_TTL);
    }

    fn manual_addrs(&self) -> Vec<SocketAddr> {
        self.peers
            .iter()
            .filter(|(_, peer)| peer.manual)
            .filter_map(|(addr, _)| addr.parse::<SocketAddr>().ok())
            .collect()
    }

    fn push_inbox(&mut self, items: Vec<LanRecord>) {
        for item in items {
            self.inbox_bytes += item.approx_bytes();
            self.inbox.push_back(item);
        }
        while self.inbox.len() > INBOX_MAX_RECORDS {
            if let Some(old) = self.inbox.pop_front() {
                self.inbox_bytes = self.inbox_bytes.saturating_sub(old.approx_bytes());
            } else {
                break;
            }
        }
        while self.inbox_bytes > INBOX_MAX_BYTES {
            if let Some(old) = self.inbox.pop_front() {
                self.inbox_bytes = self.inbox_bytes.saturating_sub(old.approx_bytes());
            } else {
                break;
            }
        }
    }
}

// ── TCP 接收 ──────────────────────────────────────────────────

struct ConnGuard;
impl Drop for ConnGuard {
    fn drop(&mut self) {
        global().active_conns.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve_loop() -> Result<(), String> {
    let listener = bind_listener(SERVICE_PORT)?;

    loop {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let current = global().active_conns.fetch_add(1, Ordering::SeqCst);
                if current >= MAX_CONCURRENT_CONNS {
                    global().active_conns.fetch_sub(1, Ordering::SeqCst);
                    reply(&stream, false, 0);
                    continue;
                }
                let _ = stream.set_read_timeout(Some(PUBLISH_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(PUBLISH_IO_TIMEOUT));
                if std::thread::Builder::new()
                    .name("xpaste-lan-conn".into())
                    .spawn(move || {
                        let _guard = ConnGuard;
                        handle_conn(stream);
                    })
                    .is_err()
                {
                    global().active_conns.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn handle_conn(stream: TcpStream) {
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    // 严格限制单行读取上限（MAX_TCP_FRAME_BYTES），防止恶意无换行字节流打爆内存
    let mut reader = BufReader::new(clone.take(MAX_TCP_FRAME_BYTES + 1));
    let mut line = String::new();
    let Ok(bytes_read) = reader.read_line(&mut line) else {
        return;
    };
    if bytes_read == 0 || (bytes_read as u64) > MAX_TCP_FRAME_BYTES {
        reply(&stream, false, 0);
        return;
    }

    let Ok(packet) = serde_json::from_str::<Packet>(&line) else {
        reply(&stream, false, 0);
        return;
    };
    if packet.op != "push" || packet.items.len() > MAX_ITEMS_PER_PACKET {
        reply(&stream, false, 0);
        return;
    }

    let mut inner = lock_inner(global());
    if inner.room.is_empty()
        || packet.room != inner.room
        || !verify_packet_mac(&inner.auth_key, &packet)
    {
        drop(inner);
        reply(&stream, false, 0);
        return;
    }
    let count = packet.items.len();
    inner.push_inbox(packet.items);
    drop(inner);
    reply(&stream, true, count);
}

fn reply(stream: &TcpStream, ok: bool, count: usize) {
    let payload = serde_json::to_string(&Reply { ok, count })
        .unwrap_or_else(|_| "{\"ok\":false}".into());
    let mut writer = stream;
    let _ = writer.write_all(payload.as_bytes());
    let _ = writer.write_all(b"\n");
    let _ = writer.flush();
}

fn send_line(addr: SocketAddr, line: &str) -> Result<bool, String> {
    send_line_with(addr, line, PROBE_CONNECT_TIMEOUT, PROBE_IO_TIMEOUT)
}

fn send_line_with(
    addr: SocketAddr,
    line: &str,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<bool, String> {
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
        .map_err(|err| format!("连接失败：{err}"))?;
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    stream
        .write_all(line.as_bytes())
        .map_err(|err| format!("发送失败：{err}"))?;
    stream
        .write_all(b"\n")
        .map_err(|err| format!("发送失败：{err}"))?;
    stream.flush().ok();

    let mut response = String::new();
    let mut reader = BufReader::new(stream.take(4096));
    // 读取超时或断连明确返回 Err，让外层触发重试而不是误报「同步码不一致」
    reader
        .read_line(&mut response)
        .map_err(|err| format!("读取响应超时或连接中断：{err}"))?;
    match serde_json::from_str::<Reply>(&response) {
        Ok(reply) => Ok(reply.ok),
        Err(err) => Err(format!("响应格式异常：{err}")),
    }
}

fn bind_listener(port: u16) -> Result<TcpListener, String> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
        .map_err(|err| format!("创建套接字失败：{err}"))?;
    // 仅在 Unix 上设置 SO_REUSEADDR（允许 TIME_WAIT 重绑但不允许双活）；
    // Windows 的 SO_REUSEADDR 会允许第二个进程劫持同端口，因此 Windows 下必须独占绑定。
    #[cfg(unix)]
    socket
        .set_reuse_address(true)
        .map_err(|err| format!("设置端口复用失败：{err}"))?;
    socket
        .bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())
        .map_err(|_err| format!("传输端口 {port} 被占用，可能还有另一个 Xpaste 在运行（旧版本没退出）"))?;
    socket
        .listen(64)
        .map_err(|err| format!("监听端口 {port} 失败：{err}"))?;
    Ok(socket.into())
}

// ── UDP 发现 ──────────────────────────────────────────────────

struct LocalIpCache {
    ips: Vec<IpAddr>,
    refreshed_at: Instant,
}

static LOCAL_IP_CACHE: OnceLock<Mutex<Option<LocalIpCache>>> = OnceLock::new();

fn is_local_ip(ip: IpAddr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    let cache = LOCAL_IP_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = guard
        .as_ref()
        .is_some_and(|c| c.refreshed_at.elapsed() < LOCAL_IPS_CACHE_TTL);
    if !fresh {
        let ips = if_addrs::get_if_addrs()
            .map(|ifaces| ifaces.into_iter().map(|iface| iface.ip()).collect())
            .unwrap_or_default();
        *guard = Some(LocalIpCache {
            ips,
            refreshed_at: Instant::now(),
        });
    }
    guard
        .as_ref()
        .map(|c| c.ips.contains(&ip))
        .unwrap_or(false)
}

fn announce_targets() -> Vec<SocketAddr> {
    let mut targets = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if interface.is_loopback() {
                continue;
            }
            if let if_addrs::IfAddr::V4(v4) = interface.addr {
                if let Some(broadcast) = v4.broadcast {
                    targets.push(SocketAddr::from((broadcast, DISCOVERY_PORT)));
                }
            }
        }
    }
    targets.push(SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_PORT)));
    targets.push(SocketAddr::from((GROUP, DISCOVERY_PORT)));
    targets.sort_by_key(|addr| addr.to_string());
    targets.dedup_by_key(|addr| addr.to_string());
    targets
}

/// 仅接受 IPv4（`192.168.1.8` 或 `192.168.1.8:47832`），与 IPv4 监听套接字一致。
fn parse_peer_addr(raw: &str) -> Result<SocketAddr, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("请填写对方的 IP 地址".to_string());
    }
    if let Ok(addr) = text.parse::<SocketAddr>() {
        if !addr.is_ipv4() {
            return Err("暂仅支持 IPv4 地址（例如 192.168.1.8）".to_string());
        }
        return Ok(addr);
    }
    match text.parse::<Ipv4Addr>() {
        Ok(ip) => Ok(SocketAddr::from((ip, SERVICE_PORT))),
        Err(_) => Err("地址格式不对：应为 192.168.1.8 或 192.168.1.8:47832".to_string()),
    }
}

fn local_addresses() -> Vec<String> {
    let mut list = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if interface.is_loopback() {
                continue;
            }
            if let if_addrs::IfAddr::V4(v4) = interface.addr {
                let ip = v4.ip.to_string();
                if !list.contains(&ip) {
                    list.push(ip);
                }
            }
        }
    }
    list.sort();
    list
}

fn discovery_loop() -> Result<(), String> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|err| format!("创建发现套接字失败：{err}"))?;
    #[cfg(unix)]
    socket
        .set_reuse_address(true)
        .map_err(|err| format!("设置端口复用失败：{err}"))?;
    socket
        .bind(&SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT)).into())
        .map_err(|_err| format!("发现端口 {DISCOVERY_PORT} 被占用，可能还有另一个 Xpaste 在运行"))?;
    let _ = socket.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED);
    let _ = socket.set_multicast_loop_v4(true);
    let _ = socket.set_multicast_ttl_v4(1);
    socket
        .set_broadcast(true)
        .map_err(|err| format!("开启广播失败：{err}"))?;
    socket
        .set_read_timeout(Some(Duration::from_millis(500)))
        .map_err(|err| format!("设置读超时失败：{err}"))?;
    let udp: UdpSocket = socket.into();

    let mut last_announce = Instant::now() - ANNOUNCE_INTERVAL;
    let mut buf = [0u8; 8192];

    loop {
        if last_announce.elapsed() >= ANNOUNCE_INTERVAL {
            let (payload, manual_addrs) = {
                let inner = lock_inner(global());
                if inner.room.is_empty() {
                    (None, Vec::new())
                } else {
                    let pkt = build_signed_packet(
                        "announce",
                        inner.room.clone(),
                        &inner.auth_key,
                        inner.device.clone(),
                        inner.iid.clone(),
                        Vec::new(),
                    );
                    (serde_json::to_string(&pkt).ok(), inner.manual_addrs())
                }
            };
            if let Some(payload) = payload {
                for target in announce_targets() {
                    let _ = udp.send_to(payload.as_bytes(), target);
                }
                for peer in manual_addrs {
                    let _ = udp.send_to(
                        payload.as_bytes(),
                        SocketAddr::new(peer.ip(), DISCOVERY_PORT),
                    );
                }
            }
            last_announce = Instant::now();
        }

        match udp.recv_from(&mut buf) {
            Ok((size, from)) => {
                if size == 0 || size > buf.len() {
                    continue;
                }
                let Ok(packet) = serde_json::from_slice::<Packet>(&buf[..size]) else {
                    continue;
                };
                // 自动发现严格限定端口为 SERVICE_PORT，防止攻击者诱导 Xpaste 扫描内网任意端口
                if packet.op != "announce" || packet.port != SERVICE_PORT {
                    continue;
                }
                if is_local_ip(from.ip()) {
                    continue;
                }

                let mut inner = lock_inner(global());
                if inner.room.is_empty()
                    || packet.room != inner.room
                    || packet.iid == inner.iid
                    || !verify_packet_mac(&inner.auth_key, &packet)
                {
                    continue;
                }

                let addr = SocketAddr::new(from.ip(), SERVICE_PORT).to_string();
                let is_new = !inner.peers.contains_key(&addr);
                if is_new && inner.peers.len() >= MAX_PEERS {
                    inner.prune();
                    if inner.peers.len() >= MAX_PEERS {
                        continue;
                    }
                }
                let manual = inner.peers.get(&addr).map(|p| p.manual).unwrap_or(false);
                let device = if packet.device.is_empty() {
                    inner
                        .peers
                        .get(&addr)
                        .map(|p| p.device.clone())
                        .unwrap_or_default()
                } else {
                    packet.device.chars().take(48).collect()
                };
                inner.peers.insert(
                    addr,
                    Peer {
                        device,
                        last_seen: Instant::now(),
                        manual,
                    },
                );
                inner.prune();

                let reply_payload = if is_new {
                    let pkt = build_signed_packet(
                        "announce",
                        inner.room.clone(),
                        &inner.auth_key,
                        inner.device.clone(),
                        inner.iid.clone(),
                        Vec::new(),
                    );
                    serde_json::to_string(&pkt).ok()
                } else {
                    None
                };
                drop(inner);

                if let Some(payload) = reply_payload {
                    let _ = udp.send_to(payload.as_bytes(), from);
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => std::thread::sleep(Duration::from_millis(400)),
        }
    }
}

// ── Tauri 命令（网络/阻塞操作全部 async + spawn_blocking，不卡主线程）────────

#[tauri::command]
pub async fn lan_sync_configure(
    room: String,
    device: String,
    auth_key: Option<String>,
) -> Result<(), String> {
    let room = room.trim().to_string();
    if room.is_empty() {
        return Err("房间号为空".to_string());
    }
    tokio::task::spawn_blocking(move || global().configure(&room, &device, auth_key.as_deref()))
        .await
        .map_err(|err| format!("局域网配置线程异常：{err}"))?
}

#[tauri::command]
pub fn lan_sync_stop() {
    global().stop();
}

#[tauri::command]
pub fn lan_sync_peers() -> Vec<LanPeer> {
    global().peers()
}

#[tauri::command]
pub async fn lan_sync_publish(
    items: Vec<LanRecord>,
    target_addrs: Option<Vec<String>>,
) -> Result<PublishResult, String> {
    tokio::task::spawn_blocking(move || global().publish_to(items, target_addrs))
        .await
        .map_err(|err| format!("局域网推送线程异常：{err}"))?
}

#[tauri::command]
pub fn lan_sync_take() -> Vec<LanRecord> {
    global().take()
}

#[tauri::command]
pub fn lan_sync_error() -> String {
    global().last_error()
}

#[tauri::command]
pub async fn lan_sync_probe() -> Vec<PeerProbe> {
    tokio::task::spawn_blocking(|| global().probe())
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub fn lan_sync_add_peer(addr: String) -> Result<String, String> {
    global().add_peer(&addr)
}

#[tauri::command]
pub fn lan_sync_remove_peer(addr: String) -> bool {
    global().remove_peer(&addr)
}

#[tauri::command]
pub fn lan_sync_local_addrs() -> Vec<String> {
    local_addresses()
}

#[tauri::command]
pub async fn lan_sync_diagnose() -> LanDiagnosis {
    tokio::task::spawn_blocking(|| global().diagnose())
        .await
        .unwrap_or_else(|_| LanDiagnosis {
            started: false,
            room_configured: false,
            device: String::new(),
            service_port: SERVICE_PORT,
            discovery_port: DISCOVERY_PORT,
            local_addrs: Vec::new(),
            last_error: "诊断线程异常".to_string(),
            peers: Vec::new(),
            inbox: 0,
        })
}

fn read_device_label_sync() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .and_then(|out| String::from_utf8(out.stdout).ok())
        })
        .unwrap_or_default();

    let cleaned = raw.trim().trim_end_matches(".local").trim();
    let label: String = cleaned.chars().take(24).collect();
    if label.is_empty() {
        if cfg!(target_os = "macos") {
            "Mac".to_string()
        } else if cfg!(windows) {
            "PC".to_string()
        } else {
            "Device".to_string()
        }
    } else {
        label
    }
}

#[tauri::command]
pub async fn device_label() -> String {
    tokio::task::spawn_blocking(read_device_label_sync)
        .await
        .unwrap_or_else(|_| "Device".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnosis_serializes_camel_case() {
        let diagnosis = LanDiagnosis {
            started: true,
            room_configured: true,
            device: "Tester".to_string(),
            service_port: SERVICE_PORT,
            discovery_port: DISCOVERY_PORT,
            local_addrs: vec!["192.168.1.8".to_string()],
            last_error: String::new(),
            peers: Vec::new(),
            inbox: 0,
        };
        let json = serde_json::to_string(&diagnosis).unwrap();
        assert!(json.contains("\"roomConfigured\""), "{json}");
        assert!(json.contains("\"servicePort\""), "{json}");
        assert!(json.contains("\"localAddrs\""), "{json}");

        let peer = LanPeer {
            addr: "192.168.1.9:47832".to_string(),
            device: "Other".to_string(),
            last_seen_ms: 1,
            manual: true,
        };
        let json = serde_json::to_string(&peer).unwrap();
        assert!(json.contains("\"lastSeenMs\""), "{json}");
        assert!(json.contains("\"manual\":true"), "{json}");
    }

    #[test]
    fn push_respects_room_and_hmac() {
        let key_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let key_bytes = hex::decode(key_hex).unwrap();
        global().configure("room-a", "Tester", Some(key_hex)).unwrap();
        let _ = global().take();

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("绑定随机端口");
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(3).flatten() {
                handle_conn(stream);
            }
        });

        let record = LanRecord {
            id: "r1".to_string(),
            kind: "text".to_string(),
            iv: "AAAA".to_string(),
            ct: "BBBB".to_string(),
            ts: now_ms(),
        };

        // 1. 房间不一致被拒
        let foreign = serde_json::to_string(&build_signed_packet(
            "push",
            "room-b".to_string(),
            &key_bytes,
            "Other".to_string(),
            String::new(),
            vec![record.clone()],
        ))
        .unwrap();
        assert_eq!(send_line(addr, &foreign), Ok(false));

        // 2. 同房间但无有效 MAC 被拒（防局域网嗅探 roomId 伪造推送）
        let unsigned = serde_json::to_string(&Packet {
            op: "push".to_string(),
            room: "room-a".to_string(),
            device: "Attacker".to_string(),
            port: SERVICE_PORT,
            iid: String::new(),
            ts: now_ms(),
            mac: String::new(),
            items: vec![record.clone()],
        })
        .unwrap();
        assert_eq!(send_line(addr, &unsigned), Ok(false));

        // 3. 同房间 + 合法 HMAC 被接收
        let signed = serde_json::to_string(&build_signed_packet(
            "push",
            "room-a".to_string(),
            &key_bytes,
            "Other".to_string(),
            String::new(),
            vec![record],
        ))
        .unwrap();
        assert_eq!(send_line(addr, &signed), Ok(true));

        let taken = global().take();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].id, "r1");
    }

    #[test]
    fn device_label_is_not_empty() {
        assert!(!read_device_label_sync().trim().is_empty());
    }

    #[test]
    fn parse_peer_addr_accepts_ipv4_and_rejects_ipv6() {
        assert_eq!(
            parse_peer_addr(" 192.168.1.8 ").unwrap().to_string(),
            format!("192.168.1.8:{SERVICE_PORT}")
        );
        assert_eq!(
            parse_peer_addr("10.0.0.9:47900").unwrap().to_string(),
            "10.0.0.9:47900"
        );
        assert!(parse_peer_addr("").is_err());
        assert!(parse_peer_addr("mac-mini.local").is_err());
        assert!(parse_peer_addr("[::1]:47832").is_err());
    }

    #[test]
    fn manual_peer_survives_prune() {
        let mut inner = Inner::default();
        inner.peers.insert(
            "192.168.1.9:47832".to_string(),
            Peer {
                device: String::new(),
                last_seen: Instant::now() - PEER_TTL - Duration::from_secs(1),
                manual: true,
            },
        );
        inner.prune();
        assert!(inner.peers.contains_key("192.168.1.9:47832"));

        inner.peers.insert(
            "192.168.1.10:47832".to_string(),
            Peer {
                device: "Auto".to_string(),
                last_seen: Instant::now() - PEER_TTL - Duration::from_secs(1),
                manual: false,
            },
        );
        inner.prune();
        assert!(!inner.peers.contains_key("192.168.1.10:47832"));
    }
}
