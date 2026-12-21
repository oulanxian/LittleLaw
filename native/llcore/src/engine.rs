//! engine 引擎编排层(阶段 7):把 identity / store / sync /
//! discovery / pairing / transfer / rendezvous / transport 组装成
//! 可运行节点,对应 Dart `core/lib/littlelaw_core.dart` 的
//! `LittleLawEngine` 门面语义,线协议零变更。
//!
//! 并发模型:同步阻塞 + std 线程(与 transport 一致,不引入异步
//! 运行时)。每个子系统一条常驻线程:
//! - TLS/gRPC 服务端(transport::Server):每连接 driver + 每 call
//!   handler 线程,按路径分发 SyncService.Channel /
//!   PairingService 六个一元 RPC / TransferService.FetchFile;
//! - 每已配对对端一条连出会话线程(退避重连、心跳、半开清扫),
//!   对应 Dart `_OutgoingSession`;
//! - UDP 发现线程(宣告/扫描/过期/回执,串行处理入向报文);
//! - 周期维护线程(pairing tick、transfer tick、会话复活扫描、
//!   解绑出箱补发、半开链路清扫);
//! - rendezvous 线程(可选):自研最小 WebSocket 客户端
//!   (ws 明文 / wss 走 rustls + 系统 CA 包真校验)驱动
//!   rendezvous sans-IO 状态机。
//!
//! sans-IO 状态机的产出统一在此落地:
//! - sync::Outcome.outgoing 经活链路投递(双向链路只投最新一条,
//!   与 Dart `_pushLive` 一致),mailbox_safe 的信封同时落离线
//!   邮箱兜底(双路投递,幂等去重);
//! - sync 事件中的文件类转交 transfer 状态机,transfer 产出
//!   回投 outgoing、文件状态落 store;资料/群头像落盘;
//!   解绑通知转 pairing 清库并断链;
//! - pairing::Completion 按 request_id 唤醒挂起的 RequestPair RPC;
//! - 全部事件汇聚到一条 mpsc channel([`EngineEvent`]),上层
//!   [`Engine::take_event_receiver`] 取走消费(单消费者;不取走
//!   时事件在 channel 内排队,长驻壳应及时消费)。
//!
//! 与 Dart 门面的已知差异(语义等价或有意取舍,详见各处注释):
//! - 在线事件在链路注册时即发(sync sans-IO 的 link_up 口径),
//!   Dart 是收到首个信封才上报在线;`is_online` 两边都是
//!   「有活 sink 即在线」。
//! - UPnP 端口映射、监听自愈重启、网卡变化重绑发现 socket、
//!   WebRTC 外部链路不在本层(平台壳职责);rendezvous endpoint
//!   由配置显式注入。
//! - 文件接收 gRPC FetchFile 优先、失败回退信封拉取,与 Dart
//!   一致;SendFile 推送式 RPC 与 Dart 一样返回 UNIMPLEMENTED。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use crate::crypto::FileVault;
use crate::discovery::{self, DatagramOutcome, DiscoveredDevice, DiscoveryTracker};
use crate::discovery_net::{self, InterfaceSockets, Ipv4Interface};
use crate::error::{Error, Result};
use crate::identity::Identity;
use crate::json::Value;
use crate::oob::{LanOobPayload, OobBlob};
use crate::pairing::{
    self, ClientOutcome, Completion, PairConfirmRequest, PairConfirmResponse, PairRequest,
    PairResponse, PairingManager, PendingRequest, RequestOutcome, UnpairOutcome, UnpairRequest,
};
use crate::proto::{ChatMessage, Envelope, FileDataAck, Heartbeat, Payload, ProfileUpdate};
use crate::rendezvous::{self, Action as RvAction, RendezvousClient, RendezvousConfig};
use crate::store::{now_ms, ConvSummary, Group, Message, Peer, Store};
use crate::sync::{Event as SyncEvent, Outgoing, SendOptions, SyncEngine};
use crate::transfer::{
    PartFileSink, PathSource, ReceiveRequest, TransferConfig, TransferEvent, TransferManager,
    TransferOutcome,
};
use crate::transport::{
    auth_metadata, code, metadata_get, CallSender, Client, GrpcStatus, Handler, IncomingCall, Recv,
    Server, META_DEVICE_ID, META_TOKEN, PATH_PAIR_CANCEL, PATH_PAIR_CONFIRM,
    PATH_PAIR_DELIVER_ANSWER, PATH_PAIR_REQUEST, PATH_PAIR_UNPAIR, PATH_PAIR_WITH_TAP,
    PATH_SYNC_CHANNEL, PATH_TRANSFER_FETCH_FILE, PATH_TRANSFER_SEND_FILE,
};
use crate::util::{base64_decode, hex_encode};
use crate::vault_migrate::{self, VaultMigrationReport};

/// 固定协议端口(正式部署全端一致,与 Dart
/// `LittleLawEngine.defaultGrpcPort` 一致)。
pub const DEFAULT_GRPC_PORT: u16 = 47520;

/// 引擎启动配置,字段对应 Dart `LittleLawEngine.start` 参数。
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// 数据目录:身份文件、littlelaw.db、inbox/、avatars/ 都在此。
    pub data_dir: PathBuf,
    /// gRPC 监听端口;0 = 系统分配(同机多实例测试)。
    pub grpc_port: u16,
    /// gRPC 绑定地址(默认 0.0.0.0,与 Dart anyIPv4 一致)。
    pub bind_ip: IpAddr,
    /// UDP 发现端口。
    pub discovery_port: u16,
    /// 是否启用 UDP 发现(宣告+监听);关闭后只靠直连/已存地址。
    pub discovery_enabled: bool,
    /// 首次生成身份时的设备名/型号(已有身份忽略名称)。
    pub device_name: Option<String>,
    pub device_model: Option<String>,
    /// 额外发现目标 "host:port"(手动添加/同机测试)。
    pub discovery_targets: Vec<String>,
    /// 扫描回环网段(测试用;范围钳制见发现线程注释)。
    pub include_loopback_scan: bool,
    /// 收到文件消息自动拉取(false 由上层调 receive_file)。
    pub auto_accept_files: bool,
    /// 中转服务器 URL(ws:// 或 wss://);None 不挂接。
    pub rendezvous_url: Option<String>,
    /// 本机公网直连端点 host:port(hello 时上报;UPnP 映射由
    /// 平台壳完成后再注入,与 Dart endpoint 语义一致)。
    pub rendezvous_endpoint: Option<String>,
    /// wss 校验用根证书 PEM(整包);None 时读系统 CA 包
    /// (SSL_CERT_FILE / 常见发行版路径),再缺则用内嵌
    /// Mozilla 根集(webpki-roots)。壳注入优先(随系统更新)。
    pub rendezvous_root_certs_pem: Option<String>,
    /// 收到文件落盘加密(.llenc)。
    pub encrypt_files_at_rest: bool,
    /// 发现宣告间隔(同时决定过期 TTL 与回执限频窗口)。
    pub announce_interval_ms: i64,
    /// 子网扫描间隔。
    pub scan_interval_ms: i64,
    /// Channel 心跳间隔。
    pub heartbeat_interval_ms: i64,
    /// 等待用户批准配对超时。
    pub pair_request_timeout_ms: i64,
}

impl EngineConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> EngineConfig {
        EngineConfig {
            data_dir: data_dir.into(),
            grpc_port: DEFAULT_GRPC_PORT,
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            discovery_port: discovery::DEFAULT_DISCOVERY_PORT,
            discovery_enabled: true,
            device_name: None,
            device_model: None,
            discovery_targets: Vec::new(),
            include_loopback_scan: false,
            auto_accept_files: true,
            rendezvous_url: None,
            rendezvous_endpoint: None,
            rendezvous_root_certs_pem: None,
            encrypt_files_at_rest: false,
            announce_interval_ms: discovery::DEFAULT_ANNOUNCE_INTERVAL_MS,
            scan_interval_ms: discovery::DEFAULT_SCAN_INTERVAL_MS,
            heartbeat_interval_ms: 15_000,
            pair_request_timeout_ms: pairing::DEFAULT_REQUEST_TIMEOUT_MS,
        }
    }
}

/// ICE 服务器集快照([`Engine::ice_servers`]):壳建
/// PeerConnection 前同步取。`pending=true` 表示已触发/等待
/// 刷新(重连后或服务端回帧后有更新,经
/// `Event::IceServers` 事件上报),当前 servers 仍可先用
/// (过期 TURN 条目已被剔除,只剩 STUN 或空)。
/// `reason` 非空说明 TURN 为何不可用,不伪造可用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServersStatus {
    pub servers: Vec<rendezvous::IceServer>,
    /// TURN 凭据剩余寿命秒数(无/已过期为 0)。
    pub ttl_secs: i64,
    pub expires_at_unix: i64,
    pub reason: Option<String>,
    pub pending: bool,
    pub rendezvous_configured: bool,
    pub rendezvous_connected: bool,
}

impl IceServersStatus {
    pub fn has_turn(&self) -> bool {
        self.servers
            .iter()
            .any(|s| s.is_turn() && s.credential.is_some())
    }
}

/// 汇聚事件:上层单 channel 消费全部子系统事件。
#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    /// sync 引擎事件(消息/回执/在线状态/资料等)。
    Sync(SyncEvent),
    /// 配对事件(待批准请求/配对完成/解绑/应答送达)。
    Pairing(pairing::Event),
    /// 文件传输进度与终态。
    Transfer(TransferEvent),
    /// 发现到设备(出现或刷新,与 Dart devices 流一致:
    /// 每份合法宣告都发)。
    Discovered(DiscoveredDevice),
    /// 设备从局域网消失(宣告超时)。
    DiscoveryExpired(String),
    /// 启动自检:未显式开保险库时旧 .llenc 自动迁移结果
    /// (仅发现旧加密文件时发;壳据此刷新文件/图片列表)。
    VaultAutoMigrated(VaultMigrationReport),
    /// 中转服务器事件(presence/信令/邮箱/错误)。
    Rendezvous(rendezvous::Event),
    /// 公网远控别名连接(9 位 ID 注册)事件;信令载荷
    /// kind=remote_public,由 facade 远控层消费,不进
    /// sync/邮箱联动。
    PublicRendezvous(rendezvous::Event),
}

/// 主动配对结果,对应 Dart `PairResult`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairResult {
    pub accepted: bool,
    pub message: String,
    pub peer_info: Option<pairing::DeviceInfo>,
    /// 轮换后的长期令牌(与对端落库值一致)。
    pub token: Option<String>,
    pub observed_fingerprint: Option<String>,
}

impl PairResult {
    fn rejected(message: impl Into<String>) -> PairResult {
        PairResult {
            accepted: false,
            message: message.into(),
            peer_info: None,
            token: None,
            observed_fingerprint: None,
        }
    }
}

/// 局域网配对二维码(LLT1.):码内含本机局域网 IP:端口
/// (缺省 47520)候选 + 证书指纹 + 一次性 tap 令牌,
/// 2 分钟有效、成功配对一次即作废。对方扫码后直连本机
/// gRPC PairWithTap,不经中转、不需安全码确认(物理扫码
/// 即同意,与 Dart enableTapPairing 同口径)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanPairCode {
    pub code: String,
    pub addresses: Vec<String>,
    pub expires_at_ms: i64,
}

/// 发送文件可选项,对应 Dart `sendFile` 的命名参数。
#[derive(Debug, Clone, Default)]
pub struct SendFileOptions {
    /// 消息 kind;None 按扩展名识别(图片/视频/文件)。
    pub kind: Option<i64>,
    pub duration_ms: i64,
    pub caption: String,
    pub entities: String,
    pub album_id: String,
    pub spoiler: bool,
    pub expire_after_sec: i32,
}

// ------------------------------------------------------------ 工具

fn uuid_v4() -> Result<String> {
    let mut b = [0u8; 16];
    if !llcrypto::random_bytes(&mut b) {
        return Err(Error::Io("random source failed".into()));
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex_encode(&b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

fn rand_u32() -> u32 {
    let mut b = [0u8; 4];
    if llcrypto::random_bytes(&mut b) {
        u32::from_le_bytes(b)
    } else {
        (now_ms() as u64 ^ std::process::id() as u64) as u32
    }
}

fn constant_time_equals(a: &str, b: &str) -> bool {
    let (ba, bb) = (a.as_bytes(), b.as_bytes());
    if ba.len() != bb.len() {
        return false;
    }
    ba.iter()
        .zip(bb.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// 文件名净化(与 Dart `_sanitize` 一致):拒绝分隔符与相对路径
/// 片段,防恶意文件名写出收件目录。
fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (c as u32) < 0x20
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().to_string();
    let safe = if cleaned.is_empty() {
        "peer".to_string()
    } else {
        cleaned
    };
    safe.chars().take(40).collect()
}

fn kind_for_path(path: &Path) -> i64 {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "avif" => {
            Message::KIND_IMAGE
        }
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => Message::KIND_VIDEO,
        _ => Message::KIND_FILE,
    }
}

/// 流式文件 SHA-256 hex(llcrypto C ABI 分块哈希,不整文件入内存;
/// 与 transfer::PartFileSink 同路)。
fn sha256_file_hex(path: &Path) -> Result<String> {
    if let Some(s) = path.to_str() {
        if let Ok(c_path) = std::ffi::CString::new(s) {
            let mut out = [0u8; 32];
            // SAFETY: c_path 为 NUL 结尾有效字符串,out 可写 32B。
            let rc = unsafe { llcrypto::ll_sha256_file(c_path.as_ptr(), out.as_mut_ptr()) };
            if rc == llcrypto::LL_OK {
                return Ok(hex_encode(&out));
            }
            return Err(Error::Io(format!("ll_sha256_file failed: {rc}")));
        }
    }
    let data = fs::read(path)?;
    Ok(hex_encode(&llcrypto::sha256(&data)))
}

/// 可中断睡眠:shutdown 或 generation 变化时提前返回 false。
fn sleep_interruptible(inner: &Inner, ms: i64, generation: Option<(&str, u64)>) -> bool {
    let deadline = now_ms() + ms.max(0);
    loop {
        if inner.shutdown.load(Ordering::Relaxed) {
            return false;
        }
        if let Some((peer_id, gen)) = generation {
            let cur = inner
                .sessions
                .lock()
                .unwrap()
                .get(peer_id)
                .map(|s| s.generation);
            if cur != Some(gen) {
                return false;
            }
        }
        let remain = deadline - now_ms();
        if remain <= 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(remain.min(50) as u64));
    }
}

// ------------------------------------------------------------ 链路/会话

/// 一条活信封链路的发送端(连出 Call 或连入 IncomingCall)。
#[derive(Clone)]
enum LinkSender {
    Client(CallSender),
    Server(Arc<IncomingCall>),
}

impl LinkSender {
    fn send(&self, bytes: &[u8]) -> Result<()> {
        match self {
            LinkSender::Client(s) => s.send(bytes),
            LinkSender::Server(c) => c.send(bytes),
        }
    }
    fn close(&self) {
        match self {
            // 半关发送方向;连接本体由会话线程关 Client。
            LinkSender::Client(s) => s.finish_send(),
            LinkSender::Server(c) => c.finish(GrpcStatus::new(code::UNAVAILABLE, "link closed")),
        }
    }
}

/// 私网/回环/链路本地/ULA/CGNAT 地址判定(route lan/p2p)。
fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                // CGNAT 100.64.0.0/10:运营商内网,非公网直连。
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                // ULA fc00::/7 与链路本地 fe80::/10。
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

struct Link {
    id: u64,
    sender: LinkSender,
    /// 连出(true)/连入(false),诊断用。
    #[allow(dead_code)]
    outgoing: bool,
    /// 对端地址(连出为拨号 host 解析结果,连入为 TCP 对端):
    /// route 判定 lan/p2p 的依据;域名未解析时为 None。
    remote_ip: Option<IpAddr>,
    last_recv_ms: Arc<AtomicI64>,
}

/// 连出会话状态(对应 Dart `_OutgoingSession` 的簿记)。
struct SessionState {
    host: String,
    port: i32,
    generation: u64,
    busy: bool,
    fails: u32,
    gave_up: bool,
    fatal: bool,
    /// 当前连接的 Client 句柄(强断/换地址时从外部关)。
    client: Option<Arc<Mutex<Option<Client>>>>,
}

impl SessionState {
    fn new(host: String, port: i32) -> SessionState {
        SessionState {
            host,
            port,
            generation: 0,
            busy: false,
            fails: 0,
            gave_up: false,
            fatal: false,
            client: None,
        }
    }
}

/// rendezvous 连接句柄:状态机 + 当前 WS 连接的写端/关停端。
struct RendezvousHandle {
    url: String,
    root_certs_pem: Option<String>,
    client: Mutex<RendezvousClient>,
    conn: Mutex<Option<WsConn>>,
}

struct WsConn {
    generation: u64,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    /// TCP 关停端(克隆自底层 socket;TLS 亦可借此断开)。
    shutdown_sock: TcpStream,
}

// ------------------------------------------------------------ Inner

struct Inner {
    identity: Mutex<Identity>,
    data_dir: PathBuf,
    inbox_dir: PathBuf,
    avatar_dir: PathBuf,
    store: Arc<Store>,
    sync: Arc<SyncEngine>,
    pairing: Arc<PairingManager>,
    transfer: Mutex<TransferManager>,
    vault: Option<Arc<FileVault>>,
    events_tx: mpsc::Sender<EngineEvent>,
    shutdown: AtomicBool,
    grpc_port: AtomicU16,
    auto_accept_files: bool,
    heartbeat_interval_ms: i64,
    pair_request_timeout_ms: i64,
    /// peer_id → 活链路(注册序,最新在末尾)。
    links: Mutex<HashMap<String, Vec<Link>>>,
    next_link_id: AtomicU64,
    sessions: Mutex<HashMap<String, SessionState>>,
    /// 挂起的 RequestPair RPC 等待者(request_id → 回送端)。
    pair_waiters: Mutex<HashMap<String, mpsc::Sender<PairResponse>>>,
    discovery: Mutex<DiscoveryTracker>,
    /// 发现宣告立即触发的信号(rescan/probe 用)。
    discovery_wake: Mutex<Option<UdpSocket>>,
    /// 上一份宣告报文时间戳(严格递增,防同毫秒多路宣告
    /// 被对端按重放丢弃)。
    last_announce_ts: AtomicI64,
    /// 启动自检的旧 .llenc 自动迁移报告(engine.info 上报)。
    vault_migration: Mutex<Option<VaultMigrationReport>>,
    rendezvous: Option<Arc<RendezvousHandle>>,
    /// 公网远控别名连接(remote_public:9 位 ID 注册的
    /// 第二条 rendezvous 连接,publicEnable 时建立)。
    public_rendezvous: Mutex<Option<Arc<RendezvousHandle>>>,
    /// gRPC 拉取进行中的 file_id(防重复拉取,对应 Dart
    /// `_guardReceiving`)。
    grpc_receiving: Mutex<HashSet<String>>,
    /// 本地取消的接收(file_id;gRPC 拉取循环据此中止)。
    cancelled_receives: Mutex<HashSet<String>>,
    /// 后台线程句柄(shutdown 时 join;会话/接收等短命线程不登记,
    /// 靠 shutdown 标志自退)。
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl Inner {
    fn device_id(&self) -> String {
        self.identity.lock().unwrap().device_id.clone()
    }

    fn emit(&self, event: EngineEvent) {
        // 接收端被 drop 后静默丢弃,不阻塞引擎线程。
        let _ = self.events_tx.send(event);
    }

    fn spawn(&self, name: &str, f: impl FnOnce() + Send + 'static) {
        match std::thread::Builder::new().name(name.into()).spawn(f) {
            Ok(handle) => self.threads.lock().unwrap().push(handle),
            Err(e) => eprintln!("llcore engine: spawn {name} failed: {e}"),
        }
    }
}

// ------------------------------------------------------------ 产出落地

impl Inner {
    /// 投递一批待发信封。返回每条是否经活链路投出(与输入同序),
    /// transfer 据此回报未投递。
    fn deliver_outgoing(self: &Arc<Self>, outgoing: Vec<Outgoing>) -> Vec<bool> {
        outgoing.iter().map(|o| self.deliver_one(o)).collect()
    }

    /// 双路投递:活链路即时达 + mailbox_safe 信封落离线邮箱兜底
    /// (Dart `_push` 同口径;邮箱投递不计入返回值)。
    fn deliver_one(self: &Arc<Self>, outgoing: &Outgoing) -> bool {
        let bytes = outgoing.envelope.encode();
        let delivered = self.deliver_live(&outgoing.peer_id, &bytes);
        if outgoing.mailbox_safe {
            if let Some(rv) = &self.rendezvous {
                let outcome = {
                    let mut client = rv.client.lock().unwrap();
                    if client.is_connected() {
                        client.push_mailbox(&outgoing.peer_id, &bytes).ok()
                    } else {
                        None
                    }
                };
                if let Some(outcome) = outcome {
                    self.apply_rendezvous_outcome(outcome);
                }
            }
        }
        delivered
    }

    /// 经活链路投递:双向两条链路只投最新一条(避免有状态信封
    /// 重复处理),最新一条失败则依次回退旧链路(Dart `_pushLive`)。
    fn deliver_live(&self, peer_id: &str, bytes: &[u8]) -> bool {
        let senders: Vec<LinkSender> = {
            let links = self.links.lock().unwrap();
            match links.get(peer_id) {
                Some(list) => list.iter().rev().map(|l| l.sender.clone()).collect(),
                None => Vec::new(),
            }
        };
        for sender in senders {
            if sender.send(bytes).is_ok() {
                return true;
            }
        }
        false
    }

    fn has_link(&self, peer_id: &str) -> bool {
        self.links
            .lock()
            .unwrap()
            .get(peer_id)
            .map(|l| !l.is_empty())
            .unwrap_or(false)
    }

    /// sync 产出落地:outgoing 先投递,事件做内部联动后汇聚上报。
    fn apply_sync_outcome(self: &Arc<Self>, outcome: crate::sync::Outcome) {
        self.deliver_outgoing(outcome.outgoing);
        for event in outcome.events {
            self.on_sync_event(&event);
            self.emit(EngineEvent::Sync(event));
        }
    }

    /// sync 事件内部联动(对应 Dart TransferManager 订阅 +
    /// 门面回调 onProfileUpdate/onGroupAvatar/onUnpairNotice)。
    fn on_sync_event(self: &Arc<Self>, event: &SyncEvent) {
        match event {
            SyncEvent::FileMessageArrived { peer_id, message } => {
                if self.auto_accept_files {
                    let inner = self.clone();
                    let (peer_id, message) = (peer_id.clone(), message.clone());
                    std::thread::spawn(move || inner.receive_file(&peer_id, &message));
                }
            }
            SyncEvent::FileFetchRequested {
                peer_id,
                file_id,
                offset,
                attempt,
            } => {
                self.ensure_source(file_id);
                let outcome = {
                    let mut transfer = self.transfer.lock().unwrap();
                    transfer.handle_fetch_request(
                        now_ms(),
                        peer_id,
                        crate::proto::FileFetchRequest {
                            file_id: file_id.clone(),
                            offset: *offset,
                            attempt: *attempt,
                            present: 0,
                            unknown: Vec::new(),
                        },
                    )
                };
                self.apply_transfer_outcome(outcome);
            }
            SyncEvent::FileDataReceived { peer_id, data } => {
                let outcome = {
                    let mut transfer = self.transfer.lock().unwrap();
                    transfer.handle_file_data(now_ms(), peer_id, data.clone())
                };
                self.apply_transfer_outcome(outcome);
            }
            SyncEvent::FileDataAcked {
                peer_id,
                file_id,
                acked_offset,
            } => {
                let outcome = {
                    let mut transfer = self.transfer.lock().unwrap();
                    transfer.handle_file_data_ack(
                        now_ms(),
                        peer_id,
                        FileDataAck {
                            file_id: file_id.clone(),
                            acked_offset: *acked_offset,
                            // sync 事件不带 attempt;transfer 侧 ACK
                            // 处理不看 attempt(单调吸收迟到 ACK)。
                            attempt: 0,
                            present: 0,
                            unknown: Vec::new(),
                        },
                    )
                };
                self.apply_transfer_outcome(outcome);
            }
            SyncEvent::FileCancelled { peer_id, file_id } => {
                let outcome = {
                    let mut transfer = self.transfer.lock().unwrap();
                    transfer.handle_file_cancel(peer_id, file_id)
                };
                self.apply_transfer_outcome(outcome);
            }
            SyncEvent::ProfileReceived { peer_id, profile } => {
                if !profile.device_name.is_empty() {
                    let _ = self.store.update_peer_name(peer_id, &profile.device_name);
                }
                if !profile.avatar_png.is_empty() {
                    let path = self.avatar_dir.join(format!("peer_{peer_id}.png"));
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::write(&path, &profile.avatar_png);
                }
            }
            SyncEvent::GroupAvatarReceived {
                group_id,
                avatar_png,
            } => {
                let path = self.avatar_dir.join(format!("group_{group_id}.png"));
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&path, avatar_png);
            }
            SyncEvent::UnpairNoticeReceived { peer_id } => {
                // 对端解绑通知:清本地信任/会话(幂等),断残留链路。
                if let Ok(events) = self.pairing.apply_remote_unpair(peer_id) {
                    self.apply_pairing_events(events);
                }
                let _ = self.store.clear_unpair_notice(peer_id);
            }
            SyncEvent::PeerStatusChanged { peer_id, online } => {
                if *online && self.auto_accept_files {
                    // 上线补续传(延迟 1s 等链路稳定,Dart 同口径)。
                    let inner = self.clone();
                    let peer_id = peer_id.clone();
                    std::thread::spawn(move || {
                        if sleep_interruptible(&inner, 1_000, None) {
                            inner.recover_peer_receives(&peer_id);
                        }
                    });
                }
            }
            _ => {}
        }
    }

    /// transfer 产出落地:投递 outgoing,未投递回报状态机(其产出
    /// 递归落地,深度有界:未投递只产生事件/重试排期),文件状态
    /// 落 store,事件汇聚上报。
    fn apply_transfer_outcome(self: &Arc<Self>, outcome: TransferOutcome) {
        let delivered = self.deliver_outgoing(outcome.outgoing.clone());
        for (outgoing, ok) in outcome.outgoing.iter().zip(delivered.iter()) {
            if !ok {
                if let Some(payload) = &outgoing.envelope.payload {
                    let retry = {
                        let mut transfer = self.transfer.lock().unwrap();
                        transfer.note_undelivered(now_ms(), &outgoing.peer_id, payload)
                    };
                    if !retry.outgoing.is_empty() || !retry.events.is_empty() {
                        self.apply_transfer_outcome(retry);
                    }
                }
            }
        }
        for mut event in outcome.events {
            if let TransferEvent::FileStateChanged {
                msg_id,
                state,
                file_path,
            } = &event
            {
                let _ = self
                    .store
                    .update_file_state(msg_id, *state, file_path.as_deref());
            }
            // 信封供源进度不带 msg_id/file_name(transfer 状态
            // 机只认 file_id):按 file_id 反查补齐,壳按
            // msgId/fileId 任一键都能对上进度条。
            if let TransferEvent::Progress(progress) = &mut event {
                if progress.msg_id.is_empty() {
                    if let Ok(Some(msg)) = self
                        .store
                        .find_message_by_file_id(&progress.file_id, Some(&self.device_id()))
                    {
                        progress.msg_id = msg.msg_id;
                        if progress.file_name.is_empty() {
                            progress.file_name = msg.file_name.unwrap_or_default();
                        }
                    }
                }
            }
            self.emit(EngineEvent::Transfer(event));
        }
    }

    /// pairing 事件内部联动 + 汇聚上报:配对完成建连并同步
    /// rendezvous 订阅;解绑断链、清同步状态、清文件源。
    fn apply_pairing_events(self: &Arc<Self>, events: Vec<pairing::Event>) {
        for event in events {
            match &event {
                pairing::Event::PeerPaired { peer } => {
                    self.sync_rendezvous_peers(true);
                    self.ensure_session_for_peer(peer);
                }
                pairing::Event::PeersChanged => {
                    self.sync_rendezvous_peers(true);
                }
                pairing::Event::PeerRemoved {
                    device_id,
                    removed_messages,
                    ..
                } => {
                    self.force_disconnect(device_id);
                    self.sync.reset_peer_sync_state(device_id);
                    // 收件附件清理(对应 Dart onPeerDataWipe):
                    // 停传输会话、注销源、删最终文件。
                    let mut outcome = TransferOutcome::default();
                    {
                        let mut transfer = self.transfer.lock().unwrap();
                        for msg in removed_messages {
                            if let Some(file_id) = &msg.file_id {
                                let o = transfer.purge_file(file_id);
                                outcome.outgoing.extend(o.outgoing);
                                outcome.events.extend(o.events);
                            }
                            if let Some(path) = &msg.file_path {
                                let _ = fs::remove_file(path);
                            }
                        }
                    }
                    self.apply_transfer_outcome(outcome);
                    self.sync_rendezvous_peers(true);
                }
                pairing::Event::AnswerDelivered { .. } | pairing::Event::PairRequested(_) => {}
            }
            self.emit(EngineEvent::Pairing(event));
        }
    }

    /// 把挂起的 RequestPair 完成响应回送给等待中的 RPC 线程。
    fn complete_pair_waiters(&self, completions: Vec<Completion>) {
        for completion in completions {
            let waiter = self
                .pair_waiters
                .lock()
                .unwrap()
                .remove(&completion.request_id);
            if let Some(waiter) = waiter {
                let _ = waiter.send(completion.response);
            }
        }
    }

    fn apply_resolve_outcome(self: &Arc<Self>, outcome: pairing::ResolveOutcome) {
        self.complete_pair_waiters(outcome.completions);
        self.apply_pairing_events(outcome.events);
    }

    /// rendezvous 对端表与 store 同步;subscribe=true 时已连接
    /// 则立即重订阅(Dart onPeersChanged → subscribePeers)。
    fn sync_rendezvous_peers(self: &Arc<Self>, subscribe: bool) {
        let Some(rv) = &self.rendezvous else { return };
        let peers: Vec<(String, String)> = self
            .store
            .all_peers()
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.device_id, p.token))
            .collect();
        let outcome = {
            let mut client = rv.client.lock().unwrap();
            client.set_peers(peers);
            // 回退令牌:进行中的邀请/应答令牌(受邀方应答解密)。
            client.set_fallback_token(
                self.pairing
                    .pending_remote_offer_token()
                    .or_else(|| self.pairing.pending_delivery_token()),
            );
            if subscribe && client.is_connected() {
                Some(client.subscribe_peers())
            } else {
                None
            }
        };
        if let Some(outcome) = outcome {
            self.apply_rendezvous_outcome(outcome);
        }
    }
}

// ------------------------------------------------------------ 链路注册

impl Inner {
    /// 注册一条活链路:发 Hello+资料(sync link_up),补发挂起的
    /// 解绑通知。返回链路 id 与活性计时句柄。
    fn register_link(
        self: &Arc<Self>,
        peer_id: &str,
        sender: LinkSender,
        outgoing: bool,
        remote_ip: Option<IpAddr>,
    ) -> (u64, Arc<AtomicI64>) {
        let id = self.next_link_id.fetch_add(1, Ordering::Relaxed) + 1;
        let last_recv = Arc::new(AtomicI64::new(now_ms()));
        {
            let mut links = self.links.lock().unwrap();
            links.entry(peer_id.to_string()).or_default().push(Link {
                id,
                sender,
                outgoing,
                remote_ip,
                last_recv_ms: last_recv.clone(),
            });
        }
        if let Ok(outcome) = self.sync.link_up(peer_id) {
            self.apply_sync_outcome(outcome);
        }
        self.flush_unpair_outbox_for(peer_id);
        (id, last_recv)
    }

    /// 注销链路;该对端无活链路时 sync link_down(在途转 queued)。
    fn unregister_link(self: &Arc<Self>, peer_id: &str, link_id: u64) {
        let empty = {
            let mut links = self.links.lock().unwrap();
            match links.get_mut(peer_id) {
                Some(list) => {
                    list.retain(|l| l.id != link_id);
                    if list.is_empty() {
                        links.remove(peer_id);
                        true
                    } else {
                        false
                    }
                }
                None => true,
            }
        };
        if empty && !self.shutdown.load(Ordering::Relaxed) {
            if let Ok(outcome) = self.sync.link_down(peer_id) {
                self.apply_sync_outcome(outcome);
            }
        }
    }

    /// 强断某对端全部链路与连出会话(解绑/半开清扫用,对应 Dart
    /// `forceDisconnect`)。连出会话线程靠 generation 作废退出;
    /// 之后发现宣告/复活扫描会按新地址重新建连(已解绑则 peer
    /// 行已删,ensure_session 直接放弃)。
    fn force_disconnect(self: &Arc<Self>, peer_id: &str) {
        // 1) 连出会话:作废 generation 并关 Client。
        let client = {
            let mut sessions = self.sessions.lock().unwrap();
            match sessions.get_mut(peer_id) {
                Some(s) => {
                    s.generation += 1;
                    s.busy = false;
                    s.fails = 0;
                    s.gave_up = false;
                    s.fatal = false;
                    s.client.take()
                }
                None => None,
            }
        };
        if let Some(client) = client {
            if let Some(client) = client.lock().unwrap().take() {
                client.shutdown();
            }
        }
        // 2) 全部活链路关闭并注销(只发一次 link_down)。
        let removed: Vec<Link> = self
            .links
            .lock()
            .unwrap()
            .remove(peer_id)
            .unwrap_or_default();
        let had_links = !removed.is_empty();
        for link in removed {
            link.sender.close();
        }
        if had_links && !self.shutdown.load(Ordering::Relaxed) {
            if let Ok(outcome) = self.sync.link_down(peer_id) {
                self.apply_sync_outcome(outcome);
            }
        }
    }

    /// 入向信封统一处理(连出/连入/邮箱三路共用)。
    fn handle_incoming_bytes(self: &Arc<Self>, peer_id: &str, bytes: &[u8]) {
        match self.sync.handle_incoming_bytes(peer_id, bytes) {
            Ok(outcome) => self.apply_sync_outcome(outcome),
            Err(e) => {
                // 未知对端/畸形信封:丢弃不断链(Dart 同口径:
                // _handleIncoming 抛错由流 onError 吞掉)。
                eprintln!("llcore engine: incoming from {peer_id} dropped: {e}");
            }
        }
    }

    /// 链路建立时补发挂起的解绑通知(对端当时离线)。
    fn flush_unpair_outbox_for(self: &Arc<Self>, peer_id: &str) {
        let pending = self.store.unpair_outbox().unwrap_or_default();
        for entry in pending {
            if entry.device_id != peer_id {
                continue;
            }
            if self.store.get_peer(peer_id).ok().flatten().is_some() {
                // 已重新配对:旧通知作废清箱。
                let _ = self.store.clear_unpair_notice(peer_id);
                continue;
            }
            if let Ok(outcome) = self.sync.send_unpair_notice(peer_id) {
                let delivered = self.deliver_outgoing(outcome.outgoing);
                if delivered.iter().all(|d| *d) {
                    let _ = self.store.clear_unpair_notice(peer_id);
                }
            }
        }
    }
}

// ------------------------------------------------------------ 连出会话

impl Inner {
    fn ensure_session_for_peer(self: &Arc<Self>, peer: &Peer) {
        if let (Some(host), Some(port)) = (&peer.last_host, peer.last_port) {
            if !host.is_empty() && port > 0 {
                self.ensure_session(&peer.device_id, host, port as i32);
            }
        }
    }

    /// 确保到对端的连出会话在跑(对应 Dart `ensureSession`):
    /// 建连中/已连且地址未变不重建;地址变化则换代重拨;
    /// gave_up 后新地址或显式调用可复活。
    fn ensure_session(self: &Arc<Self>, peer_id: &str, host: &str, port: i32) {
        if self.shutdown.load(Ordering::Relaxed) || host.is_empty() || port <= 0 {
            return;
        }
        if self.store.get_peer(peer_id).ok().flatten().is_none() {
            return;
        }
        let (generation, old_client) = {
            let mut sessions = self.sessions.lock().unwrap();
            let state = sessions
                .entry(peer_id.to_string())
                .or_insert_with(|| SessionState::new(host.to_string(), port));
            if state.busy && state.host == host && state.port == port {
                return;
            }
            if state.fatal && state.host == host && state.port == port {
                // 对端已解绑(unauthenticated):同地址不再重试,
                // 等重新配对/地址变化。
                return;
            }
            let addr_changed = state.host != host || state.port != port;
            state.host = host.to_string();
            state.port = port;
            state.generation += 1;
            state.busy = true;
            state.fatal = false;
            if addr_changed || state.gave_up {
                state.fails = 0;
                state.gave_up = false;
            }
            (state.generation, state.client.take())
        };
        // 换代:关旧连接,旧线程见 generation 不符自退。
        if let Some(client) = old_client {
            if let Some(client) = client.lock().unwrap().take() {
                client.shutdown();
            }
        }
        let inner = self.clone();
        let peer_id = peer_id.to_string();
        std::thread::spawn(move || inner.session_thread(&peer_id, generation));
    }

    fn session_current(&self, peer_id: &str, generation: u64) -> bool {
        !self.shutdown.load(Ordering::Relaxed)
            && self
                .sessions
                .lock()
                .unwrap()
                .get(peer_id)
                .map(|s| s.generation == generation)
                .unwrap_or(false)
    }

    /// 连出会话线程:拨号 → Channel 双向流 → 心跳/收信封;
    /// 断开退避重连(1s 起翻倍封顶 30s),连续 3 次没收到任何
    /// 信封则放弃等发现层复活;unauthenticated 为终态。
    fn session_thread(self: &Arc<Self>, peer_id: &str, generation: u64) {
        let mut backoff_ms: i64 = 1_000;
        loop {
            if !self.session_current(peer_id, generation) {
                break;
            }
            let Some(peer) = self.store.get_peer(peer_id).ok().flatten() else {
                break;
            };
            let (host, port) = {
                let sessions = self.sessions.lock().unwrap();
                match sessions.get(peer_id) {
                    Some(s) => (s.host.clone(), s.port),
                    None => break,
                }
            };
            let attempt = self.session_attempt(peer_id, generation, &peer, &host, port);
            match attempt {
                SessionAttempt::GotData => {
                    // 曾真正连上:失败计数与退避复位后重连。
                    backoff_ms = 1_000;
                    if let Some(s) = self.sessions.lock().unwrap().get_mut(peer_id) {
                        if s.generation == generation {
                            s.fails = 0;
                        }
                    }
                }
                SessionAttempt::NoData => {
                    let gave_up = {
                        let mut sessions = self.sessions.lock().unwrap();
                        match sessions.get_mut(peer_id) {
                            Some(s) if s.generation == generation => {
                                s.fails += 1;
                                if s.fails >= 3 {
                                    s.gave_up = true;
                                }
                                s.gave_up
                            }
                            _ => true,
                        }
                    };
                    if gave_up {
                        break;
                    }
                }
                SessionAttempt::Fatal => {
                    if let Some(s) = self.sessions.lock().unwrap().get_mut(peer_id) {
                        if s.generation == generation {
                            s.fatal = true;
                        }
                    }
                    break;
                }
                SessionAttempt::Stale => break,
            }
            if !sleep_interruptible(self, backoff_ms, Some((peer_id, generation))) {
                break;
            }
            backoff_ms = (backoff_ms * 2).min(30_000);
        }
        if let Some(s) = self.sessions.lock().unwrap().get_mut(peer_id) {
            if s.generation == generation {
                s.busy = false;
                s.client = None;
            }
        }
    }

    fn session_attempt(
        self: &Arc<Self>,
        peer_id: &str,
        generation: u64,
        peer: &Peer,
        host: &str,
        port: i32,
    ) -> SessionAttempt {
        let client = match Client::connect_host(host, port as u16, Some(&peer.cert_fingerprint)) {
            Ok(c) => c,
            Err(_) => return SessionAttempt::NoData,
        };
        let client_handle = Arc::new(Mutex::new(Some(client)));
        {
            let mut sessions = self.sessions.lock().unwrap();
            match sessions.get_mut(peer_id) {
                Some(s) if s.generation == generation => {
                    s.client = Some(client_handle.clone());
                }
                _ => {
                    if let Some(c) = client_handle.lock().unwrap().take() {
                        c.shutdown();
                    }
                    return SessionAttempt::Stale;
                }
            }
        }
        let call = {
            let guard = client_handle.lock().unwrap();
            match guard.as_ref() {
                Some(c) => c.call(
                    PATH_SYNC_CHANNEL,
                    &auth_metadata(&self.device_id(), &peer.token),
                ),
                None => Err(Error::Io("client closed".into())),
            }
        };
        let call = match call {
            Ok(c) => c,
            Err(_) => {
                self.close_session_client(peer_id, generation, &client_handle);
                return SessionAttempt::NoData;
            }
        };
        let sender = call.sender();
        let (link_id, last_recv) = self.register_link(
            peer_id,
            LinkSender::Client(sender.clone()),
            true,
            host.parse::<IpAddr>().ok(),
        );
        let mut got_data = false;
        let mut fatal = false;
        let mut last_heartbeat = now_ms();
        loop {
            if !self.session_current(peer_id, generation) {
                break;
            }
            match call.recv_timeout(Duration::from_millis(500)) {
                Ok(Some(Recv::Message(bytes))) => {
                    got_data = true;
                    last_recv.store(now_ms(), Ordering::Relaxed);
                    self.handle_incoming_bytes(peer_id, &bytes);
                }
                Ok(Some(Recv::End(status))) => {
                    fatal = status.code == code::UNAUTHENTICATED;
                    break;
                }
                Ok(None) => {
                    if now_ms() - last_heartbeat >= self.heartbeat_interval_ms {
                        last_heartbeat = now_ms();
                        let env = Envelope {
                            id: uuid_v4().unwrap_or_default(),
                            payload: Some(Payload::Heartbeat(Heartbeat {
                                at_ms: now_ms(),
                                reply: false,
                                present: 0,
                                unknown: Vec::new(),
                            })),
                            present: 0,
                            unknown: Vec::new(),
                        };
                        if sender.send(&env.encode()).is_err() {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        self.unregister_link(peer_id, link_id);
        self.close_session_client(peer_id, generation, &client_handle);
        if !self.session_current(peer_id, generation) {
            return SessionAttempt::Stale;
        }
        if fatal {
            SessionAttempt::Fatal
        } else if got_data {
            SessionAttempt::GotData
        } else {
            SessionAttempt::NoData
        }
    }

    fn close_session_client(
        &self,
        peer_id: &str,
        generation: u64,
        handle: &Arc<Mutex<Option<Client>>>,
    ) {
        if let Some(s) = self.sessions.lock().unwrap().get_mut(peer_id) {
            if s.generation == generation {
                s.client = None;
            }
        }
        if let Some(client) = handle.lock().unwrap().take() {
            client.shutdown();
        }
    }
}

enum SessionAttempt {
    GotData,
    NoData,
    Fatal,
    Stale,
}

// ------------------------------------------------------------ 服务端分发

struct EngineHandler {
    inner: Arc<Inner>,
}

impl Handler for EngineHandler {
    fn handle(&self, call: IncomingCall) {
        let inner = &self.inner;
        match call.path.as_str() {
            PATH_SYNC_CHANNEL => inner.serve_sync_channel(call),
            PATH_PAIR_REQUEST
            | PATH_PAIR_CONFIRM
            | PATH_PAIR_WITH_TAP
            | PATH_PAIR_DELIVER_ANSWER
            | PATH_PAIR_UNPAIR
            | PATH_PAIR_CANCEL => inner.serve_pairing_rpc(call),
            PATH_TRANSFER_FETCH_FILE => inner.serve_fetch_file(call),
            PATH_TRANSFER_SEND_FILE => {
                // 推送式传输保留:与 Dart 一样未实现,统一拉取式。
                call.finish(GrpcStatus::new(
                    code::UNIMPLEMENTED,
                    "push transfer not used; pull via FetchFile",
                ));
            }
            _ => call.finish(GrpcStatus::new(code::UNIMPLEMENTED, "unknown method")),
        }
    }
}

impl Inner {
    /// 应用层鉴权(对应 Dart `Auth.verify`):metadata 令牌必须
    /// 属于已配对设备且与 device_id 匹配。
    fn verify_auth(&self, metadata: &[(String, String)]) -> Option<Peer> {
        let device_id = metadata_get(metadata, META_DEVICE_ID)?;
        let token = metadata_get(metadata, META_TOKEN)?;
        let peer = self.store.get_peer(device_id).ok().flatten()?;
        if constant_time_equals(&peer.token, token) {
            Some(peer)
        } else {
            None
        }
    }

    /// SyncService.Channel 服务端:鉴权 → 注册链路(Hello 先行)
    /// → 入向信封喂 sync,产出经 deliver 回投(可能走更新的链路)。
    fn serve_sync_channel(self: &Arc<Self>, call: IncomingCall) {
        let Some(peer) = self.verify_auth(&call.metadata) else {
            call.finish(GrpcStatus::new(code::UNAUTHENTICATED, "invalid token"));
            return;
        };
        let peer_id = peer.device_id.clone();
        let remote_ip = call.peer_addr.map(|a| a.ip());
        let call = Arc::new(call);
        let (link_id, last_recv) = self.register_link(
            &peer_id,
            LinkSender::Server(call.clone()),
            false,
            remote_ip,
        );
        while let Some(bytes) = call.recv() {
            last_recv.store(now_ms(), Ordering::Relaxed);
            self.handle_incoming_bytes(&peer_id, &bytes);
            if self.shutdown.load(Ordering::Relaxed) {
                break;
            }
        }
        self.unregister_link(&peer_id, link_id);
    }

    /// PairingService 一元 RPC 分发到 pairing 状态机。
    fn serve_pairing_rpc(self: &Arc<Self>, call: IncomingCall) {
        let host = call
            .peer_addr
            .map(|a| a.ip().to_string())
            .unwrap_or_default();
        let Some(bytes) = call.recv() else {
            call.finish(GrpcStatus::new(code::INVALID_ARGUMENT, "missing request"));
            return;
        };
        let now = now_ms();
        match call.path.as_str() {
            PATH_PAIR_REQUEST => {
                let request = match PairRequest::decode(&bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        return call
                            .finish(GrpcStatus::new(code::INVALID_ARGUMENT, "bad PairRequest"))
                    }
                };
                match self.pairing.on_pair_request(&request, &host, now) {
                    Ok(RequestOutcome::Rejected {
                        response,
                        completions,
                    }) => {
                        self.complete_pair_waiters(completions);
                        let _ = call.send(&response.encode());
                    }
                    Ok(RequestOutcome::Pending {
                        event,
                        completions,
                        events,
                    }) => {
                        self.complete_pair_waiters(completions);
                        // 先登记等待者再上报事件:上层 respond 可能
                        // 在事件消费后立即发生,不能丢完成响应。
                        let (tx, rx) = mpsc::channel::<PairResponse>();
                        self.pair_waiters
                            .lock()
                            .unwrap()
                            .insert(event.request_id.clone(), tx);
                        self.apply_pairing_events(events);
                        // 挂起等用户批准/respond/取消/超时 tick 完成。
                        let wait_ms = (event.deadline_ms - now_ms()).max(0) + 2_000;
                        let response = match rx.recv_timeout(Duration::from_millis(wait_ms as u64))
                        {
                            Ok(resp) => resp,
                            Err(_) => {
                                // 超时清扫产出拒绝完成(经 waiter 回送)。
                                let outcome = self.pairing.tick(now_ms());
                                self.apply_resolve_outcome(outcome);
                                rx.recv_timeout(Duration::from_millis(500)).unwrap_or(
                                    PairResponse {
                                        accepted: false,
                                        message: "rejected or timeout".into(),
                                        ..PairResponse::default()
                                    },
                                )
                            }
                        };
                        self.pair_waiters.lock().unwrap().remove(&event.request_id);
                        let _ = call.send(&response.encode());
                    }
                    Err(e) => {
                        call.finish(GrpcStatus::new(code::INTERNAL, e.to_string()));
                        return;
                    }
                }
            }
            PATH_PAIR_CONFIRM => {
                let request = match PairConfirmRequest::decode(&bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        return call.finish(GrpcStatus::new(
                            code::INVALID_ARGUMENT,
                            "bad PairConfirmRequest",
                        ))
                    }
                };
                match self.pairing.on_confirm_pair(&request, now) {
                    Ok(outcome) => {
                        let _ = call.send(&outcome.response.encode());
                        self.apply_pairing_events(outcome.events);
                    }
                    Err(e) => {
                        call.finish(GrpcStatus::new(code::INTERNAL, e.to_string()));
                        return;
                    }
                }
            }
            PATH_PAIR_WITH_TAP => {
                let request = match pairing::TapPairRequest::decode(&bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        return call.finish(GrpcStatus::new(
                            code::INVALID_ARGUMENT,
                            "bad TapPairRequest",
                        ))
                    }
                };
                match self.pairing.on_pair_with_tap(&request, &host, now) {
                    Ok(outcome) => {
                        let _ = call.send(&outcome.response.encode());
                        self.apply_pairing_events(outcome.events);
                    }
                    Err(e) => {
                        call.finish(GrpcStatus::new(code::INTERNAL, e.to_string()));
                        return;
                    }
                }
            }
            PATH_PAIR_DELIVER_ANSWER => {
                let request = match pairing::DeliverAnswerRequest::decode(&bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        return call.finish(GrpcStatus::new(
                            code::INVALID_ARGUMENT,
                            "bad DeliverAnswerRequest",
                        ))
                    }
                };
                let outcome = self.pairing.on_deliver_answer(&request, now);
                let _ = call.send(&outcome.response.encode());
                self.apply_pairing_events(outcome.events);
            }
            PATH_PAIR_CANCEL => {
                let request = match pairing::PairCancelRequest::decode(&bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        return call.finish(GrpcStatus::new(
                            code::INVALID_ARGUMENT,
                            "bad PairCancelRequest",
                        ))
                    }
                };
                let outcome = self.pairing.on_cancel_pair(&request, now);
                if let Some(completion) = outcome.completion {
                    self.complete_pair_waiters(vec![completion]);
                }
                let _ = call.send(&outcome.response.encode());
            }
            PATH_PAIR_UNPAIR => {
                let request = match UnpairRequest::decode(&bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        return call
                            .finish(GrpcStatus::new(code::INVALID_ARGUMENT, "bad UnpairRequest"))
                    }
                };
                let caller_id = metadata_get(&call.metadata, META_DEVICE_ID);
                let caller_token = metadata_get(&call.metadata, META_TOKEN);
                match self.pairing.on_unpair(&request, caller_id, caller_token) {
                    Ok(UnpairOutcome::Done { response, events }) => {
                        let _ = call.send(&response.encode());
                        self.apply_pairing_events(events);
                    }
                    Ok(UnpairOutcome::Unauthorized) => {
                        call.finish(GrpcStatus::new(code::UNAUTHENTICATED, "invalid token"));
                        return;
                    }
                    Ok(UnpairOutcome::DeviceMismatch) => {
                        call.finish(GrpcStatus::new(code::PERMISSION_DENIED, "device mismatch"));
                        return;
                    }
                    Err(e) => {
                        call.finish(GrpcStatus::new(code::INTERNAL, e.to_string()));
                        return;
                    }
                }
            }
            _ => unreachable!(),
        }
        call.finish(GrpcStatus::ok());
    }

    /// 发送侧供源进度上报(gRPC FetchFile 路径):此前该路径
    /// 零进度事件,发送方 UI 只能靠提交期 Done 事件,事件
    /// 被壳错过/清掉后最后一个文件长期显示 0%,发下一个
    /// 文件刷新列表才恢复。现逐帧 running + 终态 done/
    /// failed,与信封供源(ACK 进度)同口径。
    fn emit_serve_progress(
        &self,
        peer_id: &str,
        file_id: &str,
        total: u64,
        done: u64,
        state: crate::transfer::ProgressState,
        error: Option<String>,
    ) {
        let msg = self
            .store
            .find_message_by_file_id(file_id, Some(&self.device_id()))
            .ok()
            .flatten()
            .or_else(|| {
                self.store
                    .find_message_by_file_id(file_id, None)
                    .ok()
                    .flatten()
            });
        self.emit(EngineEvent::Transfer(TransferEvent::Progress(
            crate::transfer::TransferProgress {
                file_id: file_id.to_string(),
                msg_id: msg.as_ref().map(|m| m.msg_id.clone()).unwrap_or_default(),
                peer_id: peer_id.to_string(),
                file_name: msg
                    .as_ref()
                    .and_then(|m| m.file_name.clone())
                    .unwrap_or_default(),
                total_bytes: total,
                done_bytes: done.min(total.max(done)),
                direction: crate::transfer::Direction::Send,
                state,
                error,
                via: "grpc",
                bytes_per_sec: 0,
            },
        )));
    }

    /// TransferService.FetchFile 服务端:鉴权后按 offset 流式
    /// 回 FileChunk(data) 1MiB 分帧(对应 Dart `fetchFile`)。
    fn serve_fetch_file(self: &Arc<Self>, call: IncomingCall) {
        let Some(peer) = self.verify_auth(&call.metadata) else {
            call.finish(GrpcStatus::new(code::UNAUTHENTICATED, "invalid token"));
            return;
        };
        let peer_id = peer.device_id.clone();
        let Some(bytes) = call.recv() else {
            call.finish(GrpcStatus::new(code::INVALID_ARGUMENT, "missing request"));
            return;
        };
        let request = match decode_fetch_request(&bytes) {
            Ok(r) => r,
            Err(_) => {
                call.finish(GrpcStatus::new(code::INVALID_ARGUMENT, "bad FetchRequest"));
                return;
            }
        };
        let Some(path) = self.find_sent_file(&request.file_id) else {
            call.finish(GrpcStatus::new(code::NOT_FOUND, "unknown file_id"));
            return;
        };
        let serve_path = match self.plaintext_for(&path) {
            Ok(p) => p,
            Err(e) => {
                call.finish(GrpcStatus::new(code::FAILED_PRECONDITION, e.to_string()));
                return;
            }
        };
        let mut file = match fs::File::open(&serve_path) {
            Ok(f) => f,
            Err(_) => {
                call.finish(GrpcStatus::new(
                    code::FAILED_PRECONDITION,
                    "file no longer exists",
                ));
                return;
            }
        };
        use std::io::{Seek, SeekFrom};
        if request.offset > 0 && file.seek(SeekFrom::Start(request.offset as u64)).is_err() {
            call.finish(GrpcStatus::new(code::INTERNAL, "seek failed"));
            return;
        }
        let total = file.metadata().map(|m| m.len()).unwrap_or(0);
        let start = (request.offset.max(0) as u64).min(total);
        self.emit(EngineEvent::Transfer(TransferEvent::ServeStarted {
            peer_id: peer_id.clone(),
            file_id: request.file_id.clone(),
            offset: start,
            total_bytes: total,
        }));
        self.emit_serve_progress(
            &peer_id,
            &request.file_id,
            total,
            start,
            crate::transfer::ProgressState::Running,
            None,
        );
        let mut sent = start;
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if call.send(&encode_file_chunk_data(&buf[..n])).is_err() {
                        self.emit_serve_progress(
                            &peer_id,
                            &request.file_id,
                            total,
                            sent,
                            crate::transfer::ProgressState::Failed,
                            Some("peer disconnected during fetch".to_string()),
                        );
                        self.emit(EngineEvent::Transfer(TransferEvent::ServeAborted {
                            peer_id: peer_id.clone(),
                            file_id: request.file_id.clone(),
                            reason: crate::transfer::TransferFailReason::Undelivered,
                        }));
                        return;
                    }
                    sent += n as u64;
                    self.emit_serve_progress(
                        &peer_id,
                        &request.file_id,
                        total,
                        sent,
                        crate::transfer::ProgressState::Running,
                        None,
                    );
                }
                Err(e) => {
                    self.emit_serve_progress(
                        &peer_id,
                        &request.file_id,
                        total,
                        sent,
                        crate::transfer::ProgressState::Failed,
                        Some(e.to_string()),
                    );
                    call.finish(GrpcStatus::new(code::INTERNAL, e.to_string()));
                    return;
                }
            }
        }
        // 终态完成事件:doneBytes=total(100%),壳据此收尾
        // 进度条,不依赖下一次发送/列表刷新。空文件同样发。
        self.emit_serve_progress(
            &peer_id,
            &request.file_id,
            total,
            total,
            crate::transfer::ProgressState::Done,
            None,
        );
        self.emit(EngineEvent::Transfer(TransferEvent::ServeFinished {
            peer_id: peer_id.clone(),
            file_id: request.file_id.clone(),
            total_bytes: total,
        }));
        call.finish(GrpcStatus::ok());
    }

    /// 供源文件定位(对应 Dart `_findSentFile`):自己发的 →
    /// 我的设备发的 → 群里已下载完成的。
    fn find_sent_file(&self, file_id: &str) -> Option<PathBuf> {
        let my_id = self.device_id();
        if let Ok(Some(msg)) = self.store.find_message_by_file_id(file_id, Some(&my_id)) {
            if let Some(path) = msg.file_path {
                return Some(PathBuf::from(path));
            }
        }
        if let Ok(self_peers) = self.store.self_peers() {
            for peer in self_peers {
                if let Ok(Some(msg)) = self
                    .store
                    .find_message_by_file_id(file_id, Some(&peer.device_id))
                {
                    if let Some(path) = msg.file_path {
                        return Some(PathBuf::from(path));
                    }
                }
            }
        }
        if let Ok(Some(msg)) = self.store.find_message_by_file_id(file_id, None) {
            if msg.file_state == Message::FILE_STATE_DONE {
                if let Some(path) = msg.file_path {
                    return Some(PathBuf::from(path));
                }
            }
        }
        None
    }

    /// vault 密文供源前解密到缓存(对应 Dart `_plaintextFor`)。
    fn plaintext_for(&self, path: &Path) -> Result<PathBuf> {
        let is_enc = path
            .to_string_lossy()
            .ends_with(crate::transfer::VAULT_ENC_EXT);
        if !is_enc {
            return Ok(path.to_path_buf());
        }
        // 旧 .llenc 文件即使当前未开落盘加密也要能解密供源:
        // vault.key 存在即打开,不把密文当明文发出。
        let vault = match &self.vault {
            Some(vault) => vault.clone(),
            None => {
                if !self.data_dir.join("vault.key").exists() {
                    return Err(Error::Arg(
                        "vault key missing for encrypted file",
                    ));
                }
                Arc::new(crate::crypto::FileVault::open(&self.data_dir)?)
            }
        };
        let cache_dir = self.data_dir.join("vault-cache");
        fs::create_dir_all(&cache_dir)?;
        let base = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        let base = base
            .strip_suffix(crate::transfer::VAULT_ENC_EXT)
            .unwrap_or(&base)
            .to_string();
        // 缓存名带源路径哈希防同名串文件(Dart srv-<hash>-<base>)。
        let hash = hex_encode(&llcrypto::sha256(path.to_string_lossy().as_bytes()));
        let cache = cache_dir.join(format!("srv-{}-{}", &hash[..12], base));
        // 缓存复用:此前每次 FetchFile 都整文件重新解密
        // (大文件 CPU+IO 全量重做,断点续传/多端拉取尤甚)。
        // 缓存不旧于密文且大小与 v2 头明文长一致才复用;
        // v1 无总长时以 mtime 为准。
        let enc_meta = fs::metadata(path).ok();
        let cache_fresh = match (enc_meta.as_ref(), fs::metadata(&cache).ok()) {
            (Some(enc), Some(cached)) => {
                let not_older = match (enc.modified().ok(), cached.modified().ok()) {
                    (Some(enc_mtime), Some(cache_mtime)) => cache_mtime >= enc_mtime,
                    _ => false,
                };
                not_older
                    && crate::crypto::vault_plaintext_len(path)
                        .map(|total| cached.len() == total)
                        .unwrap_or(true)
            }
            _ => false,
        };
        if !cache_fresh {
            vault.decrypt_file(path, &cache)?;
        }
        Ok(cache)
    }

    /// 信封供源前确保源已注册(重启后源表丢失时按 store 反查)。
    fn ensure_source(&self, file_id: &str) {
        let has = self.transfer.lock().unwrap().has_source(file_id);
        if has {
            return;
        }
        if let Some(path) = self.find_sent_file(file_id) {
            if let Ok(plain) = self.plaintext_for(&path) {
                self.transfer
                    .lock()
                    .unwrap()
                    .register_source(file_id.to_string(), Arc::new(PathSource::new(plain)));
            }
        }
    }
}

// ------------------------------------------------------------ 文件接收

impl Inner {
    /// 收件最终路径(对应 Dart `_finalPathFor`):
    /// <inbox>/<设备名_ab12cd>/images|videos|voice|files/<文件名>。
    fn final_path_for(&self, msg: &Message) -> PathBuf {
        let owner = if let Some(group_id) = msg.conv_id.strip_prefix("g:") {
            let name = self
                .store
                .get_group(group_id)
                .ok()
                .flatten()
                .map(|g| g.name)
                .unwrap_or_else(|| group_id.to_string());
            format!("group-{}", sanitize(&name))
        } else {
            let my_id = self.device_id();
            let parts: Vec<&str> = msg.conv_id.split(':').collect();
            let other = if parts.len() > 1 && parts[0] == my_id {
                parts[parts.len() - 1]
            } else {
                parts[0]
            };
            let peer_name = self
                .store
                .get_peer(other)
                .ok()
                .flatten()
                .map(|p| p.device_name)
                .unwrap_or_else(|| "peer".into());
            let suffix: String = other.chars().take(6).collect();
            format!("{}_{}", sanitize(&peer_name), suffix)
        };
        let kind_dir = match msg.kind {
            Message::KIND_IMAGE => "images",
            Message::KIND_VIDEO => "videos",
            Message::KIND_VOICE => "voice",
            _ => "files",
        };
        let safe_name = sanitize(
            msg.file_name
                .as_deref()
                .or(msg.file_id.as_deref())
                .unwrap_or("file"),
        );
        self.inbox_dir.join(owner).join(kind_dir).join(safe_name)
    }

    fn part_path_for(&self, file_id: &str) -> PathBuf {
        self.inbox_dir.join(format!("{}.part", sanitize(file_id)))
    }

    /// 拉取文件(对应 Dart `receiveFile`):已完成不重拉;群文件
    /// 多源逐个尝试;1:1 走 gRPC FetchFile,传输失败回退信封。
    /// 阻塞执行,调用方负责放线程(自动接受路径已 spawn)。
    fn receive_file(self: &Arc<Self>, peer_id: &str, msg: &Message) {
        if self.shutdown.load(Ordering::Relaxed) {
            return;
        }
        let Some(file_id) = msg.file_id.clone() else {
            return;
        };
        let current_state = self
            .store
            .get_message(&msg.msg_id)
            .ok()
            .flatten()
            .map(|m| m.file_state)
            .unwrap_or(msg.file_state);
        if current_state == Message::FILE_STATE_DONE {
            return;
        }
        // 同 file 并发拉取去重(信封双路投递会重复触发)。
        {
            let mut receiving = self.grpc_receiving.lock().unwrap();
            if !receiving.insert(file_id.clone()) {
                return;
            }
        }
        self.cancelled_receives.lock().unwrap().remove(&file_id);
        if let Some(group_id) = msg.conv_id.strip_prefix("g:") {
            let mut candidates = vec![peer_id.to_string()];
            if let Ok(members) = self.store.group_recipients(group_id) {
                for member in members {
                    if member != peer_id && self.sync.is_online(&member) {
                        candidates.push(member);
                    }
                }
            }
            for candidate in candidates {
                self.receive_from(&candidate, msg);
                let state = self
                    .store
                    .get_message(&msg.msg_id)
                    .ok()
                    .flatten()
                    .map(|m| m.file_state);
                if state == Some(Message::FILE_STATE_DONE) {
                    break;
                }
                if state == Some(Message::FILE_STATE_FAILED) {
                    let _ = self.store.update_file_state(
                        &msg.msg_id,
                        Message::FILE_STATE_PENDING,
                        None,
                    );
                }
            }
        } else {
            self.receive_from(peer_id, msg);
        }
        self.grpc_receiving.lock().unwrap().remove(&file_id);
    }

    fn receive_from(self: &Arc<Self>, peer_id: &str, msg: &Message) {
        let Some(peer) = self.store.get_peer(peer_id).ok().flatten() else {
            return;
        };
        let (Some(host), Some(port)) = (peer.last_host.clone(), peer.last_port) else {
            // 无 gRPC 可达地址 → 信封式拉取。
            self.receive_via_envelope(peer_id, msg);
            return;
        };
        if host.is_empty() || port <= 0 {
            self.receive_via_envelope(peer_id, msg);
            return;
        }
        match self.receive_via_grpc(&peer, &host, port as u16, msg) {
            Ok(()) => {}
            Err(ReceiveError::Cancelled) => {
                let _ =
                    self.store
                        .update_file_state(&msg.msg_id, Message::FILE_STATE_PENDING, None);
                self.emit_transfer_progress(msg, peer_id, "cancelled", None);
            }
            Err(ReceiveError::Transport(cause)) => {
                // 陈旧地址/指纹不符/停滞:回退信封式,不永久失败。
                eprintln!(
                    "llcore engine: grpc fetch {} failed ({cause}), fallback to envelope",
                    msg.file_id.as_deref().unwrap_or_default()
                );
                self.receive_via_envelope(peer_id, msg);
            }
            Err(ReceiveError::Failed(reason)) => {
                self.fail_receive(msg, peer_id, &reason);
            }
        }
    }

    fn emit_transfer_progress(
        &self,
        msg: &Message,
        peer_id: &str,
        state: &str,
        error: Option<String>,
    ) {
        let total = msg.file_size.unwrap_or(0).max(0) as u64;
        let done = if state == "done" {
            // 完成落盘后 .part 已改名为最终文件,按 .part
            // 大小算会得 0(done 却 0%);终态直接报满。
            total
        } else {
            msg.file_id
                .as_ref()
                .map(|fid| {
                    fs::metadata(self.part_path_for(fid))
                        .map(|m| m.len())
                        .unwrap_or(0)
                })
                .unwrap_or(0)
        };
        let done = if total > 0 { done.min(total) } else { done };
        self.emit(EngineEvent::Transfer(TransferEvent::Progress(
            crate::transfer::TransferProgress {
                file_id: msg.file_id.clone().unwrap_or_default(),
                msg_id: msg.msg_id.clone(),
                peer_id: peer_id.to_string(),
                file_name: msg.file_name.clone().unwrap_or_default(),
                total_bytes: msg.file_size.unwrap_or(0).max(0) as u64,
                done_bytes: done,
                direction: crate::transfer::Direction::Receive,
                state: match state {
                    "done" => crate::transfer::ProgressState::Done,
                    "failed" => crate::transfer::ProgressState::Failed,
                    "cancelled" => crate::transfer::ProgressState::Cancelled,
                    _ => crate::transfer::ProgressState::Running,
                },
                error,
                via: "grpc",
                bytes_per_sec: 0,
            },
        )));
    }

    fn fail_receive(&self, msg: &Message, peer_id: &str, reason: &str) {
        let _ = self
            .store
            .update_file_state(&msg.msg_id, Message::FILE_STATE_FAILED, None);
        self.emit_transfer_progress(msg, peer_id, "failed", Some(reason.to_string()));
    }

    /// gRPC FetchFile 拉取:.part 断点续传、逐帧停滞超时 30s、
    /// 声明大小/整包 SHA 校验、完成落盘(去重领取最终名)。
    fn receive_via_grpc(
        self: &Arc<Self>,
        peer: &Peer,
        host: &str,
        port: u16,
        msg: &Message,
    ) -> std::result::Result<(), ReceiveError> {
        let file_id = msg.file_id.clone().unwrap_or_default();
        let part_path = self.part_path_for(&file_id);
        if let Some(parent) = part_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut offset = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        // 声明大小前置校验:.part 超长永无成功可能,清除并失败。
        if let Some(declared) = msg.file_size {
            if declared < 0 || offset > declared as u64 {
                let _ = fs::remove_file(&part_path);
                return Err(ReceiveError::Failed(format!(
                    "声明文件大小异常(size={declared}, offset={offset}),已清除 .part"
                )));
            }
        }
        let _ = self
            .store
            .update_file_state(&msg.msg_id, Message::FILE_STATE_TRANSFERRING, None);
        let client = Client::connect_host(host, port, Some(&peer.cert_fingerprint))
            .map_err(|e| ReceiveError::Transport(e.to_string()))?;
        let attempt = rand_u32() % 1_000_000 + 1;
        let call = client
            .call(
                PATH_TRANSFER_FETCH_FILE,
                &auth_metadata(&self.device_id(), &peer.token),
            )
            .map_err(|e| ReceiveError::Transport(e.to_string()))?;
        call.send(&encode_fetch_request(&file_id, offset as i64, attempt))
            .map_err(|e| ReceiveError::Transport(e.to_string()))?;
        call.finish_send();
        let mut sink = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)
            .map_err(|e| ReceiveError::Failed(e.to_string()))?;
        let mut received = offset;
        let result = (|| -> std::result::Result<(), ReceiveError> {
            loop {
                if self.cancelled_receives.lock().unwrap().contains(&file_id)
                    || self.shutdown.load(Ordering::Relaxed)
                {
                    return Err(ReceiveError::Cancelled);
                }
                match call.recv_timeout(Duration::from_secs(30)) {
                    Ok(Some(Recv::Message(bytes))) => {
                        let data = decode_file_chunk_data(&bytes)
                            .map_err(|_| ReceiveError::Failed("bad FileChunk".into()))?;
                        if data.is_empty() {
                            continue;
                        }
                        // 入站帧校验:单帧上限 + 累计不超声明。
                        if data.len() > 2 * 1024 * 1024 {
                            return Err(ReceiveError::Failed(format!(
                                "单帧超限: {} > {}",
                                data.len(),
                                2 * 1024 * 1024
                            )));
                        }
                        if let Some(declared) = msg.file_size {
                            if received + data.len() as u64 > declared as u64 {
                                return Err(ReceiveError::Failed(format!(
                                    "接收字节超过声明大小: {received} + {} > {declared}",
                                    data.len()
                                )));
                            }
                        }
                        sink.write_all(&data)
                            .map_err(|e| ReceiveError::Failed(e.to_string()))?;
                        received += data.len() as u64;
                        offset = received;
                        self.emit_transfer_progress(msg, &peer.device_id, "running", None);
                    }
                    Ok(Some(Recv::End(status))) => {
                        if status.is_ok() {
                            return Ok(());
                        }
                        // notFound/failedPrecondition 是业务失败不回退;
                        // 其余(unavailable 等)回退信封。
                        return Err(match status.code {
                            code::NOT_FOUND | code::FAILED_PRECONDITION => {
                                ReceiveError::Failed(status.message)
                            }
                            _ => ReceiveError::Transport(format!(
                                "grpc {}: {}",
                                status.code, status.message
                            )),
                        });
                    }
                    Ok(None) => {
                        return Err(ReceiveError::Transport("stalled".into()));
                    }
                    Err(e) => return Err(ReceiveError::Transport(e.to_string())),
                }
            }
        })();
        let _ = sink.flush();
        drop(sink);
        client.shutdown();
        result?;
        // 截断校验:未收满声明大小不算成功(.part 保留)。
        if let Some(declared) = msg.file_size {
            if received != declared as u64 {
                return Err(ReceiveError::Failed(format!(
                    "接收字节数与声明不符: {received} != {declared}"
                )));
            }
        }
        if let Some(expected) = msg.file_sha256.as_deref().filter(|s| !s.is_empty()) {
            let digest =
                sha256_file_hex(&part_path).map_err(|e| ReceiveError::Failed(e.to_string()))?;
            if digest != expected {
                let _ = fs::remove_file(&part_path);
                return Err(ReceiveError::Failed("sha256 mismatch".into()));
            }
        }
        // 落盘:复用 transfer 的 PartFileSink.finish(去重领取 +
        // vault 加密),与信封路径同一收尾口径。
        let final_path = self.final_path_for(msg);
        let mut part_sink =
            PartFileSink::open(&part_path).map_err(|e| ReceiveError::Failed(e.to_string()))?;
        use crate::transfer::ReceiveSink;
        let stored = part_sink
            .finish(&final_path, self.vault.as_deref(), now_ms())
            .map_err(|e| ReceiveError::Failed(e.to_string()))?;
        let _ = self.store.update_file_state(
            &msg.msg_id,
            Message::FILE_STATE_DONE,
            Some(&stored.to_string_lossy()),
        );
        self.emit_transfer_progress(msg, &peer.device_id, "done", None);
        self.emit(EngineEvent::Transfer(TransferEvent::ReceiveFinished {
            file_id: file_id.clone(),
            msg_id: msg.msg_id.clone(),
            peer_id: peer.device_id.clone(),
            stored_path: stored,
            total_bytes: received,
        }));
        Ok(())
    }

    /// 信封式拉取:transfer 状态机驱动(停滞重试在 tick 线程)。
    fn receive_via_envelope(self: &Arc<Self>, peer_id: &str, msg: &Message) {
        let Some(file_id) = msg.file_id.clone() else {
            return;
        };
        let part_path = self.part_path_for(&file_id);
        let sink = match PartFileSink::open(&part_path) {
            Ok(s) => s,
            Err(e) => {
                self.fail_receive(msg, peer_id, &e.to_string());
                return;
            }
        };
        let final_path = self.final_path_for(msg);
        let Some(req) = ReceiveRequest::from_message(msg, peer_id, final_path, Box::new(sink))
        else {
            return;
        };
        let outcome = {
            let mut transfer = self.transfer.lock().unwrap();
            if self.vault.is_some() {
                transfer.set_vault(self.vault.clone());
            }
            transfer.start_receive(now_ms(), req)
        };
        self.apply_transfer_outcome(outcome);
    }

    /// 启动恢复:transferring/pending 残留按 .part 续传
    /// (对应 Dart `_recoverInterruptedReceives`;对方离线保留
    /// 待传输等上线事件,不强行拉)。
    fn recover_interrupted_receives(self: &Arc<Self>) {
        if !self.auto_accept_files {
            return;
        }
        let my_id = self.device_id();
        let mut seen = HashSet::new();
        for state in [
            Message::FILE_STATE_TRANSFERRING,
            Message::FILE_STATE_PENDING,
        ] {
            let Ok(messages) = self.store.messages_with_file_state(state) else {
                continue;
            };
            for msg in messages {
                if msg.sender_id == my_id || !seen.insert(msg.msg_id.clone()) {
                    continue;
                }
                let is_group = msg.conv_id.starts_with("g:");
                if !is_group {
                    if self.store.get_peer(&msg.sender_id).ok().flatten().is_none() {
                        continue;
                    }
                    if !self.sync.is_online(&msg.sender_id) {
                        continue;
                    }
                }
                let inner = self.clone();
                let sender = msg.sender_id.clone();
                std::thread::spawn(move || inner.receive_file(&sender, &msg));
            }
        }
    }

    fn recover_peer_receives(self: &Arc<Self>, peer_id: &str) {
        if !self.auto_accept_files {
            return;
        }
        let mut seen = HashSet::new();
        for state in [
            Message::FILE_STATE_TRANSFERRING,
            Message::FILE_STATE_PENDING,
        ] {
            let Ok(messages) = self.store.messages_with_file_state(state) else {
                continue;
            };
            for msg in messages {
                if msg.sender_id != peer_id || !seen.insert(msg.msg_id.clone()) {
                    continue;
                }
                let inner = self.clone();
                let peer_id = peer_id.to_string();
                std::thread::spawn(move || inner.receive_file(&peer_id, &msg));
            }
        }
    }
}

enum ReceiveError {
    Cancelled,
    Transport(String),
    Failed(String),
}

// ------------------------------------------------------------ TransferService 编解码
//
// FileChunk / FetchRequest 不在 proto.rs(信封族)内,这里按
// proto/littlelaw.proto 字段号最小编解码:FetchRequest
// {file_id=1 string, offset=2 int64, attempt=3 uint32};
// FileChunk oneof {head=1 FileHead, data=2 bytes}。

struct FetchRequestMsg {
    file_id: String,
    offset: i64,
    #[allow(dead_code)]
    attempt: u32,
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn put_len_delim(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_varint(out, ((field as u64) << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn encode_fetch_request(file_id: &str, offset: i64, attempt: u32) -> Vec<u8> {
    let mut out = Vec::new();
    if !file_id.is_empty() {
        put_len_delim(&mut out, 1, file_id.as_bytes());
    }
    if offset != 0 {
        put_varint(&mut out, (2 << 3) | 0);
        put_varint(&mut out, offset as u64);
    }
    if attempt != 0 {
        put_varint(&mut out, (3 << 3) | 0);
        put_varint(&mut out, attempt as u64);
    }
    out
}

fn encode_file_chunk_data(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 10);
    put_len_delim(&mut out, 2, data);
    out
}

/// 极简 protobuf 字段遍历:handle(field, wire, value_bytes_or_varint)。
fn scan_fields(
    data: &[u8],
    mut handle: impl FnMut(u32, u8, &[u8], u64),
) -> std::result::Result<(), ()> {
    let mut pos = 0usize;
    let read_varint = |pos: &mut usize| -> std::result::Result<u64, ()> {
        let mut result: u64 = 0;
        let mut shift = 0;
        loop {
            if *pos >= data.len() || shift >= 70 {
                return Err(());
            }
            let b = data[*pos];
            *pos += 1;
            result |= ((b & 0x7f) as u64) << shift.min(63);
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    };
    while pos < data.len() {
        let tag = read_varint(&mut pos)?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 7) as u8;
        match wire {
            0 => {
                let v = read_varint(&mut pos)?;
                handle(field, wire, &[], v);
            }
            2 => {
                let len = read_varint(&mut pos)? as usize;
                if pos + len > data.len() {
                    return Err(());
                }
                handle(field, wire, &data[pos..pos + len], 0);
                pos += len;
            }
            5 => {
                if pos + 4 > data.len() {
                    return Err(());
                }
                handle(field, wire, &data[pos..pos + 4], 0);
                pos += 4;
            }
            1 => {
                if pos + 8 > data.len() {
                    return Err(());
                }
                handle(field, wire, &data[pos..pos + 8], 0);
                pos += 8;
            }
            _ => return Err(()),
        }
    }
    Ok(())
}

fn decode_fetch_request(data: &[u8]) -> std::result::Result<FetchRequestMsg, ()> {
    let mut msg = FetchRequestMsg {
        file_id: String::new(),
        offset: 0,
        attempt: 0,
    };
    scan_fields(data, |field, wire, bytes, varint| match (field, wire) {
        (1, 2) => msg.file_id = String::from_utf8_lossy(bytes).into_owned(),
        (2, 0) => msg.offset = varint as i64,
        (3, 0) => msg.attempt = varint as u32,
        _ => {}
    })?;
    Ok(msg)
}

fn decode_file_chunk_data(data: &[u8]) -> std::result::Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    scan_fields(data, |field, wire, bytes, _| {
        if field == 2 && wire == 2 {
            out = bytes.to_vec();
        }
    })?;
    Ok(out)
}

// ------------------------------------------------------------ 发现线程

/// 本机非回环 IPv4 地址(全部网卡,含掩码枚举见
/// discovery_net:unix getifaddrs / Windows GetIpAddrTable)。
pub(crate) fn local_ipv4_addresses() -> Vec<String> {
    discovery_net::local_ipv4_addresses()
}

impl Inner {
    /// UDP 发现线程:绑定 discovery_port(失败降级重试,不阻塞
    /// 引擎),逐网卡组播加入 + 广播宣告,宣告/扫描/过期/回执
    /// 全在此线程串行处理(重放判定依赖报文顺序)。
    ///
    /// 多网卡口径(Windows 发现不了 iOS 的修复):网卡枚举含
    /// 掩码(discovery_net),宣告逐网卡绑定源 IP 发定向广播+
    /// 受限广播+组播,扫描范围按真实掩码;接收同时听监听
    /// socket、0.0.0.0 发送 socket 与各网卡发送 socket 的
    /// 回执。Windows 连接重置(WSAECONNRESET)为瞬时错误
    /// 不丢 socket(另已关 SIO_UDP_CONNRESET,见 discovery_net)。
    fn discovery_thread(
        self: &Arc<Self>,
        discovery_port: u16,
        announce_interval_ms: i64,
        scan_interval_ms: i64,
        extra_targets: Vec<String>,
        include_loopback_scan: bool,
    ) {
        let unicast_only = cfg!(any(target_os = "ios", target_os = "macos"));
        let mut socket: Option<UdpSocket> = None;
        let mut send_socket: Option<UdpSocket> = None;
        let mut iface_sockets = InterfaceSockets::new();
        let mut interfaces: Vec<Ipv4Interface> = discovery_net::local_ipv4_interfaces();
        let mut next_announce = 0i64;
        let mut next_scan = 0i64;
        let mut next_expire = 0i64;
        let mut next_bind_retry = 0i64;
        let mut buf = vec![0u8; 65536];
        {
            let mut tracker = self.discovery.lock().unwrap();
            tracker.note_started(now_ms());
        }
        while !self.shutdown.load(Ordering::Relaxed) {
            let now = now_ms();
            if socket.is_none() && now >= next_bind_retry {
                interfaces = discovery_net::local_ipv4_interfaces();
                match discovery_net::bind_discovery_socket(
                    discovery_port,
                    unicast_only,
                    &interfaces,
                ) {
                    Ok(sock) => {
                        let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
                        // rescan/probe 借此 socket 立即宣告。
                        if let Ok(clone) = sock.try_clone() {
                            *self.discovery_wake.lock().unwrap() = Some(clone);
                        }
                        socket = Some(sock);
                        next_announce = 0;
                        next_scan = 0;
                    }
                    Err(e) => {
                        eprintln!("llcore engine: discovery bind {discovery_port} failed: {e}");
                        next_bind_retry = now + 5_000;
                    }
                }
            }
            if send_socket.is_none() {
                if let Ok(sock) = discovery_net::make_send_socket(None) {
                    let _ = sock.set_nonblocking(true);
                    send_socket = Some(sock);
                }
            }
            // 宣告:逐网卡广播/组播 + extraTargets(unicast_only
            // 平台只发单播目标,与 Dart 一致)。宣告前刷新网卡
            // 集合,换网/插拔网卡后下一周期即跟上。
            if now >= next_announce {
                next_announce = now + announce_interval_ms.max(200);
                interfaces = discovery_net::local_ipv4_interfaces();
                if !unicast_only {
                    iface_sockets.refresh(&interfaces);
                }
                if let Some(send) = &send_socket {
                    self.announce(
                        send,
                        &iface_sockets,
                        &interfaces,
                        discovery_port,
                        &extra_targets,
                        unicast_only,
                    );
                }
            }
            // 子网扫描:逐地址单播宣告,每 32 个停 5ms。
            if now >= next_scan {
                next_scan = now + scan_interval_ms.max(1_000);
                if let Some(send) = &send_socket {
                    self.scan_subnet(
                        send,
                        &iface_sockets,
                        &interfaces,
                        discovery_port,
                        unicast_only,
                        include_loopback_scan,
                    );
                }
            }
            // 过期检测。
            if now >= next_expire {
                next_expire = now + announce_interval_ms.max(200);
                let expired = self.discovery.lock().unwrap().expire_stale(now);
                for device_id in expired {
                    self.emit(EngineEvent::DiscoveryExpired(device_id));
                }
                // 接收看门狗:有已配对设备却长期静默 → 重绑 socket。
                let expect = !self.store.all_peers().unwrap_or_default().is_empty();
                if self.discovery.lock().unwrap().check_watchdog(now, expect) {
                    socket = None;
                    next_bind_retry = 0;
                }
            }
            // 入向报文:监听 socket(单播扫描/广播/组播)+
            // 发送 socket 与各网卡 socket 的回执都收,逐个
            // 排空(上限防单 socket 洪泛饿死其余)。
            let mut handled = false;
            let mut dead_listen = false;
            let mut dead_send = false;
            let mut dead_ifaces: Vec<Ipv4Addr> = Vec::new();
            // 回执发送 socket:优先与来源同网段的网卡 socket。
            let reply_socket = |src: SocketAddr| -> Option<&UdpSocket> {
                if let IpAddr::V4(v4) = src.ip() {
                    if let Some(sock) = iface_sockets.for_target(&interfaces, v4) {
                        return Some(sock);
                    }
                }
                send_socket.as_ref()
            };
            let drain = |sock: &UdpSocket, buf: &mut [u8]| -> std::result::Result<bool, ()> {
                let mut any = false;
                for _ in 0..32 {
                    match sock.recv_from(buf) {
                        Ok((n, src)) => {
                            any = true;
                            let data = buf[..n].to_vec();
                            self.handle_discovery_datagram(
                                &data,
                                src,
                                discovery_port,
                                reply_socket(src),
                            );
                        }
                        Err(e) if discovery_net::is_transient_recv_error(&e) => break,
                        // 非瞬时错误:socket 失聪,标记丢弃重建。
                        // Windows WSAECONNRESET 已在瞬时类,不走这里。
                        Err(_) => return Err(()),
                    }
                }
                Ok(any)
            };
            if let Some(sock) = &socket {
                match drain(sock, &mut buf) {
                    Ok(any) => handled |= any,
                    Err(()) => dead_listen = true,
                }
            }
            if let Some(sock) = &send_socket {
                match drain(sock, &mut buf) {
                    Ok(any) => handled |= any,
                    Err(()) => dead_send = true,
                }
            }
            for sock in iface_sockets.iter() {
                // 网卡 socket 以本地地址标识,死后按 IP 移除。
                let ip = match sock.local_addr() {
                    Ok(addr) => match addr.ip() {
                        IpAddr::V4(v4) => Some(v4),
                        _ => None,
                    },
                    Err(_) => None,
                };
                match drain(sock, &mut buf) {
                    Ok(any) => handled |= any,
                    Err(()) => {
                        if let Some(ip) = ip {
                            dead_ifaces.push(ip);
                        }
                    }
                }
            }
            if dead_listen {
                socket = None;
                next_bind_retry = now_ms() + 300;
            }
            if dead_send {
                send_socket = None;
            }
            for ip in dead_ifaces {
                iface_sockets.drop_socket(ip);
            }
            if !handled {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        self.discovery.lock().unwrap().reset();
        *self.discovery_wake.lock().unwrap() = None;
    }

    fn build_announce_bytes(&self) -> Option<Vec<u8>> {
        let identity = self.identity.lock().unwrap().clone();
        let grpc_port = self.grpc_port.load(Ordering::Relaxed) as i32;
        // 时间戳严格递增:宣告/扫描/回执/手动重扫在同一毫秒
        // 内各建一份时,后到的会被对端按重放丢弃,双向发现
        // 随机缺一腿;单调化后每份都是新报文。
        let ts = loop {
            let last = self.last_announce_ts.load(Ordering::Relaxed);
            let next = now_ms().max(last + 1);
            if self
                .last_announce_ts
                .compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                break next;
            }
        };
        discovery::build_announce(&identity, grpc_port, ts).ok()
    }

    fn announce(
        &self,
        send: &UdpSocket,
        iface_sockets: &InterfaceSockets,
        interfaces: &[Ipv4Interface],
        discovery_port: u16,
        extra_targets: &[String],
        unicast_only: bool,
    ) {
        let Some(data) = self.build_announce_bytes() else {
            return;
        };
        if !unicast_only {
            // 逐网卡绑定源 IP 发定向广播+受限广播+组播:
            // Windows 受限广播/组播只从绑定网卡出,源 IP
            // 必须是 iOS 所在网段的真实地址它才回连得上。
            for step in discovery_net::announce_plan(interfaces, discovery_port) {
                let sock = step
                    .bind
                    .and_then(|ip| iface_sockets.get(ip))
                    .unwrap_or(send);
                discovery_net::udp_send(sock, &data, step.target);
            }
        }
        for target in extra_targets {
            if let Some((host, port)) = discovery::parse_extra_target(target, discovery_port) {
                if let Some(addr) = resolve_udp_target(&host, port) {
                    discovery_net::udp_send(send, &data, addr);
                }
            }
        }
    }

    fn scan_subnet(
        &self,
        send: &UdpSocket,
        iface_sockets: &InterfaceSockets,
        interfaces: &[Ipv4Interface],
        discovery_port: u16,
        unicast_only: bool,
        include_loopback_scan: bool,
    ) {
        let Some(data) = self.build_announce_bytes() else {
            return;
        };
        let ranges =
            discovery_net::scan_ranges(interfaces, unicast_only, include_loopback_scan);
        for (base, host_bits) in ranges {
            // 回环 /8 是 1600 万目标,钳到 /22 窗口防扫描线程
            // 长占,同机多实例靠 extraTargets/回执互发现。
            // 但纯单播平台(iOS/macOS)的 /20 范围绝不能再钳到
            // /22:base 是 /20 基址,再钳只扫其第一个 /22 分区,
            // 本机 IP 不在该分区时连自己网段都扫不到(真机
            // 「发现不到设备」根因),且无广播/组播兜底。
            // 与 Dart 一致:unicast_only 扫满 /20(4094 目标)。
            let cap = if unicast_only { 12 } else { 10 };
            let host_bits = host_bits.min(cap);
            let base = base & (!0u32 << host_bits);
            for (i, target) in discovery::scan_targets(base, host_bits).enumerate() {
                if self.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                let ip = Ipv4Addr::from(target);
                let addr = SocketAddr::from((ip, discovery_port));
                // 同网段网卡 socket 发送:源 IP 正确、回执回
                // 同一 socket;无匹配回退 0.0.0.0 路由选源。
                let sock = iface_sockets.for_target(interfaces, ip).unwrap_or(send);
                discovery_net::udp_send(sock, &data, addr);
                if i % 32 == 31 {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    fn handle_discovery_datagram(
        self: &Arc<Self>,
        data: &[u8],
        src: SocketAddr,
        _discovery_port: u16,
        send_socket: Option<&UdpSocket>,
    ) {
        let host = src.ip().to_string();
        let outcome = {
            let mut tracker = self.discovery.lock().unwrap();
            tracker.handle_datagram(data, &host, src.port(), now_ms())
        };
        let DatagramOutcome::Accepted {
            device, reply_due, ..
        } = outcome
        else {
            return;
        };
        // 回执:单播一份新宣告回来源端点(双向可见,限频在 tracker)。
        if reply_due {
            if let (Some(send), Some(bytes)) = (send_socket, self.build_announce_bytes()) {
                discovery_net::udp_send(send, &bytes, src);
            }
        }
        self.emit(EngineEvent::Discovered(device.clone()));
        // 发现到可信设备 → 刷新地址并确保会话;指纹与信任记录
        // 不一致直接忽略(防冒充已配对身份)。
        if let Ok(Some(peer)) = self.store.get_peer(device.device_id()) {
            if device.info.cert_fingerprint != peer.cert_fingerprint {
                return;
            }
            let _ = self.store.update_peer_seen(
                device.device_id(),
                &device.host,
                device.port as i64,
                now_ms(),
            );
            self.ensure_session(device.device_id(), &device.host, device.port);
        } else if self
            .store
            .unpair_outbox()
            .unwrap_or_default()
            .iter()
            .any(|e| e.device_id == device.device_id())
        {
            // 已解绑但通知没送达:刷新地址并主动拨回补发。
            let _ =
                self.store
                    .update_unpair_host(device.device_id(), &device.host, device.port as i64);
            let inner = self.clone();
            std::thread::spawn(move || inner.flush_unpair_outbox());
        }
    }

    /// 解绑出箱主动拨回补发(对应 Dart `flushUnpairOutbox`):
    /// 本地 peer 行已删,只能用快照地址+指纹+旧令牌拨回去。
    fn flush_unpair_outbox(self: &Arc<Self>) {
        let Ok(plan) = self.pairing.unpair_outbox_plan() else {
            return;
        };
        for entry in plan {
            if self.shutdown.load(Ordering::Relaxed) {
                return;
            }
            let (Some(host), Some(port)) = (entry.last_host.clone(), entry.last_port) else {
                continue;
            };
            if host.is_empty() || port <= 0 {
                continue;
            }
            let client =
                match Client::connect_host(&host, port as u16, Some(&entry.cert_fingerprint)) {
                    Ok(c) => c,
                    Err(_) => continue,
                };
            let request = UnpairRequest {
                device_id: self.device_id(),
                unknown: Vec::new(),
            };
            let result = client.call_unary(
                PATH_PAIR_UNPAIR,
                &auth_metadata(&self.device_id(), &entry.token),
                &request.encode(),
            );
            client.shutdown();
            if let Ok((_, status)) = result {
                if status.is_ok() {
                    let _ = self.pairing.confirm_unpair_delivered(&entry.device_id);
                }
            }
        }
    }
}

/// 解析发现目标 host:port 为 SocketAddr(host 可为 IP
/// 或主机名;端口须 1..=65535)。
fn resolve_udp_target(host: &str, port: i32) -> Option<SocketAddr> {
    if !(1..=65535).contains(&port) {
        return None;
    }
    (host, port as u16)
        .to_socket_addrs()
        .ok()?
        .find(|a| a.is_ipv4())
        .or_else(|| (host, port as u16).to_socket_addrs().ok()?.next())
}

// ------------------------------------------------------------ 维护线程

impl Inner {
    /// 周期维护:pairing 超时清扫、transfer tick(停滞重试/ACK
    /// 超时)、会话复活扫描、解绑出箱补发、半开链路清扫。
    fn maintenance_thread(self: &Arc<Self>) {
        let mut next_revive = now_ms() + 30_000;
        let mut next_unpair_flush = now_ms() + 8_000;
        let mut next_idle_sweep = now_ms() + 15_000;
        let mut recovered = false;
        let start = now_ms();
        while !self.shutdown.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
            if self.shutdown.load(Ordering::Relaxed) {
                break;
            }
            let now = now_ms();
            // pairing 挂起超时 → 拒绝完成回送 RPC。
            let outcome = self.pairing.tick(now);
            if !outcome.completions.is_empty() || !outcome.events.is_empty() {
                self.apply_resolve_outcome(outcome);
            }
            // transfer 时间推进(1s 口径,这里 500ms 更灵敏)。
            let outcome = {
                let mut transfer = self.transfer.lock().unwrap();
                transfer.tick(now)
            };
            if !outcome.outgoing.is_empty() || !outcome.events.is_empty() {
                self.apply_transfer_outcome(outcome);
            }
            // 启动 8s 后恢复中断的接收(等发现/会话就绪)。
            if !recovered && now - start >= 8_000 {
                recovered = true;
                self.recover_interrupted_receives();
            }
            // 会话复活:无活链路且不再自重试的对端重新拨号。
            if now >= next_revive {
                next_revive = now + 30_000;
                for peer in self.store.all_peers().unwrap_or_default() {
                    if self.has_link(&peer.device_id) {
                        continue;
                    }
                    let busy = self
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&peer.device_id)
                        .map(|s| s.busy)
                        .unwrap_or(false);
                    if !busy {
                        self.ensure_session_for_peer(&peer);
                    }
                }
            }
            // 解绑出箱:启动 8s 后首发,此后每 60s。
            if now >= next_unpair_flush {
                next_unpair_flush = now + 60_000;
                let inner = self.clone();
                std::thread::spawn(move || inner.flush_unpair_outbox());
            }
            // 半开清扫:40s 无来信的链路判死(心跳 15s,健康链路
            // 间隔远小于此);对端有其他活链路时只拆死的那条。
            if now >= next_idle_sweep {
                next_idle_sweep = now + 15_000;
                let stale: Vec<(String, u64, LinkSender)> = {
                    let links = self.links.lock().unwrap();
                    links
                        .iter()
                        .flat_map(|(peer_id, list)| {
                            list.iter()
                                .filter(|l| now - l.last_recv_ms.load(Ordering::Relaxed) > 40_000)
                                .map(|l| (peer_id.clone(), l.id, l.sender.clone()))
                                .collect::<Vec<_>>()
                        })
                        .collect()
                };
                for (peer_id, link_id, sender) in stale {
                    // 连出链路的会话线程会因连接关闭走重连;这里
                    // 关发送端 + 注销,连入链路 finish 通知对端。
                    sender.close();
                    self.unregister_link(&peer_id, link_id);
                    // 若该对端已无链路且会话不在跑,立即重拨
                    // (不等复活扫描)。
                    if !self.has_link(&peer_id) {
                        if let Ok(Some(peer)) = self.store.get_peer(&peer_id) {
                            // 会话可能还 busy(阻塞在 recv):先强断
                            // 再重拨,避免半开连接占着会话槽。
                            let busy = self
                                .sessions
                                .lock()
                                .unwrap()
                                .get(&peer_id)
                                .map(|s| s.busy)
                                .unwrap_or(false);
                            if busy {
                                self.force_disconnect(&peer_id);
                            }
                            self.ensure_session_for_peer(&peer);
                        }
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------ rendezvous

impl Inner {
    /// rendezvous 产出落地:帧经当前 WS 连接发出,动作建/拆
    /// 连接,事件做内部联动(邮箱投递 sync、presence、配对应答)
    /// 后汇聚上报。返回帧是否全部写入 WS(无帧视为 true;
    /// 无连接/写失败为 false,send_signal 据此如实报错,
    /// 其余调用方不关心)。
    fn apply_rendezvous_outcome(self: &Arc<Self>, outcome: rendezvous::Outcome) -> bool {
        let Some(rv) = &self.rendezvous else {
            return outcome.frames.is_empty();
        };
        self.apply_outcome_to(rv, outcome, false)
    }

    /// 同上,参数化连接句柄:alias=true 为公网远控别名
    /// 连接,事件只上报 PublicRendezvous,不做 sync/邮箱/
    /// presence 联动(别名不是配对身份)。
    fn apply_outcome_to(
        self: &Arc<Self>,
        rv: &Arc<RendezvousHandle>,
        outcome: rendezvous::Outcome,
        alias: bool,
    ) -> bool {
        for action in outcome.actions {
            match action {
                RvAction::Connect { generation } => {
                    let inner = self.clone();
                    let rv = rv.clone();
                    std::thread::spawn(move || inner.rendezvous_connect_to(rv, generation, alias));
                }
                RvAction::Close { generation } => {
                    let conn = {
                        let mut guard = rv.conn.lock().unwrap();
                        match guard.as_ref() {
                            Some(c) if c.generation == generation => guard.take(),
                            _ => None,
                        }
                    };
                    if let Some(conn) = conn {
                        let _ = conn.shutdown_sock.shutdown(std::net::Shutdown::Both);
                    }
                }
                RvAction::ScheduleReconnect { .. } => {
                    // tick 线程按 next_deadline 推进,无需单独定时器。
                }
            }
        }
        let mut frames_written = true;
        if !outcome.frames.is_empty() {
            let writer = rv.conn.lock().unwrap().as_ref().map(|c| c.writer.clone());
            match writer {
                Some(writer) => {
                    let mut writer = writer.lock().unwrap();
                    for frame in &outcome.frames {
                        if ws_write_frame(&mut **writer, 0x1, frame).is_err() {
                            frames_written = false;
                            break;
                        }
                    }
                    if frames_written && writer.flush().is_err() {
                        frames_written = false;
                    }
                }
                None => frames_written = false,
            }
        }
        for event in outcome.events {
            if alias {
                self.emit(EngineEvent::PublicRendezvous(event));
            } else {
                self.on_rendezvous_event(&event);
                self.emit(EngineEvent::Rendezvous(event));
            }
        }
        frames_written
    }

    fn on_rendezvous_event(self: &Arc<Self>, event: &rendezvous::Event) {
        match event {
            rendezvous::Event::Connected { .. } => {
                self.sync.set_rendezvous_connected(true);
                self.sync_rendezvous_peers(false);
            }
            rendezvous::Event::Disconnected => {
                self.sync.set_rendezvous_connected(false);
            }
            rendezvous::Event::Mail {
                id,
                from,
                envelope_bytes,
            } => {
                // 邮箱信封走统一应用路径;应用成功才 ack 删除
                // 邮箱副本(ack 后置,崩溃靠重投+幂等)。
                if self.store.get_peer(from).ok().flatten().is_some() {
                    match self.sync.handle_incoming_bytes(from, envelope_bytes) {
                        Ok(outcome) => {
                            self.apply_sync_outcome(outcome);
                            if let Some(rv) = &self.rendezvous {
                                let outcome = rv.client.lock().unwrap().ack_mail(&[*id]);
                                self.apply_rendezvous_outcome(outcome);
                            }
                        }
                        Err(e) => {
                            eprintln!("llcore engine: mailbox envelope from {from} failed: {e}");
                        }
                    }
                }
            }
            rendezvous::Event::PairAnswer { blob, .. } => {
                let event = self.pairing.note_remote_answer(blob);
                self.apply_pairing_events(vec![event]);
            }
            rendezvous::Event::PeerOffline(device_id) => {
                // presence 离线 → 断半开链路;15s 流量护栏防
                // 服务器抖动误杀仍在传数据的链路(Dart 同口径)。
                if self.store.get_peer(device_id).ok().flatten().is_some() {
                    let idle = {
                        let links = self.links.lock().unwrap();
                        links
                            .get(device_id)
                            .and_then(|list| {
                                list.iter()
                                    .map(|l| l.last_recv_ms.load(Ordering::Relaxed))
                                    .max()
                            })
                            .map(|last| now_ms() - last)
                            .unwrap_or(i64::MAX)
                    };
                    if idle > 15_000 {
                        self.force_disconnect(device_id);
                    }
                }
            }
            rendezvous::Event::PeerOnline(peer) => {
                // 对端公网端点可达时尝试直连(已配对才拨)。
                if let Some(endpoint) = &peer.endpoint {
                    if self.store.get_peer(&peer.id).ok().flatten().is_some() {
                        if let Some((host, port)) = discovery::parse_extra_target(endpoint, 0) {
                            if port > 0 {
                                self.ensure_session(&peer.id, &host, port);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// rendezvous 定时推进线程:按状态机 next_deadline 调 tick。
    fn rendezvous_tick_thread(self: &Arc<Self>) {
        while !self.shutdown.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            if let Some(rv) = &self.rendezvous {
                self.tick_handle(rv, false);
            }
            let alias = self.public_rendezvous.lock().unwrap().clone();
            if let Some(rv) = alias {
                self.tick_handle(&rv, true);
            }
        }
    }

    fn tick_handle(self: &Arc<Self>, rv: &Arc<RendezvousHandle>, alias: bool) {
        let outcome = {
            let mut client = rv.client.lock().unwrap();
            let now = now_ms();
            match client.next_deadline_ms() {
                Some(deadline) if now >= deadline => Some(client.tick(now, rand_u32())),
                _ => None,
            }
        };
        if let Some(outcome) = outcome {
            if !outcome.is_empty() {
                self.apply_outcome_to(rv, outcome, alias);
            }
        }
    }

    /// 建立一条 WS 连接并泵帧:入帧喂状态机,关闭回报
    /// handle_closed(退避重连由状态机排期)。
    fn rendezvous_connect_to(
        self: &Arc<Self>,
        rv: Arc<RendezvousHandle>,
        generation: u64,
        alias: bool,
    ) {
        let conn = match ws_connect(&rv.url, rv.root_certs_pem.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("llcore engine: rendezvous connect {} failed: {e}", rv.url);
                let outcome =
                    rv.client
                        .lock()
                        .unwrap()
                        .handle_closed(generation, now_ms(), rand_u32());
                self.apply_outcome_to(&rv, outcome, alias);
                return;
            }
        };
        let (mut reader, writer, shutdown_sock) = conn;
        {
            let mut guard = rv.conn.lock().unwrap();
            // 已被更新的代次取代:直接关掉本连接。
            if rv.client.lock().unwrap().generation() != generation {
                let _ = shutdown_sock.shutdown(std::net::Shutdown::Both);
                return;
            }
            *guard = Some(WsConn {
                generation,
                writer: writer.clone(),
                shutdown_sock,
            });
        }
        // 读循环:文本帧喂状态机;ping 回 pong;close/EOF 退出。
        let mut fragments: Vec<u8> = Vec::new();
        let mut fragment_opcode: u8 = 0;
        loop {
            if self.shutdown.load(Ordering::Relaxed) {
                break;
            }
            let frame = match ws_read_frame(&mut reader) {
                Ok(Some(f)) => f,
                _ => break,
            };
            match frame.opcode {
                0x9 => {
                    // ping → pong
                    let mut w = writer.lock().unwrap();
                    let _ = ws_write_frame(&mut **w, 0xA, &frame.payload);
                    let _ = w.flush();
                }
                0xA => {} // pong
                0x8 => break,
                0x0 | 0x1 | 0x2 => {
                    if frame.opcode != 0 {
                        fragment_opcode = frame.opcode;
                        fragments.clear();
                    }
                    fragments.extend_from_slice(&frame.payload);
                    if fragments.len() > rendezvous::MAX_INBOUND_FRAME_BYTES {
                        break;
                    }
                    if frame.fin {
                        if fragment_opcode == 0x1 || fragment_opcode == 0x2 {
                            let outcome = rv.client.lock().unwrap().handle_frame(
                                generation,
                                &fragments,
                                now_ms(),
                                rand_u32(),
                            );
                            self.apply_outcome_to(&rv, outcome, alias);
                        }
                        fragments.clear();
                    }
                }
                _ => break,
            }
        }
        {
            let mut guard = rv.conn.lock().unwrap();
            if guard
                .as_ref()
                .map(|c| c.generation == generation)
                .unwrap_or(false)
            {
                *guard = None;
            }
        }
        if !self.shutdown.load(Ordering::Relaxed) {
            let outcome = rv
                .client
                .lock()
                .unwrap()
                .handle_closed(generation, now_ms(), rand_u32());
            self.apply_outcome_to(&rv, outcome, alias);
        }
    }
}

// ------------------------------------------------------------ WebSocket 客户端
//
// 最小 RFC 6455 客户端:HTTP Upgrade 握手、客户端帧掩码、
// 分片重组在调用方。wss 走 rustls + WebPKI 校验(根证书来自
// 配置注入或系统 CA 包);无可用根证书时 fail-closed 报错,
// 不做不验证书的降级。

struct WsFrame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn ws_write_frame(writer: &mut dyn Write, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut header = Vec::with_capacity(14 + payload.len());
    header.push(0x80 | opcode);
    let len = payload.len();
    if len < 126 {
        header.push(0x80 | len as u8);
    } else if len <= 0xFFFF {
        header.push(0x80 | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(0x80 | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mut mask = [0u8; 4];
    if !llcrypto::random_bytes(&mut mask) {
        mask = (now_ms() as u32).to_le_bytes();
    }
    header.extend_from_slice(&mask);
    // 一次入队一整帧，避免帧头和载荷分别等待读锁。
    header.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    writer.write_all(&header)
}

fn ws_read_exact(reader: &mut dyn Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn ws_read_frame(reader: &mut dyn Read) -> io::Result<Option<WsFrame>> {
    let mut head = [0u8; 2];
    if !ws_read_exact(reader, &mut head)? {
        return Ok(None);
    }
    let fin = head[0] & 0x80 != 0;
    let opcode = head[0] & 0x0F;
    let masked = head[1] & 0x80 != 0;
    let mut len = (head[1] & 0x7F) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        if !ws_read_exact(reader, &mut b)? {
            return Ok(None);
        }
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        if !ws_read_exact(reader, &mut b)? {
            return Ok(None);
        }
        len = u64::from_be_bytes(b);
    }
    if len > rendezvous::MAX_INBOUND_FRAME_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ws frame too large",
        ));
    }
    let mut mask = [0u8; 4];
    if masked && !ws_read_exact(reader, &mut mask)? {
        return Ok(None);
    }
    let mut payload = vec![0u8; len as usize];
    if !payload.is_empty() && !ws_read_exact(reader, &mut payload)? {
        return Ok(None);
    }
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Ok(Some(WsFrame {
        fin,
        opcode,
        payload,
    }))
}

struct ParsedUrl {
    tls: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_ws_url(url: &str) -> Result<ParsedUrl> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("ws://") {
        (false, r)
    } else {
        return Err(Error::Arg("rendezvous url must start with ws:// or wss://"));
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(Error::Arg("rendezvous url missing host"));
    }
    // IPv6 字面量 [::1]:port
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let Some(end) = stripped.find(']') else {
            return Err(Error::Arg("bad ipv6 host in rendezvous url"));
        };
        let host = stripped[..end].to_string();
        let port = match stripped[end + 1..].strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| Error::Arg("bad port"))?,
            None => {
                if tls {
                    443
                } else {
                    80
                }
            }
        };
        (host, port)
    } else {
        match authority.rfind(':') {
            Some(i) => (
                authority[..i].to_string(),
                authority[i + 1..]
                    .parse::<u16>()
                    .map_err(|_| Error::Arg("bad port"))?,
            ),
            None => (authority.to_string(), if tls { 443 } else { 80 }),
        }
    };
    if host.is_empty() {
        return Err(Error::Arg("rendezvous url missing host"));
    }
    Ok(ParsedUrl {
        tls,
        host,
        port,
        path,
    })
}

/// 系统 CA 包候选路径(桌面 Linux/macOS;移动端由壳注入 PEM)。
fn system_ca_bundle() -> Option<String> {
    if let Ok(path) = std::env::var("SSL_CERT_FILE") {
        if let Ok(text) = fs::read_to_string(&path) {
            return Some(text);
        }
    }
    for path in [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
        "/etc/pki/tls/cert.pem",
    ] {
        if let Ok(text) = fs::read_to_string(path) {
            return Some(text);
        }
    }
    None
}

fn root_cert_store(pem: &str) -> Result<rustls::RootCertStore> {
    let mut store = rustls::RootCertStore::empty();
    let mut added = 0usize;
    for block in pem.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let Some(end) = block.find("-----END CERTIFICATE-----") else {
            continue;
        };
        let b64: String = block[..end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if let Ok(der) = base64_decode(&b64) {
            if store
                .add(rustls::pki_types::CertificateDer::from(der))
                .is_ok()
            {
                added += 1;
            }
        }
    }
    if added == 0 {
        return Err(Error::Io("no usable root certificates".into()));
    }
    Ok(store)
}

/// 建立 WS 连接:返回 (读端, 写端, TCP 关停端)。读/写端在 TLS
/// 时为同一 StreamOwned 的克隆视图——rustls StreamOwned 不可
/// 克隆,这里用一对线程间管道转发写方向:写端是管道写口,
/// 转发线程把管道字节写入 TLS 流。明文时直接克隆 socket。
fn ws_connect(
    url: &str,
    root_certs_pem: Option<&str>,
) -> Result<(
    Box<dyn Read + Send>,
    Arc<Mutex<Box<dyn Write + Send>>>,
    TcpStream,
)> {
    let parsed = parse_ws_url(url)?;
    let addrs: Vec<SocketAddr> = (parsed.host.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|e| Error::Io(format!("resolve {}: {e}", parsed.host)))?
        .collect();
    let mut last_err: Option<Error> = None;
    let mut sock: Option<TcpStream> = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
            Ok(s) => {
                sock = Some(s);
                break;
            }
            Err(e) => last_err = Some(Error::Io(format!("connect {addr}: {e}"))),
        }
    }
    let sock = sock.ok_or_else(|| last_err.unwrap_or(Error::Io("connect failed".into())))?;
    sock.set_read_timeout(Some(Duration::from_secs(60))).ok();
    sock.set_write_timeout(Some(Duration::from_secs(10))).ok();
    sock.set_nodelay(true).ok();
    let shutdown_sock = sock
        .try_clone()
        .map_err(|e| Error::Io(format!("clone socket: {e}")))?;

    // 传输流:明文 socket 或 TLS StreamOwned,统一成 Read+Write。
    let mut stream: Box<dyn ReadWrite + Send> = if parsed.tls {
        // 根优先级:壳注入 PEM > 系统 CA 包 > 内嵌 Mozilla 根集。
        // iOS/Android 无可读 CA 文件且壳未必注入,内嵌根兜底
        // 保证 wss 中转开箱可连(真校验,不跳过)。
        let roots = match root_certs_pem
            .map(|s| s.to_string())
            .or_else(system_ca_bundle)
        {
            Some(pem) => root_cert_store(&pem)?,
            None => {
                let mut store = rustls::RootCertStore::empty();
                store.roots = webpki_roots::TLS_SERVER_ROOTS.to_vec();
                store
            }
        };
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|e| Error::Io(format!("tls config: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server_name = rustls::pki_types::ServerName::try_from(parsed.host.clone())
            .map_err(|_| Error::Arg("invalid rendezvous host"))?;
        let conn = rustls::ClientConnection::new(Arc::new(config), server_name)
            .map_err(|e| Error::Io(format!("tls client: {e}")))?;
        let mut tls = rustls::StreamOwned::new(conn, sock);
        // 阻塞完成握手(证书校验在此真执行)。
        tls.conn
            .complete_io(&mut tls.sock)
            .map_err(|e| Error::Io(format!("tls handshake: {e}")))?;
        Box::new(tls)
    } else {
        Box::new(sock)
    };

    // HTTP Upgrade 握手。
    let mut key_bytes = [0u8; 16];
    if !llcrypto::random_bytes(&mut key_bytes) {
        return Err(Error::Io("random source failed".into()));
    }
    let key = crate::util::base64_encode(&key_bytes);
    let host_header = if parsed.host.contains(':') {
        format!("[{}]:{}", parsed.host, parsed.port)
    } else {
        format!("{}:{}", parsed.host, parsed.port)
    };
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        parsed.path, host_header, key
    );
    stream
        .write_all(request.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| Error::Io(format!("ws handshake write: {e}")))?;
    // 读响应头(逐字节到 \r\n\r\n,上限 16KiB;不预读帧字节)。
    let mut response = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => return Err(Error::Io("ws handshake: connection closed".into())),
            Ok(_) => {
                response.push(byte[0]);
                if response.ends_with(b"\r\n\r\n") {
                    break;
                }
                if response.len() > 16 * 1024 {
                    return Err(Error::Io("ws handshake: response too large".into()));
                }
            }
            Err(e) => return Err(Error::Io(format!("ws handshake read: {e}"))),
        }
    }
    let response_text = String::from_utf8_lossy(&response);
    let status_line = response_text.lines().next().unwrap_or_default();
    if !status_line.contains(" 101") {
        return Err(Error::Io(format!("ws handshake rejected: {status_line}")));
    }
    // Sec-WebSocket-Accept 校验(SHA1(key+GUID) base64)。
    let expected = ws_accept_key(&key);
    let accept_ok = response_text.lines().any(|line| {
        let mut parts = line.splitn(2, ':');
        match (parts.next(), parts.next()) {
            (Some(name), Some(value)) => {
                name.trim().eq_ignore_ascii_case("sec-websocket-accept") && value.trim() == expected
            }
            _ => false,
        }
    });
    if !accept_ok {
        return Err(Error::Io("ws handshake: bad Sec-WebSocket-Accept".into()));
    }
    // Windows 上修改 try_clone 出的句柄不能保证原读句柄也使用短超时。
    // 明文 WS 用独立写句柄；TLS 必须共享加密流，在实际读句柄上设置超时。
    if !parsed.tls {
        let writer = shutdown_sock.try_clone()
            .map_err(|e| Error::io_ctx("clone ws writer", e))?;
        let reader = WsReader { inner: Arc::new(Mutex::new(stream)) };
        return Ok((Box::new(reader), Arc::new(Mutex::new(Box::new(writer))), shutdown_sock));
    }
    stream.socket().set_read_timeout(Some(Duration::from_millis(40)))
        .map_err(|e| Error::io_ctx("set ws read timeout", e))?;
    let shared = Arc::new(Mutex::new(stream));
    let reader = WsReader {
        inner: shared.clone(),
    };
    let (pipe_tx, pipe_rx) = mpsc::channel::<Vec<u8>>();
    {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("llcore-ws-writer".into())
            .spawn(move || {
                while let Ok(bytes) = pipe_rx.recv() {
                    let mut guard = shared.lock().unwrap();
                    if guard.write_all(&bytes).and_then(|_| guard.flush()).is_err() {
                        let _ = guard.socket().shutdown(std::net::Shutdown::Both);
                        break;
                    }
                }
            })
            .map_err(|e| Error::Io(format!("spawn ws writer: {e}")))?;
    }
    let writer: Arc<Mutex<Box<dyn Write + Send>>> =
        Arc::new(Mutex::new(Box::new(WsPipeWriter { tx: pipe_tx })));
    Ok((Box::new(reader), writer, shutdown_sock))
}

trait ReadWrite: Read + Write {
    fn socket(&self) -> &TcpStream;
}
impl ReadWrite for TcpStream {
    fn socket(&self) -> &TcpStream { self }
}
impl ReadWrite for rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
    fn socket(&self) -> &TcpStream { &self.sock }
}

/// TLS 的读写共享同一个流，读超时后释放锁，让发送线程及时写入。
struct WsReader {
    inner: Arc<Mutex<Box<dyn ReadWrite + Send>>>,
}

impl Read for WsReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            {
                let mut guard = self.inner.lock().unwrap();
                match guard.read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut =>
                    {
                        // 让出锁给写线程,短暂休眠后重试。
                    }
                    Err(e) => return Err(e),
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

struct WsPipeWriter {
    tx: mpsc::Sender<Vec<u8>>,
}

impl Write for WsPipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "ws writer gone"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Sec-WebSocket-Accept = base64(SHA1(key + GUID))。SHA1 自研
/// 最小实现(仅握手校验用,不承载安全语义)。
fn ws_accept_key(key: &str) -> String {
    let mut data = key.as_bytes().to_vec();
    data.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    crate::util::base64_encode(&sha1(&data))
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

// ------------------------------------------------------------ Engine 门面

/// 可运行节点:身份 + store + TLS 服务端 + UDP 发现 +
/// 连出会话 + (可选)中转连接。对应 Dart `LittleLawEngine`。
pub struct Engine {
    inner: Arc<Inner>,
    server: Mutex<Option<Server>>,
    events_rx: Mutex<Option<mpsc::Receiver<EngineEvent>>>,
    requested_grpc_port: u16,
    discovery_port: u16,
    discovery_targets: Vec<String>,
}

impl Engine {
    /// 启动引擎:加载身份 → 开库 → 起 TLS 服务 → 开发现 →
    /// 恢复会话(对应 Dart `LittleLawEngine.start` 顺序)。
    /// 固定端口绑定失败短暂重试后退化系统分配端口(与 Dart
    /// 一致:旧进程刚退出时端口可能还在释放)。
    pub fn start(config: EngineConfig) -> Result<Engine> {
        let data_dir = config.data_dir.clone();
        fs::create_dir_all(&data_dir)?;
        let identity = Identity::load_or_create(
            &data_dir,
            config.device_name.as_deref(),
            config.device_model.as_deref(),
        )?;
        let store = Arc::new(Store::open(&data_dir.join("littlelaw.db"))?);
        store.set_self_device_id(&identity.device_id);
        let sync = Arc::new(SyncEngine::new(store.clone(), identity.device_id.clone()));
        // 本机资料互推:名称 + 同步档头像(≤96KiB)。
        sync.set_profile(Some(profile_of(&identity, &data_dir)));
        let mut pairing =
            PairingManager::new(identity.clone(), store.clone(), config.grpc_port as i32)?;
        pairing.set_request_timeout_ms(config.pair_request_timeout_ms);
        let pairing = Arc::new(pairing);
        let vault = if config.encrypt_files_at_rest {
            Some(Arc::new(FileVault::open(&data_dir)?))
        } else {
            None
        };
        let mut transfer = TransferManager::new(TransferConfig::default());
        if let Some(vault) = &vault {
            transfer.set_vault(Some(vault.clone()));
        }
        let inbox_dir = data_dir.join("inbox");
        let avatar_dir = data_dir.join("avatars");
        fs::create_dir_all(&inbox_dir)?;
        fs::create_dir_all(&avatar_dir)?;

        // 启动自检:未显式开启保险库时,把旧版本加密落盘的
        // .llenc 自动迁移为明文原名并更新 store filePath,
        // 重开 app 文件/图片即可直接预览(否则壳拿密文路径
        // 预览全失败)。同步执行在起服务/发现之前,首屏列表
        // 即明文;单文件失败逐条报告不阻塞启动,密文保留
        // 下次启动重试。显式 encrypt_files_at_rest 时不迁移。
        let vault_migration = if config.encrypt_files_at_rest {
            None
        } else {
            let report = vault_migrate::migrate_legacy_vault_files(&store, &data_dir, true);
            if report.has_work() {
                eprintln!("llcore engine: {}", report.summary_line());
                for failure in &report.failed {
                    eprintln!(
                        "llcore engine: vault auto-migrate failed {}: {}",
                        failure.path, failure.message
                    );
                }
            }
            Some(report)
        };

        let rendezvous = match &config.rendezvous_url {
            Some(url) if !url.is_empty() => {
                // URL 先行校验,配置错误在启动期暴露而非线程里。
                parse_ws_url(url)?;
                let mut client = RendezvousClient::new(
                    identity.clone(),
                    RendezvousConfig {
                        endpoint: config.rendezvous_endpoint.clone(),
                        ..RendezvousConfig::default()
                    },
                )?;
                let peers: Vec<(String, String)> = store
                    .all_peers()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| (p.device_id, p.token))
                    .collect();
                client.set_peers(peers);
                Some(Arc::new(RendezvousHandle {
                    url: url.clone(),
                    root_certs_pem: config.rendezvous_root_certs_pem.clone(),
                    client: Mutex::new(client),
                    conn: Mutex::new(None),
                }))
            }
            _ => None,
        };

        let (events_tx, events_rx) = mpsc::channel::<EngineEvent>();
        let inner = Arc::new(Inner {
            identity: Mutex::new(identity.clone()),
            data_dir: data_dir.clone(),
            inbox_dir,
            avatar_dir,
            store,
            sync,
            pairing,
            transfer: Mutex::new(transfer),
            vault,
            events_tx,
            shutdown: AtomicBool::new(false),
            grpc_port: AtomicU16::new(config.grpc_port),
            auto_accept_files: config.auto_accept_files,
            heartbeat_interval_ms: config.heartbeat_interval_ms.max(1_000),
            pair_request_timeout_ms: config.pair_request_timeout_ms,
            links: Mutex::new(HashMap::new()),
            next_link_id: AtomicU64::new(0),
            sessions: Mutex::new(HashMap::new()),
            pair_waiters: Mutex::new(HashMap::new()),
            discovery: Mutex::new(DiscoveryTracker::with_announce_interval_ms(
                identity.device_id.clone(),
                config.announce_interval_ms,
            )),
            discovery_wake: Mutex::new(None),
            last_announce_ts: AtomicI64::new(0),
            vault_migration: Mutex::new(vault_migration),
            rendezvous,
            public_rendezvous: Mutex::new(None),
            grpc_receiving: Mutex::new(HashSet::new()),
            cancelled_receives: Mutex::new(HashSet::new()),
            threads: Mutex::new(Vec::new()),
        });

        // 迁移结果事件:壳据此刷新文件/图片列表并可提示用户。
        if let Some(report) = inner.vault_migration.lock().unwrap().clone() {
            if report.has_work() {
                inner.emit(EngineEvent::VaultAutoMigrated(report));
            }
        }

        // TLS 服务端:固定端口重试 3 次后退化随机端口。
        let handler: Arc<dyn Handler> = Arc::new(EngineHandler {
            inner: inner.clone(),
        });
        let mut server: Option<Server> = None;
        let mut bind_error: Option<Error> = None;
        for attempt in 0..3 {
            match Server::bind_identity(
                SocketAddr::new(config.bind_ip, config.grpc_port),
                &identity,
                handler.clone(),
            ) {
                Ok(s) => {
                    server = Some(s);
                    break;
                }
                Err(e) => {
                    if config.grpc_port == 0 {
                        return Err(e);
                    }
                    bind_error = Some(e);
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(300 * (attempt + 1)));
                    }
                }
            }
        }
        let server = match server {
            Some(s) => s,
            None => {
                eprintln!(
                    "llcore engine: bind {} failed ({:?}), falling back to ephemeral port",
                    config.grpc_port, bind_error
                );
                Server::bind_identity(SocketAddr::new(config.bind_ip, 0), &identity, handler)?
            }
        };
        let bound_port = server.local_addr().port();
        inner.grpc_port.store(bound_port, Ordering::Relaxed);
        // 实际端口回填:宣告与配对 myInfo 必须是真实端口。
        inner.pairing.set_grpc_port(bound_port as i32);

        // 发现线程(UDP 失败只降级发现,不阻塞主流程)。
        if config.discovery_enabled {
            let inner2 = inner.clone();
            let targets = config.discovery_targets.clone();
            let (dport, announce_ms, scan_ms, loopback) = (
                config.discovery_port,
                config.announce_interval_ms,
                config.scan_interval_ms,
                config.include_loopback_scan,
            );
            inner.spawn("llcore-discovery", move || {
                inner2.discovery_thread(dport, announce_ms, scan_ms, targets, loopback)
            });
        }
        // 维护线程。
        {
            let inner2 = inner.clone();
            inner.spawn("llcore-maintenance", move || inner2.maintenance_thread());
        }
        // rendezvous:tick 线程常驻(公网别名连接可能在
        // 无主中转配置时后启动)+ 主连接启动。
        {
            let inner2 = inner.clone();
            inner.spawn("llcore-rendezvous-tick", move || {
                inner2.rendezvous_tick_thread()
            });
            if let Some(rv) = &inner.rendezvous {
                let outcome = rv.client.lock().unwrap().start(now_ms());
                inner.apply_rendezvous_outcome(outcome);
            }
        }
        // 启动恢复:已配对设备逐个尝试建连。
        for peer in inner.store.all_peers().unwrap_or_default() {
            inner.ensure_session_for_peer(&peer);
        }

        Ok(Engine {
            inner,
            server: Mutex::new(Some(server)),
            events_rx: Mutex::new(Some(events_rx)),
            requested_grpc_port: config.grpc_port,
            discovery_port: config.discovery_port,
            discovery_targets: config.discovery_targets.clone(),
        })
    }

    /// 优雅停机:停发现/中转/会话/服务端,挂起配对请求全部
    /// 拒绝完成。幂等;Drop 时自动调用。
    pub fn shutdown(&self) {
        if self.inner.shutdown.swap(true, Ordering::Relaxed) {
            return;
        }
        // rendezvous 停止(关连接,不再重连)。
        if let Some(rv) = &self.inner.rendezvous {
            let outcome = rv.client.lock().unwrap().stop();
            self.inner.apply_rendezvous_outcome(outcome);
            if let Some(conn) = rv.conn.lock().unwrap().take() {
                let _ = conn.shutdown_sock.shutdown(std::net::Shutdown::Both);
            }
            self.inner.sync.set_rendezvous_connected(false);
        }
        // 公网远控别名连接停止。
        if let Some(rv) = self.inner.public_rendezvous.lock().unwrap().take() {
            let outcome = rv.client.lock().unwrap().stop();
            self.inner.apply_outcome_to(&rv, outcome, true);
            if let Some(conn) = rv.conn.lock().unwrap().take() {
                let _ = conn.shutdown_sock.shutdown(std::net::Shutdown::Both);
            }
        }
        // 挂起配对全部拒绝完成,唤醒 RPC 线程。
        let outcome = self.inner.pairing.shutdown();
        self.inner.apply_resolve_outcome(outcome);
        // 全部连出会话与活链路关闭。
        let peer_ids: Vec<String> = {
            let mut ids: Vec<String> = self
                .inner
                .sessions
                .lock()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            for id in self.inner.links.lock().unwrap().keys() {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            ids
        };
        for peer_id in peer_ids {
            self.inner.force_disconnect(&peer_id);
        }
        // 服务端停监听并断现有连接(handler 线程随 channel 关闭退出)。
        if let Some(server) = self.server.lock().unwrap().take() {
            server.shutdown();
        }
        // join 常驻线程(发现/维护/rendezvous tick 均查 shutdown)。
        let threads: Vec<_> = self.inner.threads.lock().unwrap().drain(..).collect();
        for thread in threads {
            let _ = thread.join();
        }
        let _ = self.inner.store.checkpoint();
    }

    // -------------------------------------------------------- 查询

    pub fn identity(&self) -> Identity {
        self.inner.identity.lock().unwrap().clone()
    }

    pub fn device_id(&self) -> String {
        self.inner.device_id()
    }

    /// 实际监听端口(退化随机端口时与请求值不同)。
    pub fn grpc_port(&self) -> u16 {
        self.inner.grpc_port.load(Ordering::Relaxed)
    }

    pub fn requested_grpc_port(&self) -> u16 {
        self.requested_grpc_port
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    pub fn store(&self) -> Arc<Store> {
        self.inner.store.clone()
    }

    pub fn sync(&self) -> Arc<SyncEngine> {
        self.inner.sync.clone()
    }

    pub fn pairing(&self) -> Arc<PairingManager> {
        self.inner.pairing.clone()
    }

    /// 取走事件接收端(单消费者;只能取一次)。
    pub fn take_event_receiver(&self) -> Option<mpsc::Receiver<EngineEvent>> {
        self.events_rx.lock().unwrap().take()
    }

    pub fn peers(&self) -> Vec<Peer> {
        self.inner.store.all_peers().unwrap_or_default()
    }

    pub fn peer_by_id(&self, device_id: &str) -> Option<Peer> {
        self.inner.store.get_peer(device_id).ok().flatten()
    }

    pub fn is_online(&self, peer_id: &str) -> bool {
        self.inner.sync.is_online(peer_id)
    }

    /// "direct" / "mailbox" / "offline"。
    pub fn link_kind(&self, peer_id: &str) -> &'static str {
        self.inner.sync.link_kind(peer_id)
    }

    /// 连接模式(壳 peer 列表/详情 route 字段):
    /// - "lan":有活直连链路且对端为私网/回环/链路本地地址
    ///   (地址未知时按局域网发现口径归 lan);
    /// - "p2p":有活直连链路且对端为公网地址(经中转
    ///   presence 端点直拨成功);
    /// - "relay":无直连但中转已连接,信令/邮箱经中转;
    /// - "offline":无直连且中转未连,消息落库排队待投。
    pub fn peer_route(&self, peer_id: &str) -> &'static str {
        let links = self.inner.links.lock().unwrap();
        if let Some(list) = links.get(peer_id).filter(|l| !l.is_empty()) {
            // 任一链路为公网直连即 p2p;全私网/未知为 lan。
            let public = list
                .iter()
                .filter_map(|l| l.remote_ip)
                .any(|ip| !is_private_ip(ip));
            return if public { "p2p" } else { "lan" };
        }
        drop(links);
        if self.rendezvous_connected() {
            "relay"
        } else {
            "offline"
        }
    }

    /// 是否有到对端的活直连链路(局域网/P2P)。
    pub fn has_direct_link(&self, peer_id: &str) -> bool {
        self.inner.has_link(peer_id)
    }

    /// 经活直连链路发送 signal JSON 载荷(与中转 signal
    /// 同形状,如 {kind:"remote",messageBase64}),载体为
    /// Envelope DirectSignal(字段 25)。返回是否投出;
    /// false = 无活链路,调用方应改走中转或排队,不得
    /// 假装已发出。入站经 EngineEvent::Sync 的
    /// DirectSignalReceived 上报,门面拦截转状态机。
    pub fn send_direct_signal(&self, peer_id: &str, payload: &Value) -> bool {
        self.inner.deliver_one(&Outgoing {
            peer_id: peer_id.to_string(),
            envelope: crate::proto::Envelope {
                id: uuid_v4().unwrap_or_default(),
                payload: Some(crate::proto::Payload::DirectSignal(
                    crate::proto::DirectSignal {
                        data: payload.to_json().into_bytes(),
                        present: 0,
                        unknown: Vec::new(),
                    },
                )),
                present: 0,
                unknown: Vec::new(),
            },
            mailbox_safe: false,
        })
    }

    /// 经活链路直投通话信令信封(CallOffer/Answer/Candidate/End,
    /// 已认证 sync 通道;不进离线邮箱,与 Dart CallManager 同
    /// 口径)。返回是否经任一活链路投出;false = 对端无活链路,
    /// 调用方(facade call.*)须如实标注 transportRouted=false,
    /// 不得假装已发出。信封本体由 webrtc_bridge 状态机构造,
    /// 本方法只做投递,不改信封。
    pub fn send_call_envelope(&self, peer_id: &str, envelope: &crate::proto::Envelope) -> bool {
        self.inner.deliver_one(&Outgoing {
            peer_id: peer_id.to_string(),
            envelope: envelope.clone(),
            mailbox_safe: false,
        })
    }

    pub fn rendezvous_connected(&self) -> bool {
        self.inner
            .rendezvous
            .as_ref()
            .map(|rv| rv.client.lock().unwrap().is_connected())
            .unwrap_or(false)
    }

    /// 同步取 ICE 服务器集(STUN + TURN 临时凭据)供壳建
    /// PeerConnection:读 rendezvous 状态机缓存(hello_ok 后
    /// 已预取、tick 自动刷新),缓存不新鲜且已连接时顺带发
    /// 刷新请求帧(force_refresh 跳过请求最小间隔)。
    /// 无中转配置回空 + reason;尚未收到下发时回由中转主机
    /// 派生的 STUN-only + reason + pending=true;凭据已过期
    /// 时剔除 TURN 条目只留 STUN,不下发死凭据。
    pub fn ice_servers(&self, now_ms: i64, force_refresh: bool) -> IceServersStatus {
        let Some(rv) = &self.inner.rendezvous else {
            return IceServersStatus {
                servers: Vec::new(),
                ttl_secs: 0,
                expires_at_unix: 0,
                reason: Some(
                    "rendezvous not configured (no STUN/TURN source)".to_string(),
                ),
                pending: false,
                rendezvous_configured: false,
                rendezvous_connected: false,
            };
        };
        let (cache, connected, needs_refresh) = {
            let client = rv.client.lock().unwrap();
            (
                client.ice_servers().cloned(),
                client.is_connected(),
                client.ice_servers_needs_refresh(now_ms),
            )
        };
        if needs_refresh && connected {
            let outcome = rv
                .client
                .lock()
                .unwrap()
                .request_ice_servers(now_ms, force_refresh);
            if !outcome.frames.is_empty() {
                self.inner.apply_rendezvous_outcome(outcome);
            }
        }
        match cache {
            Some(ice) => {
                let remaining = ice.remaining_secs(now_ms);
                if ice.has_turn() && remaining <= 0 {
                    IceServersStatus {
                        servers: ice
                            .servers
                            .into_iter()
                            .filter(|s| !s.is_turn())
                            .collect(),
                        ttl_secs: 0,
                        expires_at_unix: ice.expires_at_unix,
                        reason: Some(
                            "turn credential expired; refresh pending".to_string(),
                        ),
                        pending: true,
                        rendezvous_configured: true,
                        rendezvous_connected: connected,
                    }
                } else {
                    IceServersStatus {
                        servers: ice.servers,
                        ttl_secs: remaining.max(0),
                        expires_at_unix: ice.expires_at_unix,
                        reason: ice.reason,
                        pending: needs_refresh,
                        rendezvous_configured: true,
                        rendezvous_connected: connected,
                    }
                }
            }
            None => {
                // 尚未收到下发:STUN 派生自中转主机(coturn 与
                // rendezvous 同机部署时即真 STUN;不同机时该
                // 条目 gathering 失败无害),reason 如实标注。
                let stun = parse_ws_url(&rv.url).ok().map(|parsed| {
                    let host = if parsed.host.contains(':') {
                        format!("[{}]", parsed.host)
                    } else {
                        parsed.host
                    };
                    rendezvous::IceServer {
                        urls: vec![format!("stun:{host}:3478")],
                        username: None,
                        credential: None,
                    }
                });
                IceServersStatus {
                    servers: stun.into_iter().collect(),
                    ttl_secs: 0,
                    expires_at_unix: 0,
                    reason: Some(if connected {
                        "turn credential not yet received from rendezvous (stun derived from rendezvous host)"
                            .to_string()
                    } else {
                        "rendezvous not connected; turn credential unavailable (stun derived from rendezvous host)"
                            .to_string()
                    }),
                    pending: true,
                    rendezvous_configured: true,
                    rendezvous_connected: connected,
                }
            }
        }
    }

    /// 经中转加密信令通道向已配对对端发送信令(远控
    /// request/accept/input、WebRTC offer/answer/ICE 等共用;
    /// 载荷须为 JSON 对象,内部以配对令牌密封、AAD 绑定收发
    /// 双方,见 rendezvous::RendezvousClient::send_signal)。
    /// 入站信令经事件流 [`EngineEvent::Rendezvous`] 的
    /// `Event::Signal` 上报。
    ///
    /// Ok 只表示帧已写入中转 WS 连接,不表示对端已收到/确认
    /// (信令通道无应用层回执)。未配置中转、未连接(hello_ok
    /// 未到或 WS 已断)、未知对端、载荷非对象或超配额均返回
    /// Err,调用方应排队待重连后重试,不得假装已发出。
    pub fn send_signal(&self, to: &str, payload: &Value) -> Result<()> {
        let Some(rv) = &self.inner.rendezvous else {
            return Err(Error::Arg("rendezvous not configured"));
        };
        // 令牌表跟随 store(新配对/外部入账的对端中转侧
        // 可能还没种;与 facade sans-IO 冲刷同口径)。
        self.inner.sync_rendezvous_peers(false);
        if rv.conn.lock().unwrap().is_none() {
            return Err(Error::Arg("rendezvous not connected"));
        }
        let outcome = rv.client.lock().unwrap().send_signal(to, payload)?;
        if self.inner.apply_rendezvous_outcome(outcome) {
            Ok(())
        } else {
            Err(Error::Io("rendezvous signal write failed".into()))
        }
    }

    /// 外部 store.* 直接维护配对信息时，接收方向也要立即更新令牌与订阅。
    pub(crate) fn refresh_rendezvous_peers(&self) {
        self.inner.sync_rendezvous_peers(true);
    }

    /// 经中转把配对应答引导包推回邀请方(受邀方扫码后自动
    /// 回传,一扫即成)。加密优先用回退的 offer 原始令牌
    /// (邀请方尚未入账受邀方,只能靠邀请令牌解密,见
    /// rendezvous::RendezvousClient::send_pair_answer);
    /// 调用前须已 accept_remote_offer 入账并 sync 对端表
    /// (accept_remote_offer 内部已做)。未配置/未连接中转
    /// 返回 Err,调用方改走直连回传或人工应答码,不假装已发。
    pub fn send_pair_answer(&self, to: &str, blob: &str) -> Result<()> {
        let Some(rv) = &self.inner.rendezvous else {
            return Err(Error::Arg("rendezvous not configured"));
        };
        self.inner.sync_rendezvous_peers(false);
        if rv.conn.lock().unwrap().is_none() {
            return Err(Error::Arg("rendezvous not connected"));
        }
        let outcome = rv.client.lock().unwrap().send_pair_answer(to, blob)?;
        if self.inner.apply_rendezvous_outcome(outcome) {
            Ok(())
        } else {
            Err(Error::Io("rendezvous pair answer write failed".into()))
        }
    }

    /// 经主中转连接发公网远控信令(remote_public,主控
    /// 拨号方向):载荷内自带 ECDH 会话加密,不走配对
    /// 令牌密封。未配置/未连接中转明确报错,调用方排队。
    pub fn send_public_signal(&self, to: &str, payload: &Value) -> Result<()> {
        let Some(rv) = &self.inner.rendezvous else {
            return Err(Error::Arg("rendezvous not configured"));
        };
        if rv.conn.lock().unwrap().is_none() {
            return Err(Error::Arg("rendezvous not connected"));
        }
        let outcome = rv.client.lock().unwrap().send_public_signal(to, payload)?;
        if self.inner.apply_rendezvous_outcome(outcome) {
            Ok(())
        } else {
            Err(Error::Io("rendezvous signal write failed".into()))
        }
    }

    /// 订阅指定 deviceId 的在线状态(公网 ID 解析:订阅
    /// 9 位别名后 presence 事件回报在线/离线)。主中转
    /// 未配置时报错;未连接时帧排队语义不成立,直接报错。
    pub fn subscribe_ids(&self, ids: &[String]) -> Result<()> {
        let Some(rv) = &self.inner.rendezvous else {
            return Err(Error::Arg("rendezvous not configured"));
        };
        let outcome = rv.client.lock().unwrap().subscribe_ids(ids);
        if outcome.frames.is_empty() {
            return Err(Error::Arg("rendezvous not connected"));
        }
        if self.inner.apply_rendezvous_outcome(outcome) {
            Ok(())
        } else {
            Err(Error::Io("rendezvous signal write failed".into()))
        }
    }

    /// 启动公网远控别名连接:以 9 位公网 ID 为 deviceId
    /// (同证书同指纹)注册到中继,被控等待拨号。返回
    /// 9 位 ID wire 形态。重复启动同 URL 幂等(已停则
    /// 重启);换 URL 先停旧连接。root_certs_pem 为 None
    /// 时复用主中转的根证书配置(再无则系统 CA 包)。
    pub fn start_public_alias(&self, url: &str, root_certs_pem: Option<String>) -> Result<String> {
        parse_ws_url(url)?;
        let identity = self.inner.identity.lock().unwrap().clone();
        let alias = crate::remote_public::alias_identity(&identity)?;
        let wire = alias.device_id.clone();
        let mut guard = self.inner.public_rendezvous.lock().unwrap();
        if let Some(rv) = guard.as_ref() {
            if rv.url == url {
                let outcome = rv.client.lock().unwrap().start(now_ms());
                drop(guard);
                let rv = self
                    .inner
                    .public_rendezvous
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("alias handle present");
                self.inner.apply_outcome_to(&rv, outcome, true);
                return Ok(wire);
            }
            // 换址:先停旧别名连接。
            let old = guard.take().expect("checked present");
            let outcome = old.client.lock().unwrap().stop();
            self.inner.apply_outcome_to(&old, outcome, true);
            let old_conn = old.conn.lock().unwrap().take();
            if let Some(conn) = old_conn {
                let _ = conn.shutdown_sock.shutdown(std::net::Shutdown::Both);
            }
        }
        let root_certs_pem = root_certs_pem.or_else(|| {
            self.inner
                .rendezvous
                .as_ref()
                .and_then(|rv| rv.root_certs_pem.clone())
        });
        let client = RendezvousClient::new(alias, RendezvousConfig::default())?;
        let rv = Arc::new(RendezvousHandle {
            url: url.to_string(),
            root_certs_pem,
            client: Mutex::new(client),
            conn: Mutex::new(None),
        });
        *guard = Some(rv.clone());
        drop(guard);
        let outcome = rv.client.lock().unwrap().start(now_ms());
        self.inner.apply_outcome_to(&rv, outcome, true);
        Ok(wire)
    }

    /// 停止公网别名连接(幂等;9 位 ID 随即离线)。
    pub fn stop_public_alias(&self) {
        if let Some(rv) = self.inner.public_rendezvous.lock().unwrap().take() {
            let outcome = rv.client.lock().unwrap().stop();
            self.inner.apply_outcome_to(&rv, outcome, true);
            if let Some(conn) = rv.conn.lock().unwrap().take() {
                let _ = conn.shutdown_sock.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    pub fn public_alias_connected(&self) -> bool {
        self.inner
            .public_rendezvous
            .lock()
            .unwrap()
            .as_ref()
            .map(|rv| rv.client.lock().unwrap().is_connected())
            .unwrap_or(false)
    }

    /// 经别名连接回发公网信令(被控方向,from=9 位 ID)。
    pub fn send_public_signal_alias(&self, to: &str, payload: &Value) -> Result<()> {
        let rv = self
            .inner
            .public_rendezvous
            .lock()
            .unwrap()
            .clone()
            .ok_or(Error::Arg("public alias not started"))?;
        if rv.conn.lock().unwrap().is_none() {
            return Err(Error::Arg("public alias not connected"));
        }
        let outcome = rv.client.lock().unwrap().send_public_signal(to, payload)?;
        if self.inner.apply_outcome_to(&rv, outcome, true) {
            Ok(())
        } else {
            Err(Error::Io("public alias signal write failed".into()))
        }
    }

    pub fn conv_id_of(&self, peer_id: &str) -> String {
        Store::conv_id_for(&self.device_id(), peer_id)
    }

    pub fn load_messages(&self, peer_id: &str, limit: i64) -> Result<Vec<Message>> {
        self.inner
            .store
            .list_messages(&self.conv_id_of(peer_id), limit, None, None)
    }

    // -------------------------------------------------------- 发现

    pub fn discovered_devices(&self) -> Vec<DiscoveredDevice> {
        self.inner.discovery.lock().unwrap().current()
    }

    /// 立即宣告一次(下拉刷新/配对失败后触发对端回执)。
    pub fn rescan_discovery(&self) {
        self.announce_now(&[]);
    }

    /// 向指定主机单播宣告,触发其回执最新地址。
    pub fn probe_device(&self, host: &str) {
        self.announce_now(&[format!("{host}:{}", self.discovery_port)]);
    }

    fn announce_now(&self, extra: &[String]) {
        let Some(bytes) = self.inner.build_announce_bytes() else {
            return;
        };
        let unicast_only = cfg!(any(target_os = "ios", target_os = "macos"));
        let interfaces = discovery_net::local_ipv4_interfaces();
        // 监听 socket 克隆(回执直接回 discovery_port);
        // 绑定失败/未启用时用临时发送 socket,不再静默无事
        // 发生(Windows 端口被占时重扫仍须能互发现)。
        let listen_socket = {
            let guard = self.inner.discovery_wake.lock().unwrap();
            guard.as_ref().and_then(|s| s.try_clone().ok())
        };
        let mut iface_sockets = InterfaceSockets::new();
        if !unicast_only {
            iface_sockets.refresh(&interfaces);
            // 逐网卡绑定源 IP 广播/组播,与周期宣告同口径,
            // 手动重扫不比周期弱(多网卡时受限广播/组播只
            // 从绑定网卡出,见 discovery_net)。
            for step in discovery_net::announce_plan(&interfaces, self.discovery_port) {
                let sock = step
                    .bind
                    .and_then(|ip| iface_sockets.get(ip))
                    .or(listen_socket.as_ref());
                if let Some(sock) = sock {
                    discovery_net::udp_send(sock, &bytes, step.target);
                }
            }
        }
        let fresh_send = if listen_socket.is_none() {
            discovery_net::make_send_socket(None).ok()
        } else {
            None
        };
        let primary = listen_socket.as_ref().or(fresh_send.as_ref());
        if let Some(sock) = primary {
            for target in self.discovery_targets.iter().chain(extra.iter()) {
                if let Some((host, port)) =
                    discovery::parse_extra_target(target, self.discovery_port)
                {
                    if let Some(addr) = resolve_udp_target(&host, port) {
                        discovery_net::udp_send(sock, &bytes, addr);
                    }
                }
            }
        }
        // 手动重扫/探测必须立刻扫一轮子网:纯单播平台没有
        // 广播/组播,extraTargets 又通常为空,只发上面几包
        // 等于「重新发现」按钮无事发生,要等下一个周期扫描
        // (15s)才可能发现。扫描在独立线程跑(4094 目标约
        // 0.7s),不堵 facade 调用;借监听 socket 发送,回执
        // 直接回 47521 监听口。周期扫描与本轮重叠无害
        // (宣告时间戳单调,tracker 限频回执)。
        // 临时网卡/发送 socket 的回执发现线程收不到,本线程
        // 扫后短暂排空处理,不让回执发往已关闭端口丢失。
        let inner = self.inner.clone();
        let discovery_port = self.discovery_port;
        std::thread::spawn(move || {
            let scan_socket = match (&listen_socket, &fresh_send) {
                (Some(sock), _) => sock.try_clone().ok(),
                (None, Some(sock)) => sock.try_clone().ok(),
                (None, None) => None,
            };
            if let Some(scan_socket) = &scan_socket {
                inner.scan_subnet(
                    scan_socket,
                    &iface_sockets,
                    &interfaces,
                    discovery_port,
                    unicast_only,
                    false,
                );
            }
            // 排空临时 socket 回执(监听 socket 的由发现线程收)。
            let mut buf = vec![0u8; 65536];
            let deadline = now_ms() + 1_500;
            while now_ms() < deadline && !inner.shutdown.load(Ordering::Relaxed) {
                let mut handled = false;
                let mut drain_one = |sock: &UdpSocket, buf: &mut [u8]| {
                    for _ in 0..32 {
                        match sock.recv_from(buf) {
                            Ok((n, src)) => {
                                handled = true;
                                let data = buf[..n].to_vec();
                                inner.handle_discovery_datagram(
                                    &data,
                                    src,
                                    discovery_port,
                                    Some(sock),
                                );
                            }
                            Err(_) => break,
                        }
                    }
                };
                for sock in iface_sockets.iter() {
                    drain_one(sock, &mut buf);
                }
                if let Some(sock) = &fresh_send {
                    let _ = sock.set_nonblocking(true);
                    drain_one(sock, &mut buf);
                }
                if !handled {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        });
    }

    // -------------------------------------------------------- 配对

    /// 主动方展示的 PIN(与对端弹窗同源算法)。
    pub fn pin_for(&self, peer_fingerprint: &str) -> String {
        self.inner.pairing.pin_for(peer_fingerprint)
    }

    pub fn pending_pair_requests(&self) -> Vec<PendingRequest> {
        self.inner.pairing.pending_requests(now_ms())
    }

    /// 响应配对请求(UI 用户点击同意/拒绝)。
    pub fn respond_pair(&self, request_id: &str, accept: bool) -> Result<()> {
        let outcome = self.inner.pairing.respond(request_id, accept, now_ms())?;
        self.inner.apply_resolve_outcome(outcome);
        Ok(())
    }

    /// 向发现的设备发起配对(阻塞等对方批准,超时由
    /// pair_request_timeout_ms 决定)。连接被拒时触发重扫并
    /// 按新地址重试(对应 Dart `requestPair` 的自愈逻辑简化版:
    /// 重扫等待新宣告,地址变化才重试)。
    pub fn request_pair(&self, device: &DiscoveredDevice) -> Result<PairResult> {
        let result = self.request_pair_at(
            &device.host,
            device.port,
            Some(device.device_id()),
            Some(&device.info.cert_fingerprint),
        );
        match result {
            Ok(r) => Ok(r),
            Err(e) if is_connection_refused(&e) => {
                self.rescan_discovery();
                self.probe_device(&device.host);
                let deadline = now_ms() + 6_000;
                let mut retry: Option<(String, i32)> = None;
                while now_ms() < deadline {
                    for d in self.discovered_devices() {
                        if d.device_id() == device.device_id()
                            && (d.host != device.host || d.port != device.port)
                        {
                            retry = Some((d.host.clone(), d.port));
                        }
                    }
                    if retry.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(400));
                    self.probe_device(&device.host);
                }
                if let Some((host, port)) = retry {
                    return self.request_pair_at(
                        &host,
                        port,
                        Some(device.device_id()),
                        Some(&device.info.cert_fingerprint),
                    );
                }
                if device.port != DEFAULT_GRPC_PORT as i32 {
                    return self.request_pair_at(
                        &device.host,
                        DEFAULT_GRPC_PORT as i32,
                        Some(device.device_id()),
                        Some(&device.info.cert_fingerprint),
                    );
                }
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// 直连地址配对(TOFU + 期望指纹核验;阻塞)。
    pub fn request_pair_at(
        &self,
        host: &str,
        port: i32,
        target_device_id: Option<&str>,
        expected_fingerprint: Option<&str>,
    ) -> Result<PairResult> {
        let request = self
            .inner
            .pairing
            .begin_pair_request(host, port, target_device_id)?;
        let request_id = request.request_id.clone();
        // TOFU 连接:观测指纹由 pairing 状态机与期望/宣称值核对。
        let client = Client::connect_host(host, port as u16, None)?;
        let observed = client.observed_fingerprint().to_string();
        let call = client.call(PATH_PAIR_REQUEST, &[])?;
        call.send(&request.encode())?;
        call.finish_send();
        // 等对方批准:recv 超时 = 批准超时 + 5s(Dart 同口径)。
        let deadline = now_ms() + self.inner.pair_request_timeout_ms + 5_000;
        let mut response_bytes: Option<Vec<u8>> = None;
        let status;
        loop {
            let remain = deadline - now_ms();
            if remain <= 0 {
                client.shutdown();
                return Ok(PairResult::rejected("rejected or timeout"));
            }
            match call.recv_timeout(Duration::from_millis(remain.min(1_000) as u64)) {
                Ok(Some(Recv::Message(bytes))) => {
                    if response_bytes.is_none() {
                        response_bytes = Some(bytes);
                    }
                }
                Ok(Some(Recv::End(s))) => {
                    status = s;
                    break;
                }
                Ok(None) => continue,
                Err(e) => {
                    client.shutdown();
                    return Err(e);
                }
            }
        }
        if !status.is_ok() {
            client.shutdown();
            return Ok(PairResult::rejected(format!(
                "grpc {}: {}",
                status.code, status.message
            )));
        }
        let response = PairResponse::decode(&response_bytes.unwrap_or_default())?;
        let outcome = self.inner.pairing.on_pair_response(
            &request_id,
            &response,
            Some(&observed),
            expected_fingerprint,
            target_device_id,
            host,
            port,
        )?;
        let result = match outcome {
            ClientOutcome::Rejected { message } => PairResult::rejected(message),
            ClientOutcome::Paired {
                peer_info,
                token,
                observed_fingerprint,
                events,
            } => {
                self.inner.apply_pairing_events(events);
                PairResult {
                    accepted: true,
                    message: String::new(),
                    peer_info: Some(peer_info),
                    token: Some(token),
                    observed_fingerprint: Some(observed_fingerprint),
                }
            }
            ClientOutcome::Confirm { request: confirm } => {
                // 两阶段第二阶段:签名确认,对方落库后本地落库。
                let confirm_result = (|| -> Result<PairResult> {
                    let (bytes, status) =
                        client.call_unary(PATH_PAIR_CONFIRM, &[], &confirm.encode())?;
                    if !status.is_ok() {
                        return Ok(PairResult::rejected(format!(
                            "grpc {}: {}",
                            status.code, status.message
                        )));
                    }
                    let confirm_response = PairConfirmResponse::decode(&bytes)?;
                    let outcome = self.inner.pairing.on_confirm_response(
                        &request_id,
                        &confirm_response,
                        now_ms(),
                    )?;
                    Ok(match outcome {
                        ClientOutcome::Paired {
                            peer_info,
                            token,
                            observed_fingerprint,
                            events,
                        } => {
                            self.inner.apply_pairing_events(events);
                            PairResult {
                                accepted: true,
                                message: String::new(),
                                peer_info: Some(peer_info),
                                token: Some(token),
                                observed_fingerprint: Some(observed_fingerprint),
                            }
                        }
                        ClientOutcome::Rejected { message } => PairResult::rejected(message),
                        ClientOutcome::Confirm { .. } => {
                            PairResult::rejected("unexpected confirm state")
                        }
                    })
                })();
                confirm_result?
            }
        };
        client.shutdown();
        Ok(result)
    }

    /// 取消挂起的主动配对(通知对端完成为拒绝)。
    pub fn cancel_pair_request(&self, target_device_id: &str) {
        let Some(cancel) = self.inner.pairing.cancel_outgoing_request(target_device_id) else {
            return;
        };
        if cancel.port <= 0 {
            return;
        }
        if let Ok(client) = Client::connect_host(&cancel.host, cancel.port as u16, None) {
            let _ = client.call_unary(PATH_PAIR_CANCEL, &[], &cancel.request.encode());
            client.shutdown();
        }
    }

    /// 解除配对:本地先清 + 入箱,再拨号通知对方(阻塞至多
    /// 连接超时;对方离线留在出箱由发现/维护线程补发)。
    pub fn unpair(&self, device_id: &str) -> Result<()> {
        let outcome = self.inner.pairing.unpair_local(device_id)?;
        self.inner.apply_pairing_events(outcome.events);
        if outcome.peer.is_some() {
            self.inner.flush_unpair_outbox();
        }
        Ok(())
    }

    // -------------------------------------------------------- tap / OOB

    /// 开启免 PIN 配对窗口,返回 tap 令牌(2 分钟有效;载荷
    /// 组装归上层,对应 Dart enableTapPairing 的令牌部分)。
    pub fn generate_tap_token(&self) -> Result<String> {
        self.inner.pairing.generate_tap_token(now_ms())
    }

    pub fn revoke_tap_token(&self) {
        self.inner.pairing.revoke_tap_token();
    }

    /// 凭 tap 令牌配对(连接 pin 展示方指纹;阻塞)。
    pub fn pair_via_tap(
        &self,
        host: &str,
        port: i32,
        tap_token: &str,
        expected_fingerprint: &str,
        expected_device_id: Option<&str>,
    ) -> Result<PairResult> {
        let request = self.inner.pairing.begin_tap_pair(tap_token);
        let client = Client::connect_host(host, port as u16, Some(expected_fingerprint))?;
        let observed = client.observed_fingerprint().to_string();
        let (bytes, status) = client.call_unary(PATH_PAIR_WITH_TAP, &[], &request.encode())?;
        client.shutdown();
        if !status.is_ok() {
            return Ok(PairResult::rejected(format!(
                "grpc {}: {}",
                status.code, status.message
            )));
        }
        let response = pairing::TapPairResponse::decode(&bytes)?;
        let outcome = self.inner.pairing.on_tap_response(
            &response,
            Some(&observed),
            expected_fingerprint,
            expected_device_id,
            host,
            port,
            now_ms(),
        )?;
        Ok(match outcome {
            ClientOutcome::Paired {
                peer_info,
                token,
                observed_fingerprint,
                events,
            } => {
                self.inner.apply_pairing_events(events);
                PairResult {
                    accepted: true,
                    message: String::new(),
                    peer_info: Some(peer_info),
                    token: Some(token),
                    observed_fingerprint: Some(observed_fingerprint),
                }
            }
            ClientOutcome::Rejected { message } => PairResult::rejected(message),
            ClientOutcome::Confirm { .. } => PairResult::rejected("unexpected tap state"),
        })
    }

    /// 本机当前局域网地址候选 "IP:端口"(多网卡列全,
    /// 非回环/非链路本地 IPv4 + 实际 gRPC 端口,缺省
    /// 47520)。设备页/二维码页展示供手动配对核对;
    /// 壳有更准的系统枚举时与本结果取并集。
    pub fn local_lan_addresses(&self) -> Vec<String> {
        let port = self.grpc_port();
        let mut out: Vec<String> = Vec::new();
        for ip in local_ipv4_addresses() {
            if ip.starts_with("169.254.") {
                continue;
            }
            let text = format!("{ip}:{port}");
            if !out.contains(&text) {
                out.push(text);
            }
        }
        out
    }

    /// 生成局域网配对二维码:开启一次性 tap 窗口并组装
    /// LLT1 载荷。`addresses` 为壳枚举的候选("host:port"
    /// 或裸 IP,裸 IP 补本机实际 gRPC 端口,缺省 47520);
    /// None/空时内核枚举本机非回环 IPv4。无可用地址时
    /// 明确报错且不开启 tap 窗口——生成一张扫了也连不上
    /// 的码只会误导用户,不如当场说清改用远程码。
    pub fn make_lan_pair_code(&self, addresses: Option<&[String]>) -> Result<LanPairCode> {
        let port = self.grpc_port();
        let mut candidates: Vec<String> = Vec::new();
        let push = |candidates: &mut Vec<String>, host: &str, port: u16| {
            let text = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            };
            if !candidates.contains(&text) {
                candidates.push(text);
            }
        };
        match addresses {
            Some(list) if !list.is_empty() => {
                for entry in list {
                    let entry = entry.trim();
                    if entry.is_empty() {
                        continue;
                    }
                    if let Some((host, p)) = crate::oob::parse_lan_address(entry) {
                        push(&mut candidates, &host, p);
                    } else if !entry.contains(':') || entry.parse::<IpAddr>().is_ok() {
                        // 裸 IP(壳只枚举到地址):补实际端口。
                        push(&mut candidates, entry, port);
                    }
                    // 其余不合规候选跳过,不整码失败。
                }
            }
            _ => {
                for ip in local_ipv4_addresses() {
                    // 链路本地 169.254 对方基本连不上,不进码。
                    if !ip.starts_with("169.254.") {
                        push(&mut candidates, &ip, port);
                    }
                }
            }
        }
        candidates.truncate(16);
        if candidates.is_empty() {
            return Err(Error::Io(
                "未找到本机局域网 IP,无法生成局域网二维码;                 请确认已连接 Wi-Fi/局域网,或改用远程二维码"
                    .into(),
            ));
        }
        let now = now_ms();
        let tap_token = self.inner.pairing.generate_tap_token(now)?;
        let identity = self.identity();
        let payload = LanOobPayload {
            tap_token,
            addresses: candidates.clone(),
            device_id: identity.device_id.clone(),
            device_name: identity.device_name.clone(),
            fingerprint: identity.fingerprint.clone(),
            created_at_ms: now,
        };
        Ok(LanPairCode {
            code: payload.encode(),
            addresses: candidates,
            expires_at_ms: now + pairing::TAP_TOKEN_TTL_MS,
        })
    }

    /// 撤销局域网配对码:已展示的码立即失效(关 tap 窗口)。
    pub fn revoke_lan_pair_code(&self) {
        self.inner.pairing.revoke_tap_token();
    }

    /// 扫到局域网码(LLT1.)后直连配对:并行 TCP 探测地址
    /// 候选(1.2s,不发令牌),再按码内顺序串行 PairWithTap
    /// (连接 pin 码内指纹,防中间人;串行避免多 RPC 同时
    /// 消费一次性令牌,与 Dart useFirstReachable 同口径)。
    /// 全程不经中转。失败聚合每个候选的原因返回,不吞。
    pub fn accept_lan_pair_code(&self, code: &str) -> Result<PairResult> {
        let payload = LanOobPayload::decode(code)?;
        if payload.device_id == self.device_id() {
            return Err(Error::Format("不能与本机配对"));
        }
        let now = now_ms();
        // 码面时间戳只作过期提示的快速失败;真校验是对方
        // tap 窗口(2 分钟)。留 30s 时钟偏差容忍。
        if payload.created_at_ms > 0
            && now - payload.created_at_ms > pairing::TAP_TOKEN_TTL_MS + 30_000
        {
            return Err(Error::Format(
                "局域网配对码已过期(2 分钟有效),请对方重新生成",
            ));
        }
        let endpoints: Vec<(String, u16)> = payload.endpoints().into_iter().take(16).collect();
        if endpoints.is_empty() {
            return Err(Error::Format("局域网配对码没有有效地址候选(host:port)"));
        }
        // 并行探测:桌面多网卡(VPN/虚拟机)黑洞地址不逐个等超时。
        let probes: Vec<_> = endpoints
            .iter()
            .map(|(host, port)| {
                let (host, port) = (host.clone(), *port);
                std::thread::spawn(move || {
                    let reachable = (host.as_str(), port)
                        .to_socket_addrs()
                        .map(|addrs| {
                            addrs.into_iter().any(|addr| {
                                TcpStream::connect_timeout(&addr, Duration::from_millis(1200))
                                    .is_ok()
                            })
                        })
                        .unwrap_or(false);
                    reachable
                })
            })
            .collect();
        let reachable: Vec<bool> = probes
            .into_iter()
            .map(|t| t.join().unwrap_or(false))
            .collect();
        if !reachable.iter().any(|r| *r) {
            let tried = endpoints
                .iter()
                .map(|(h, p)| format!("{h}:{p}"))
                .collect::<Vec<_>>()
                .join("、");
            return Err(Error::Io(format!(
                "局域网直连失败:码内地址均不可达({tried});                 请确认两台设备在同一局域网、对方 LittleLaw 已打开,                 或改扫远程二维码"
            )));
        }
        let expected_id = if payload.device_id.is_empty() {
            None
        } else {
            Some(payload.device_id.as_str())
        };
        let mut failures: Vec<String> = Vec::new();
        for ((host, port), ok) in endpoints.iter().zip(reachable.iter()) {
            if !ok {
                continue;
            }
            match self.pair_via_tap(
                host,
                *port as i32,
                &payload.tap_token,
                &payload.fingerprint,
                expected_id,
            ) {
                Ok(result) if result.accepted => return Ok(result),
                Ok(result) => failures.push(format!(
                    "{host}:{port} 对方拒绝:{}",
                    if result.message.is_empty() {
                        "未知原因".to_string()
                    } else {
                        result.message
                    }
                )),
                Err(e) => failures.push(format!("{host}:{port} {e}")),
            }
        }
        Err(Error::Io(format!(
            "局域网直连配对失败(未走中转):{}。             若提示令牌无效/过期,请对方重新生成局域网二维码再扫",
            failures.join(";")
        )))
    }

    /// 开始远程邀请,返回共享令牌(上层组装 offer 引导包)。
    pub fn begin_remote_offer(&self) -> Result<String> {
        let token = self.inner.pairing.begin_remote_offer(now_ms())?;
        self.inner.sync_rendezvous_peers(false);
        Ok(token)
    }

    pub fn cancel_remote_offer(&self) {
        self.inner.pairing.cancel_remote_offer();
        self.inner.sync_rendezvous_peers(false);
    }

    /// 应用 offer 引导包完成配对入账。
    pub fn accept_remote_offer(&self, blob: &OobBlob) -> Result<Peer> {
        let outcome = self.inner.pairing.accept_remote_offer(blob, now_ms())?;
        let peer = outcome.peer.clone();
        self.inner.apply_pairing_events(outcome.events);
        self.inner.sync_rendezvous_peers(false);
        Ok(peer)
    }

    /// 应用 answer 引导包完成配对入账。
    pub fn accept_remote_answer(&self, blob: &OobBlob) -> Result<Peer> {
        let outcome = self.inner.pairing.accept_remote_answer(blob, now_ms())?;
        let peer = outcome.peer.clone();
        self.inner.apply_pairing_events(outcome.events);
        self.inner.sync_rendezvous_peers(false);
        Ok(peer)
    }

    /// 把 answer 引导包直连回传给邀请方(连接 pin 其指纹)。
    pub fn deliver_answer_to(
        &self,
        host: &str,
        port: i32,
        answer_blob: &str,
        inviter_fingerprint: &str,
    ) -> Result<()> {
        let request = self.inner.pairing.begin_deliver_answer(answer_blob);
        let client = Client::connect_host(host, port as u16, Some(inviter_fingerprint))?;
        let (bytes, status) =
            client.call_unary(PATH_PAIR_DELIVER_ANSWER, &[], &request.encode())?;
        client.shutdown();
        if !status.is_ok() {
            return Err(Error::Io(format!(
                "deliver answer grpc {}: {}",
                status.code, status.message
            )));
        }
        let response = pairing::DeliverAnswerResponse::decode(&bytes)?;
        if response.ok {
            Ok(())
        } else {
            Err(Error::Io(format!(
                "deliver answer rejected: {}",
                response.message
            )))
        }
    }

    // -------------------------------------------------------- 聊天

    pub fn send_text(&self, peer_id: &str, text: &str) -> Result<Message> {
        self.send_text_with(peer_id, text, "", 0)
    }

    pub fn send_text_with(
        &self,
        peer_id: &str,
        text: &str,
        entities: &str,
        expire_after_sec: i32,
    ) -> Result<Message> {
        let outcome = self.inner.sync.send_text(
            peer_id,
            text,
            entities,
            expire_after_sec,
            &SendOptions::default(),
        )?;
        let message = outcome.message.clone();
        self.inner.apply_sync_outcome(outcome);
        message.ok_or(Error::Io("send_text produced no message".into()))
    }

    pub fn edit_message(&self, msg_id: &str, text: &str, entities: &str) -> Result<bool> {
        let outcome = self.inner.sync.edit_message(msg_id, text, entities)?;
        let ok = outcome.ok.unwrap_or(false);
        self.inner.apply_sync_outcome(outcome);
        Ok(ok)
    }

    pub fn delete_messages(
        &self,
        peer_id: &str,
        msg_ids: &[String],
        clear_all: bool,
    ) -> Result<()> {
        let outcome = self
            .inner
            .sync
            .delete_messages(peer_id, msg_ids, clear_all)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    pub fn send_clipboard(&self, peer_id: &str, text: &str) -> Result<()> {
        let outcome = self.inner.sync.send_clipboard(peer_id, text)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    pub fn mark_read(&self, conv_key: &str) -> Result<()> {
        let outcome = self.inner.sync.mark_read(conv_key)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    pub fn set_reaction(&self, conv_key: &str, msg_id: &str, emoji: &str) -> Result<()> {
        let outcome = self.inner.sync.set_reaction(conv_key, msg_id, emoji)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    /// 确保到已配对对端的连出会话(地址缺省用 store 记录)。
    pub fn ensure_session(&self, peer_id: &str, host: Option<&str>, port: Option<i32>) {
        if let Some(peer) = self.peer_by_id(peer_id) {
            let host = host
                .map(|h| h.to_string())
                .or_else(|| peer.last_host.clone())
                .unwrap_or_default();
            let port = port
                .or_else(|| peer.last_port.map(|p| p as i32))
                .unwrap_or(0);
            self.inner.ensure_session(peer_id, &host, port);
        }
    }

    /// 强断某对端全部链路(下次发现/复活扫描会重拨)。
    pub fn force_disconnect(&self, peer_id: &str) {
        self.inner.force_disconnect(peer_id);
    }

    // -------------------------------------------------------- 文件

    /// 发送文件:提交文件消息同步到对端,本体等对端拉取
    /// (对应 Dart `sendFileTo`)。本端消息直接标记完成。
    pub fn send_file(
        &self,
        peer_id: &str,
        file_path: &Path,
        options: &SendFileOptions,
    ) -> Result<Message> {
        let chat = self.prepare_file_message(file_path, options)?;
        let file_id = chat.file_id.clone();
        let outcome =
            self.inner
                .sync
                .commit_file_message(peer_id, &chat, &SendOptions::default())?;
        let message = outcome.message.clone();
        self.inner.apply_sync_outcome(outcome);
        self.finish_send_file(&file_id, file_path, message.as_ref(), peer_id);
        message.ok_or(Error::Io("send_file produced no message".into()))
    }

    /// 发送群文件:元数据扇出全体成员,各成员向本机拉取。
    pub fn send_group_file(
        &self,
        group_id: &str,
        file_path: &Path,
        options: &SendFileOptions,
    ) -> Result<Message> {
        let chat = self.prepare_file_message(file_path, options)?;
        let file_id = chat.file_id.clone();
        let outcome =
            self.inner
                .sync
                .commit_group_file_message(group_id, &chat, &SendOptions::default())?;
        let message = outcome.message.clone();
        self.inner.apply_sync_outcome(outcome);
        self.finish_send_file(&file_id, file_path, message.as_ref(), group_id);
        message.ok_or(Error::Io("send_group_file produced no message".into()))
    }

    fn prepare_file_message(
        &self,
        file_path: &Path,
        options: &SendFileOptions,
    ) -> Result<ChatMessage> {
        let meta = fs::metadata(file_path).map_err(|_| Error::Arg("file not found"))?;
        let hash = sha256_file_hex(file_path)?;
        Ok(ChatMessage {
            msg_id: uuid_v4()?,
            op_seq: 0,
            lamport: 0,
            created_at_ms: now_ms(),
            kind: options.kind.unwrap_or_else(|| kind_for_path(file_path)) as i32,
            text: options.caption.clone(),
            file_id: uuid_v4()?,
            file_name: file_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into()),
            file_size: meta.len() as i64,
            file_sha256: hash,
            conv_peer: String::new(),
            sender: String::new(),
            group_id: String::new(),
            duration_ms: options.duration_ms as i32,
            read: false,
            entities: options.entities.clone(),
            expire_after_sec: options.expire_after_sec,
            album_id: options.album_id.clone(),
            spoiler: options.spoiler,
            edited: false,
            present: 0,
            unknown: Vec::new(),
        })
    }

    fn finish_send_file(
        &self,
        file_id: &str,
        file_path: &Path,
        message: Option<&Message>,
        peer_id: &str,
    ) {
        // 注册供源(信封 + FetchFile 反查都靠它)。
        self.inner.transfer.lock().unwrap().register_source(
            file_id.to_string(),
            Arc::new(PathSource::new(file_path.to_path_buf())),
        );
        if let Some(msg) = message {
            let _ = self.inner.store.update_file_state(
                &msg.msg_id,
                Message::FILE_STATE_DONE,
                Some(&file_path.to_string_lossy()),
            );
            self.inner
                .emit(EngineEvent::Transfer(TransferEvent::Progress(
                    crate::transfer::TransferProgress {
                        file_id: file_id.to_string(),
                        msg_id: msg.msg_id.clone(),
                        peer_id: peer_id.to_string(),
                        file_name: msg.file_name.clone().unwrap_or_default(),
                        total_bytes: msg.file_size.unwrap_or(0).max(0) as u64,
                        done_bytes: msg.file_size.unwrap_or(0).max(0) as u64,
                        direction: crate::transfer::Direction::Send,
                        state: crate::transfer::ProgressState::Done,
                        error: None,
                        via: "envelope",
                        bytes_per_sec: 0,
                    },
                )));
        }
    }

    /// 手动拉取文件(auto_accept_files 关闭时由上层触发)。
    /// 后台线程执行,进度经事件 channel 上报。
    pub fn receive_file(&self, peer_id: &str, msg: &Message) {
        let inner = self.inner.clone();
        let (peer_id, msg) = (peer_id.to_string(), msg.clone());
        std::thread::spawn(move || inner.receive_file(&peer_id, &msg));
    }

    /// 取消接收(.part 保留可断点再拉)。
    pub fn cancel_receive(&self, file_id: &str) {
        self.inner
            .cancelled_receives
            .lock()
            .unwrap()
            .insert(file_id.to_string());
        let outcome = {
            let mut transfer = self.inner.transfer.lock().unwrap();
            transfer.cancel_receive(file_id)
        };
        self.inner.apply_transfer_outcome(outcome);
    }

    // -------------------------------------------------------- 资料/改名

    /// 改设备名:持久化 + 广播资料给已配对设备。
    pub fn rename_device(&self, new_name: &str) -> Result<()> {
        {
            let mut identity = self.inner.identity.lock().unwrap();
            identity.rename(&self.inner.data_dir, new_name)?;
            self.inner
                .sync
                .set_profile(Some(profile_of(&identity, &self.inner.data_dir)));
        }
        let outcome = self.inner.sync.broadcast_profile()?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    pub fn avatar_dir(&self) -> PathBuf {
        self.inner.avatar_dir.clone()
    }

    /// 启动自检的旧 .llenc 自动迁移报告(显式开保险库时
    /// 为 None;未发现旧文件时 scanned=0)。
    pub fn vault_migration_report(&self) -> Option<VaultMigrationReport> {
        self.inner.vault_migration.lock().unwrap().clone()
    }

    pub fn inbox_dir(&self) -> PathBuf {
        self.inner.inbox_dir.clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ------------------------------------------------------------ 头像/群聊门面

impl Engine {
    pub fn my_avatar_path(&self) -> PathBuf {
        self.inner.avatar_dir.join("me.png")
    }

    pub fn my_avatar_sync_path(&self) -> PathBuf {
        self.inner.avatar_dir.join("me.sync.png")
    }

    pub fn peer_avatar_path(&self, device_id: &str) -> PathBuf {
        self.inner.avatar_dir.join(format!("peer_{device_id}.png"))
    }

    pub fn group_avatar_path(&self, group_id: &str) -> PathBuf {
        self.inner.avatar_dir.join(format!("group_{group_id}.png"))
    }

    /// 设置我的头像:原图落 me.png,sync_bytes 落 me.sync.png
    /// (互传档 ≤96KiB,由上层压缩;缺省原样),广播资料。
    pub fn set_my_avatar(&self, png_bytes: &[u8], sync_bytes: Option<&[u8]>) -> Result<()> {
        if png_bytes.len() > 8 * 1024 * 1024 {
            return Err(Error::Arg("avatar image too large"));
        }
        fs::create_dir_all(&self.inner.avatar_dir)?;
        fs::write(self.my_avatar_path(), png_bytes)?;
        fs::write(self.my_avatar_sync_path(), sync_bytes.unwrap_or(png_bytes))?;
        self.refresh_profile_and_broadcast()
    }

    pub fn remove_my_avatar(&self) -> Result<()> {
        let _ = fs::remove_file(self.my_avatar_path());
        let _ = fs::remove_file(self.my_avatar_sync_path());
        self.refresh_profile_and_broadcast()
    }

    fn refresh_profile_and_broadcast(&self) -> Result<()> {
        {
            let identity = self.inner.identity.lock().unwrap();
            self.inner
                .sync
                .set_profile(Some(profile_of(&identity, &self.inner.data_dir)));
        }
        let outcome = self.inner.sync.broadcast_profile()?;
        self.inner.apply_sync_outcome(outcome);
        self.inner
            .emit(EngineEvent::Sync(SyncEvent::ProfileReceived {
                peer_id: self.device_id(),
                profile: profile_of(&self.identity(), &self.inner.data_dir),
            }));
        Ok(())
    }

    pub fn conversation_summaries(&self) -> Result<Vec<ConvSummary>> {
        self.inner.store.conversation_summaries(&self.device_id())
    }

    pub fn groups(&self) -> Vec<Group> {
        self.inner.store.all_groups().unwrap_or_default()
    }

    pub fn group_by_id(&self, group_id: &str) -> Option<Group> {
        self.inner.store.get_group(group_id).ok().flatten()
    }

    fn group_avatar_bytes(&self, group_id: &str) -> Vec<u8> {
        fs::read(
            self.inner
                .avatar_dir
                .join(format!("group_{group_id}.sync.png")),
        )
        .unwrap_or_default()
    }

    fn broadcast_group(
        &self,
        group: &Group,
        extra_targets: &[String],
        dissolve: bool,
    ) -> Result<()> {
        let avatar = self.group_avatar_bytes(&group.id);
        let outcome =
            self.inner
                .sync
                .broadcast_group_sync(group, extra_targets, dissolve, &avatar)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    /// 创建群(成员含本机自动加入)并扇出群定义。
    pub fn create_group(&self, name: &str, member_device_ids: &[String]) -> Result<Group> {
        let mut member_ids = vec![self.device_id()];
        for id in member_device_ids {
            if !member_ids.contains(id) {
                member_ids.push(id.clone());
            }
        }
        let group = Group {
            id: uuid_v4()?,
            name: name.to_string(),
            created_at_ms: now_ms(),
            member_ids,
        };
        self.inner.store.insert_group(&group)?;
        self.broadcast_group(&group, &[], false)?;
        Ok(group)
    }

    pub fn rename_group(&self, group_id: &str, new_name: &str) -> Result<()> {
        let Some(mut group) = self.group_by_id(group_id) else {
            return Ok(());
        };
        group.name = new_name.to_string();
        self.inner.store.insert_group(&group)?;
        self.broadcast_group(&group, &[], false)
    }

    pub fn add_group_members(&self, group_id: &str, ids: &[String]) -> Result<()> {
        let Some(mut group) = self.group_by_id(group_id) else {
            return Ok(());
        };
        for id in ids {
            if !group.member_ids.contains(id) {
                group.member_ids.push(id.clone());
            }
        }
        self.inner.store.insert_group(&group)?;
        self.broadcast_group(&group, ids, false)
    }

    pub fn remove_group_members(&self, group_id: &str, ids: &[String]) -> Result<()> {
        let Some(mut group) = self.group_by_id(group_id) else {
            return Ok(());
        };
        let my_id = self.device_id();
        let removed: Vec<String> = ids.iter().filter(|id| *id != &my_id).cloned().collect();
        if removed.is_empty() {
            return Ok(());
        }
        group.member_ids.retain(|id| !removed.contains(id));
        self.inner.store.insert_group(&group)?;
        self.broadcast_group(&group, &removed, false)
    }

    /// 退群:本地删定义保留历史,其余成员收到更新;只剩自己解散。
    pub fn leave_group(&self, group_id: &str) -> Result<()> {
        let Some(mut group) = self.group_by_id(group_id) else {
            return Ok(());
        };
        let my_id = self.device_id();
        group.member_ids.retain(|id| id != &my_id);
        if group.member_ids.is_empty() {
            return self.dissolve_group(group_id);
        }
        self.inner.store.delete_group(group_id, true)?;
        self.broadcast_group(&group, &[], false)?;
        self.inner.emit(EngineEvent::Sync(SyncEvent::GroupSynced {
            group_id: group_id.to_string(),
        }));
        Ok(())
    }

    /// 解散群:通知全体成员,各端删除群与消息。
    pub fn dissolve_group(&self, group_id: &str) -> Result<()> {
        let Some(group) = self.group_by_id(group_id) else {
            return Ok(());
        };
        self.broadcast_group(&group, &[], true)?;
        self.inner.store.delete_group(group_id, false)?;
        self.inner.emit(EngineEvent::Sync(SyncEvent::GroupSynced {
            group_id: group_id.to_string(),
        }));
        Ok(())
    }

    pub fn set_group_avatar(
        &self,
        group_id: &str,
        png_bytes: &[u8],
        sync_bytes: Option<&[u8]>,
    ) -> Result<()> {
        let Some(group) = self.group_by_id(group_id) else {
            return Ok(());
        };
        fs::create_dir_all(&self.inner.avatar_dir)?;
        fs::write(self.group_avatar_path(group_id), png_bytes)?;
        fs::write(
            self.inner
                .avatar_dir
                .join(format!("group_{group_id}.sync.png")),
            sync_bytes.unwrap_or(png_bytes),
        )?;
        self.broadcast_group(&group, &[], false)
    }

    pub fn send_group_text(&self, group_id: &str, text: &str) -> Result<Message> {
        let outcome =
            self.inner
                .sync
                .send_group_text(group_id, text, "", 0, &SendOptions::default())?;
        let message = outcome.message.clone();
        self.inner.apply_sync_outcome(outcome);
        message.ok_or(Error::Io("send_group_text produced no message".into()))
    }

    pub fn send_group_clipboard(&self, group_id: &str, text: &str) -> Result<()> {
        let outcome = self.inner.sync.send_group_clipboard(group_id, text)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    pub fn delete_group_messages(
        &self,
        group_id: &str,
        msg_ids: &[String],
        clear_all: bool,
    ) -> Result<()> {
        let outcome = self
            .inner
            .sync
            .delete_group_messages(group_id, msg_ids, clear_all)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    pub fn load_group_messages(&self, group_id: &str, limit: i64) -> Result<Vec<Message>> {
        self.inner
            .store
            .list_messages(&Group::conv_id_of(group_id), limit, None, None)
    }

    /// 重发消息:自己发的重推元数据;收到的文件消息重新拉取。
    pub fn resend_message(&self, msg_id: &str) -> Result<()> {
        let Some(msg) = self.inner.store.get_message(msg_id)? else {
            return Ok(());
        };
        let mine =
            msg.sender_id == self.device_id() || self.inner.store.is_self_device(&msg.sender_id)?;
        if !mine {
            if Message::has_file_payload(msg.kind) && msg.file_id.is_some() {
                let conv_key = if let Some(gid) = msg.conv_id.strip_prefix("g:") {
                    gid.to_string()
                } else {
                    msg.conv_id
                        .split(':')
                        .find(|p| *p != self.device_id())
                        .unwrap_or(&msg.conv_id)
                        .to_string()
                };
                self.receive_file(&conv_key, &msg);
            }
            return Ok(());
        }
        let outcome = self.inner.sync.repush_message(msg_id)?;
        self.inner.apply_sync_outcome(outcome);
        Ok(())
    }

    pub fn search_messages(&self, query: &str, limit: i64) -> Result<Vec<Message>> {
        self.inner.store.search_messages(query, limit)
    }
}

fn profile_of(identity: &Identity, data_dir: &Path) -> ProfileUpdate {
    let sync_avatar = data_dir.join("avatars").join("me.sync.png");
    let avatar_png = fs::read(&sync_avatar)
        .ok()
        .filter(|b| b.len() <= 96 * 1024)
        .unwrap_or_default();
    ProfileUpdate {
        device_name: identity.device_name.clone(),
        avatar_png,
        op_seq: 0,
        present: 0,
        unknown: Vec::new(),
    }
}

fn is_connection_refused(error: &Error) -> bool {
    match error {
        Error::Io(msg) => {
            msg.contains("Connection refused")
                || msg.contains("connection refused")
                || msg.contains("os error 111")
                || msg.contains("os error 10061")
        }
        _ => false,
    }
}
