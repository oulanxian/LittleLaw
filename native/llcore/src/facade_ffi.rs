//! C ABI 增补(阶段 5):门面引擎句柄 + JSON 方法分发。
//!
//! 单一 `llcore_engine` 句柄聚合 store + sync + discovery + pairing +
//! transfer + rendezvous + remote(远控信令/授权状态机),供各平台
//! 壳只绑一对 create/close/call:
//! - 构造入参为 JSON(见 [`llcore_engine_create`]):`dataDir` /
//!   `deviceId` / `identity` 材料按各模块需要取用,身份缺省从
//!   `dataDir` 加载或创建,store 缺省 `<dataDir>/littlelaw.db`;
//! - 方法名以模块前缀区分:`discovery.` / `pairing.` / `transfer.` /
//!   `rendezvous.` / `remote.` / `sync.` / `store.` / `engine.`。
//!   `remote.` 接 remote.rs 双状态机(主控+被控):信令载荷
//!   `{kind:"remote",messageBase64}` 经 rendezvous signal 加密
//!   通道收发,两模式均真路由(sans-IO 帧进 outcome.frames 由
//!   壳写 WS;transport 经真节点 Engine::send_signal 直写中转
//!   WS,入站 signal 在 pollEvents 拦截转 module=remote 事件);
//!   中转未配置/未连接时出站排队,outcome.transportRouted=false
//!   + queuedSignals 如实标注,连接恢复后 tick/pollEvents 冲刷;
//!   键鼠注入不在 facade 内执行,门控通过的输入以 remoteInput
//!   事件交平台注入层。`sync.` 与
//!   `store.` 转发既有分发(方法名剥前缀后与 llcore_sync_call /
//!   llcore_store_call 完全一致,结果形状不变),其余直调各模块
//!   sans-IO 状态机;
//! - outcome 统一为 JSON 对象:`outgoing`(待发信封/数据报)、
//!   `events`(UI/传输层事件)、`frames` + `actions`(rendezvous)、
//!   `completions` + `response`(pairing)按模块映射,字节一律
//!   base64(`*Base64` 字段);纯查询方法另带具名字段;
//! - 时间/熵可注入:各方法可选 `nowMs` / `randU32`,缺省取系统
//!   时钟/随机源(状态机本身仍不读时钟);
//! - 探长重试约定同 llcore_sync_call:ERR_BUFFER 后以逐字节相同
//!   request 连续重试只回放缓存结果,不重复副作用。
//!
//! 门面胶水(本地行为,不改线协议):pairing 的 PeerPaired /
//! PeerRemoved 自动同步 rendezvous 对端令牌表;rendezvous 的
//! Connected / Disconnected 自动告知 sync.setRendezvousConnected;
//! transfer 的 FileStateChanged 自动落 store;discovery 接受的
//! 已配对设备自动刷新 store 的 lastHost/lastPort/lastSeen。
//! 其余跨模块路由(sync 文件事件 → transfer、rendezvous mail →
//! sync.handleIncoming 等)仍由壳按 outcome 显式转发。
//!
//! transport 模式(config.transport.enabled=true,须 dataDir):
//! 构造即真启动 crate::engine::Engine(TLS/gRPC 服务端、UDP
//! 发现广播/监听、连出会话、维护线程推进 transfer/pairing
//! tick、可选中转 WS),真节点为唯一数据源:discovery.current
//! 是真发现表、sync.linkKind 是真链路、sync.sendText 真投递
//! (离线落库排队,重连 Hello 重放补投)、store.* 直读真节点
//! store;事件经 engine.pollEvents/engine.tick drain,主动
//! 配对/解绑异步执行并以 pairCompleted/unpairCompleted 事件
//! 回报。未覆盖的 sans-IO 方法在该模式明确报错,不读陈旧状态。
//!
//! 方法表见 llcore.h 的 llcore_engine_call 注释。

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::{mpsc, Arc, Mutex};

use crate::crypto::FileVault;
use crate::discovery::{self, DatagramOutcome, DiscoveryTracker, RejectReason};
use crate::error::{Error, Result, LLCORE_ERR_ARG, LLCORE_ERR_BUFFER, LLCORE_OK};
use crate::identity::{fingerprint_of_cert_pem, Identity};
use crate::json::{self, Value};
use crate::oob::OobBlob;
use crate::pairing::{self, PairingManager};
use crate::proto::{Envelope, FileData, FileDataAck, FileFetchRequest, Payload};
use crate::remote::{
    self, Capability, ControllerConfig, ControllerEvent, DisplayInfo, HostConfig, HostEvent,
    InputEvent, Modifiers, MouseButton, Permissions, RemoteController, RemoteHost, RemoteMessage,
    RequestOptions, SessionInfo,
};
use crate::remote_public::{
    self, AuditEvent, DeviceId, PublicController, PublicEvent, PublicHost, PublicOutcome,
};
use crate::rendezvous::{self, IceCandidate, RendezvousClient, RendezvousConfig};
use crate::store::{now_ms, Store};
use crate::store_ffi::{group_to_json, message_to_json, peer_to_json};
use crate::sync::{Outgoing, SyncEngine};
use crate::transfer::{
    MemorySink, MemorySinkState, MemorySource, PartFileSink, PathSource, ReceiveRequest,
    TransferConfig, TransferEvent, TransferFailReason, TransferManager, TransferOutcome,
    TransferProgress,
};
use crate::util::{base64_decode, base64_encode};

fn guard<F: FnOnce() -> c_int>(f: F) -> c_int {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(_) => LLCORE_ERR_ARG,
    }
}

/// # Safety
/// ptr 须可读 len 字节;len=0 时可为空。
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() {
        return None;
    }
    Some(slice::from_raw_parts(ptr, len))
}

/// # Safety
/// 同上,且内容须为 UTF-8。
unsafe fn text<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    std::str::from_utf8(bytes(ptr, len)?).ok()
}

// ------------------------------------------------------------ 引擎聚合

/// transport 模式的真节点:crate::engine::Engine 已启动
/// TLS/gRPC 服务端、UDP 发现、连出会话与维护线程(transfer/
/// pairing tick 在其维护线程内 500ms 推进)。事件经 mpsc 汇聚,
/// 壳以 engine.pollEvents / engine.tick drain;异步配对/解绑
/// 的完成事件也汇入 synthetic 队列一并 drain。
struct LiveNode {
    node: Arc<crate::engine::Engine>,
    events: Mutex<mpsc::Receiver<crate::engine::EngineEvent>>,
    synthetic: Mutex<Vec<Value>>,
    discovery_port: u16,
    discovery_enabled: bool,
}

struct Engine {
    identity: Identity,
    data_dir: Option<PathBuf>,
    grpc_port: Mutex<i32>,
    /// Some = transport 真启动模式:真节点为数据源,方法路由
    /// 见 dispatch_live;None = 既有 sans-IO 模式(默认,兼容
    /// 移动壳与既有测试)。两者共用同一 dataDir/DB(WAL)。
    live: Option<Arc<LiveNode>>,
    store: Arc<Store>,
    sync: SyncEngine,
    discovery: Mutex<DiscoveryTracker>,
    pairing: Mutex<PairingManager>,
    transfer: Mutex<TransferManager>,
    rendezvous: Mutex<RendezvousClient>,
    remote: Mutex<RemoteFacade>,
    /// transfer 内存接收汇的回读句柄(fileId → 状态),供
    /// transfer.memoryData 取回字节;purge/forget 时移除。
    memory_sinks: Mutex<HashMap<String, Arc<Mutex<MemorySinkState>>>>,
    vault_enabled: Mutex<bool>,
}

struct Handle {
    engine: Engine,
    pending: Mutex<Option<(String, Vec<u8>)>>,
}

/// # Safety
/// handle 须为 llcore_engine_create 产出且未关闭。
unsafe fn handle_ref<'a>(handle: *mut c_void) -> Option<&'a Handle> {
    if handle.is_null() {
        return None;
    }
    Some(&*(handle as *const Handle))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 创建门面引擎。config 为 JSON 对象,字段:
/// - `dataDir`:数据目录(身份三文件 / littlelaw.db / vault.key
///   所在);与 `identity` 至少给一个;
/// - `identity`:`{deviceId,deviceName,deviceModel,certPem,keyPem,
///   fingerprint?}` 显式身份材料(壳自备保管时用);缺省从
///   dataDir 加载或创建;
/// - `deviceId`:可选校验值,须与最终身份一致,不一致报错;
/// - `deviceName` / `deviceModel`:新建身份时的缺省名/型号;
/// - `storePath`:缺省 `<dataDir>/littlelaw.db`,无 dataDir 时
///   缺省 `":memory:"`;
/// - `grpcPort`:本机 gRPC 端口(discovery 宣告 / pairing
///   DeviceInfo 用,缺省 0,监听后经 engine.setGrpcPort 更新);
/// - `platform`:pairing DeviceInfo 的平台名,缺省按构建目标;
/// - `discoveryAnnounceIntervalMs` / `pairingRequestTimeoutMs` /
///   `rendezvousEndpoint` / `rendezvousHandshakeTimeoutMs`;
/// - `transfer`:`{chunkSize,ackWindowBytes,maxFrameBytes,
///   stallTimeoutMs,maxRetries,retryDelayMs,ackTimeoutMs}` 覆盖项;
/// - `useVault`:transfer 完成落盘是否 FileVault 加密,缺省有
///   dataDir 时开、无则关;开时须有 dataDir。
///
/// 成功时 *out_handle 写不透明句柄,须以 llcore_engine_close 释放。
/// 构造即把 store 中已配对对端(令牌非空)种入 rendezvous。
///
/// # Safety
/// config 可读 config_len 字节,out_handle 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_engine_create(
    config: *const u8,
    config_len: usize,
    out_handle: *mut *mut c_void,
) -> c_int {
    guard(|| {
        let Some(config) = text(config, config_len) else {
            return LLCORE_ERR_ARG;
        };
        if out_handle.is_null() {
            return LLCORE_ERR_ARG;
        }
        match build_engine(config) {
            Ok(engine) => {
                let h = Handle {
                    engine,
                    pending: Mutex::new(None),
                };
                *out_handle = Box::into_raw(Box::new(h)) as *mut c_void;
                LLCORE_OK
            }
            Err(e) => e.code(),
        }
    })
}

/// 关闭门面引擎并释放句柄(内部 store/sync 等一并释放)。NULL 无操作。
///
/// # Safety
/// handle 须为 llcore_engine_create 产出且未关闭。
#[no_mangle]
pub unsafe extern "C" fn llcore_engine_close(handle: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !handle.is_null() {
            let handle = Box::from_raw(handle as *mut Handle);
            // transport 模式先优雅停真节点(停发现/会话/服务端并
            // join 常驻线程),再释放门面状态机与 store。
            if let Some(live) = &handle.engine.live {
                live.node.shutdown();
            }
            drop(handle);
        }
    }));
}

/// 门面方法分发:request JSON `{"method":"<模块>.<方法>", ...}`,
/// 结果 outcome JSON 写变长输出三元组。探长重试约定同
/// llcore_sync_call(副作用不重复执行)。
///
/// # Safety
/// handle 有效,request 可读,out 可写 out_cap 字节,out_len 可写。
#[no_mangle]
pub unsafe extern "C" fn llcore_engine_call(
    handle: *mut c_void,
    request: *const u8,
    request_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let (Some(h), Some(req)) = (handle_ref(handle), text(request, request_len)) else {
            return LLCORE_ERR_ARG;
        };
        if out_len.is_null() {
            return LLCORE_ERR_ARG;
        }
        // 探长重试:同请求命中缓存则回放,不重复执行副作用。
        // pending 锁全程持有,分发因此串行化(&mut 状态机安全)。
        let mut pending = lock(&h.pending);
        let data = match pending.as_ref() {
            Some((cached_req, cached)) if cached_req == req => cached.clone(),
            _ => {
                *pending = None;
                match dispatch(&h.engine, req) {
                    Ok(value) => value.to_json().into_bytes(),
                    Err(e) => return e.code(),
                }
            }
        };
        *out_len = data.len();
        if out_cap < data.len() {
            *pending = Some((req.to_string(), data));
            return LLCORE_ERR_BUFFER;
        }
        if !data.is_empty() {
            if out.is_null() {
                *pending = Some((req.to_string(), data));
                return LLCORE_ERR_ARG;
            }
            slice::from_raw_parts_mut(out, data.len()).copy_from_slice(&data);
        }
        *pending = None;
        LLCORE_OK
    })
}

fn build_engine(config: &str) -> Result<Engine> {
    let cfg = json::parse(config)?;
    if !cfg.is_object() {
        return Err(arg_err());
    }
    let data_dir = opt_str(&cfg, "dataDir")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(dir) = &data_dir {
        std::fs::create_dir_all(dir)?;
    }

    let identity = match cfg.get("identity") {
        Some(id) if id.is_object() => {
            let cert_pem = req_str(id, "certPem")?.to_string();
            let fingerprint = fingerprint_of_cert_pem(&cert_pem)?;
            if let Some(given) = opt_str(id, "fingerprint").filter(|s| !s.is_empty()) {
                if given != fingerprint {
                    return Err(Error::Arg("identity fingerprint mismatch"));
                }
            }
            Identity {
                device_id: opt_str(id, "deviceId")
                    .filter(|s| !s.is_empty())
                    .or_else(|| opt_str(&cfg, "deviceId"))
                    .ok_or_else(arg_err)?
                    .to_string(),
                device_name: opt_str(id, "deviceName")
                    .or_else(|| opt_str(&cfg, "deviceName"))
                    .unwrap_or("")
                    .to_string(),
                device_model: opt_str(id, "deviceModel")
                    .or_else(|| opt_str(&cfg, "deviceModel"))
                    .unwrap_or("")
                    .to_string(),
                cert_pem,
                key_pem: req_str(id, "keyPem")?.to_string(),
                fingerprint,
            }
        }
        Some(_) => return Err(arg_err()),
        None => {
            let dir = data_dir
                .as_deref()
                .ok_or(Error::Arg("engine config needs dataDir or identity"))?;
            Identity::load_or_create(
                dir,
                opt_str(&cfg, "deviceName"),
                opt_str(&cfg, "deviceModel"),
            )?
        }
    };
    if let Some(expected) = opt_str(&cfg, "deviceId").filter(|s| !s.is_empty()) {
        if expected != identity.device_id {
            return Err(Error::Arg("deviceId mismatch with identity"));
        }
    }
    // 私钥/证书提前校验,坏材料在构造期报错而非配对中途。
    identity.cert_der()?;
    identity.private_scalar()?;

    let store_path = match opt_str(&cfg, "storePath").filter(|s| !s.is_empty()) {
        Some(p) => p.to_string(),
        None => match &data_dir {
            Some(dir) => dir.join("littlelaw.db").to_string_lossy().into_owned(),
            None => ":memory:".to_string(),
        },
    };
    let store = if store_path == ":memory:" {
        Store::open_in_memory()?
    } else {
        Store::open(Path::new(&store_path))?
    };
    let store = Arc::new(store);
    store.set_self_device_id(&identity.device_id);

    let grpc_port = opt_i64(&cfg, "grpcPort", 0).clamp(0, 65535) as i32;

    let mut pairing = match opt_str(&cfg, "platform").filter(|s| !s.is_empty()) {
        Some(platform) => PairingManager::with_platform(
            identity.clone(),
            Arc::clone(&store),
            grpc_port,
            platform,
        )?,
        None => PairingManager::new(identity.clone(), Arc::clone(&store), grpc_port)?,
    };
    if let Some(timeout) = cfg.get("pairingRequestTimeoutMs").and_then(|x| x.as_i64()) {
        pairing.set_request_timeout_ms(timeout);
    }

    let discovery = match cfg
        .get("discoveryAnnounceIntervalMs")
        .and_then(|x| x.as_i64())
    {
        Some(interval) if interval > 0 => {
            DiscoveryTracker::with_announce_interval_ms(identity.device_id.clone(), interval)
        }
        _ => DiscoveryTracker::new(identity.device_id.clone()),
    };

    let mut transfer_cfg = TransferConfig::default();
    if let Some(t) = cfg.get("transfer").filter(|t| t.is_object()) {
        if let Some(n) = t.get("chunkSize").and_then(|x| x.as_i64()) {
            transfer_cfg.chunk_size = n.max(1) as usize;
        }
        if let Some(n) = t.get("ackWindowBytes").and_then(|x| x.as_i64()) {
            transfer_cfg.ack_window_bytes = n.max(1) as u64;
        }
        if let Some(n) = t.get("maxFrameBytes").and_then(|x| x.as_i64()) {
            transfer_cfg.max_frame_bytes = n.max(1) as usize;
        }
        if let Some(n) = t.get("stallTimeoutMs").and_then(|x| x.as_i64()) {
            transfer_cfg.stall_timeout_ms = n;
        }
        if let Some(n) = t.get("maxRetries").and_then(|x| x.as_i64()) {
            transfer_cfg.max_retries = n.max(0) as u32;
        }
        if let Some(n) = t.get("retryDelayMs").and_then(|x| x.as_i64()) {
            transfer_cfg.retry_delay_ms = n;
        }
        if let Some(n) = t.get("ackTimeoutMs").and_then(|x| x.as_i64()) {
            transfer_cfg.ack_timeout_ms = n;
        }
    }
    let mut transfer = TransferManager::new(transfer_cfg);
    let use_vault = match cfg.get("useVault") {
        Some(Value::Bool(b)) => *b,
        // transport 模式落盘加密由真节点 encryptFilesAtRest 决定,
        // 门面 transfer 不再单独开 vault(避免双份 vault.key 语义)。
        _ => data_dir.is_some() && !transport_enabled(&cfg),
    };
    if use_vault {
        let dir = data_dir
            .as_deref()
            .ok_or(Error::Arg("useVault needs dataDir"))?;
        transfer.set_vault(Some(Arc::new(FileVault::open(dir)?)));
    }

    let mut rendezvous = RendezvousClient::new(
        identity.clone(),
        RendezvousConfig {
            endpoint: opt_str(&cfg, "rendezvousEndpoint")
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            handshake_timeout_ms: cfg
                .get("rendezvousHandshakeTimeoutMs")
                .and_then(|x| x.as_i64())
                .filter(|n| *n > 0)
                .map(|n| n as u64)
                .unwrap_or(rendezvous::HANDSHAKE_TIMEOUT_MS),
        },
    )?;
    rendezvous.set_peers(peer_tokens(&store)?);

    let remote = RemoteFacade::new(&cfg, &identity)?;

    // transport 真启动:同一 dataDir 起 crate::engine::Engine
    // (身份三文件与 DB 与门面共用;真节点为在线/投递数据源)。
    let live = if transport_enabled(&cfg) {
        Some(start_live_node(
            &cfg,
            &identity,
            data_dir.as_deref(),
            grpc_port,
        )?)
    } else {
        None
    };
    let grpc_port = match &live {
        Some(live) => live.node.grpc_port() as i32,
        None => grpc_port,
    };

    Ok(Engine {
        sync: SyncEngine::new(Arc::clone(&store), identity.device_id.clone()),
        identity,
        data_dir,
        grpc_port: Mutex::new(grpc_port),
        store,
        discovery: Mutex::new(discovery),
        pairing: Mutex::new(pairing),
        transfer: Mutex::new(transfer),
        rendezvous: Mutex::new(rendezvous),
        remote: Mutex::new(remote),
        memory_sinks: Mutex::new(HashMap::new()),
        vault_enabled: Mutex::new(use_vault),
        live,
    })
}

/// store 已配对对端 → rendezvous 令牌表(空令牌不入表)。
fn peer_tokens(store: &Store) -> Result<Vec<(String, String)>> {
    Ok(store
        .all_peers()?
        .into_iter()
        .filter(|p| !p.token.is_empty())
        .map(|p| (p.device_id, p.token))
        .collect())
}

// ------------------------------------------------------------ JSON 工具

fn arg_err() -> Error {
    Error::Arg("missing or invalid engine call field")
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn sv(x: &str) -> Value {
    Value::str(x.to_string())
}

fn iv(x: i64) -> Value {
    Value::int(x)
}

fn uv(x: u64) -> Value {
    Value::int(i64::try_from(x).unwrap_or(i64::MAX))
}

fn bv(x: bool) -> Value {
    Value::Bool(x)
}

fn strs(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| sv(s)).collect())
}

fn opt_sv(x: &Option<String>) -> Value {
    match x {
        Some(s) => sv(s),
        None => Value::Null,
    }
}

fn req_str<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key).and_then(|x| x.as_str()).ok_or_else(arg_err)
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

fn req_i64(v: &Value, key: &str) -> Result<i64> {
    v.get(key).and_then(|x| x.as_i64()).ok_or_else(arg_err)
}

fn opt_i64(v: &Value, key: &str, default: i64) -> i64 {
    v.get(key).and_then(|x| x.as_i64()).unwrap_or(default)
}

fn opt_bool(v: &Value, key: &str) -> bool {
    matches!(v.get(key), Some(Value::Bool(true)))
}

fn now_of(v: &Value) -> i64 {
    opt_i64(v, "nowMs", now_ms())
}

fn rand_of(v: &Value) -> u32 {
    if let Some(n) = v.get("randU32").and_then(|x| x.as_i64()) {
        return n as u32;
    }
    let mut b = [0u8; 4];
    if llcrypto::random_bytes(&mut b) {
        u32::from_le_bytes(b)
    } else {
        now_ms() as u32
    }
}

fn req_b64(v: &Value, key: &str) -> Result<Vec<u8>> {
    base64_decode(req_str(v, key)?)
}

fn str_array(v: &Value, key: &str) -> Result<Vec<String>> {
    let arr = v.get(key).and_then(|x| x.as_array()).ok_or_else(arg_err)?;
    arr.iter()
        .map(|x| x.as_str().map(|s| s.to_string()).ok_or_else(arg_err))
        .collect()
}

/// 统一 outcome:固定 outgoing/events 两键 + 模块具名字段。
fn outcome(outgoing: Value, events: Value, extra: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![("outgoing", outgoing), ("events", events)];
    pairs.extend(extra);
    obj(pairs)
}

fn empty_outcome(extra: Vec<(&str, Value)>) -> Value {
    outcome(Value::Array(Vec::new()), Value::Array(Vec::new()), extra)
}

/// sync/transfer 共用的待发信封形状(与 llcore_sync_call 一致)。
fn outgoing_json(outgoing: &[Outgoing]) -> Value {
    Value::Array(
        outgoing
            .iter()
            .map(|o| {
                obj(vec![
                    ("peerId", sv(&o.peer_id)),
                    ("envelopeBase64", sv(&base64_encode(&o.envelope.encode()))),
                    ("mailboxSafe", bv(o.mailbox_safe)),
                ])
            })
            .collect(),
    )
}

// ------------------------------------------------------------ 分发路由

fn dispatch(engine: &Engine, request: &str) -> Result<Value> {
    let v = json::parse(request)?;
    let method = req_str(&v, "method")?.to_string();
    let Some((module, name)) = method.split_once('.') else {
        return Err(Error::Arg("engine method needs module prefix"));
    };
    // transport 模式:真节点路由优先;未覆盖的方法由
    // dispatch_live 明确拒绝(不落回 sans-IO 陈旧状态),
    // 纯函数类方法在其中放行既有分发。
    if engine.live.is_some() {
        return dispatch_live(engine, module, name, &v);
    }
    match module {
        "engine" => dispatch_engine(engine, name, &v),
        "discovery" => dispatch_discovery(engine, name, &v),
        "pairing" => dispatch_pairing(engine, name, &v),
        "transfer" => dispatch_transfer(engine, name, &v),
        "rendezvous" => dispatch_rendezvous(engine, name, &v),
        "remote" => dispatch_remote(engine, name, &v),
        // 转发既有分发:剥前缀后方法名/字段/结果与独立句柄一致。
        "sync" => crate::sync_ffi::dispatch(&engine.sync, &rewritten(&v, name)),
        "store" => crate::store_ffi::dispatch(&engine.store, &rewritten(&v, name)),
        _ => Err(Error::Arg("unknown engine module")),
    }
}

/// 把 method 换成剥前缀后的名字,重新序列化给既有分发。
fn rewritten(v: &Value, name: &str) -> String {
    match v {
        Value::Object(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(k, val)| {
                    if k == "method" {
                        (k.clone(), sv(name))
                    } else {
                        (k.clone(), val.clone())
                    }
                })
                .collect(),
        )
        .to_json(),
        _ => v.to_json(),
    }
}

// ------------------------------------------------------------ transport 真启动

fn transport_obj(cfg: &Value) -> Option<&Value> {
    cfg.get("transport").filter(|t| t.is_object())
}

fn transport_enabled(cfg: &Value) -> bool {
    matches!(cfg.get("transportEnabled"), Some(Value::Bool(true)))
        || matches!(
            transport_obj(cfg).and_then(|t| t.get("enabled")),
            Some(Value::Bool(true))
        )
}

fn t_i64(t: Option<&Value>, key: &str, default: i64) -> i64 {
    t.and_then(|t| t.get(key))
        .and_then(|x| x.as_i64())
        .unwrap_or(default)
}

fn t_bool(t: Option<&Value>, key: &str, default: bool) -> bool {
    match t.and_then(|t| t.get(key)) {
        Some(Value::Bool(b)) => *b,
        _ => default,
    }
}

fn t_str<'a>(t: Option<&'a Value>, key: &str) -> Option<&'a str> {
    t.and_then(|t| t.get(key))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
}

/// 按 config.transport 起真节点。须有 dataDir 且身份来自
/// dataDir 三文件(显式 identity 材料与真节点自加载会分叉,
/// 直接拒绝);grpcPort 缺省:transport.grpcPort > 顶层
/// grpcPort > 固定 47520。
fn start_live_node(
    cfg: &Value,
    identity: &Identity,
    data_dir: Option<&Path>,
    facade_grpc_port: i32,
) -> Result<Arc<LiveNode>> {
    let dir = data_dir.ok_or(Error::Arg("transport mode needs dataDir"))?;
    if cfg.get("identity").is_some() {
        return Err(Error::Arg(
            "transport mode loads identity from dataDir; explicit identity unsupported",
        ));
    }
    let t = transport_obj(cfg);
    let mut config = crate::engine::EngineConfig::new(dir.to_path_buf());
    config.grpc_port = if t.and_then(|t| t.get("grpcPort")).is_some() {
        t_i64(t, "grpcPort", 0).clamp(0, 65535) as u16
    } else if cfg.get("grpcPort").is_some() {
        facade_grpc_port.clamp(0, 65535) as u16
    } else {
        crate::engine::DEFAULT_GRPC_PORT
    };
    if let Some(bind) = t_str(t, "bindIp") {
        config.bind_ip = bind
            .parse()
            .map_err(|_| Error::Arg("transport.bindIp invalid"))?;
    }
    config.discovery_port =
        t_i64(t, "discoveryPort", discovery::DEFAULT_DISCOVERY_PORT as i64).clamp(0, 65535) as u16;
    config.discovery_enabled = t_bool(t, "discoveryEnabled", true);
    if let Some(targets) = t.and_then(|t| t.get("discoveryTargets")) {
        if let Some(arr) = targets.as_array() {
            config.discovery_targets = arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect();
        }
    }
    config.include_loopback_scan = t_bool(t, "includeLoopbackScan", false);
    config.auto_accept_files = t_bool(t, "autoAcceptFiles", true);
    config.device_name = opt_str(cfg, "deviceName").map(|s| s.to_string());
    config.device_model = opt_str(cfg, "deviceModel").map(|s| s.to_string());
    config.rendezvous_url = t_str(t, "rendezvousUrl")
        .or_else(|| opt_str(cfg, "rendezvousUrl"))
        .map(|s| s.to_string());
    config.rendezvous_endpoint = t_str(t, "rendezvousEndpoint")
        .or_else(|| opt_str(cfg, "rendezvousEndpoint"))
        .map(|s| s.to_string());
    config.rendezvous_root_certs_pem = t_str(t, "rendezvousRootCertsPem").map(|s| s.to_string());
    config.encrypt_files_at_rest = t_bool(t, "encryptFilesAtRest", false);
    config.announce_interval_ms = t_i64(
        t,
        "announceIntervalMs",
        opt_i64(
            cfg,
            "discoveryAnnounceIntervalMs",
            config.announce_interval_ms,
        ),
    )
    .max(100);
    config.scan_interval_ms = t_i64(t, "scanIntervalMs", config.scan_interval_ms).max(1_000);
    config.heartbeat_interval_ms =
        t_i64(t, "heartbeatIntervalMs", config.heartbeat_interval_ms).max(1_000);
    config.pair_request_timeout_ms = t_i64(
        t,
        "pairRequestTimeoutMs",
        opt_i64(
            cfg,
            "pairingRequestTimeoutMs",
            config.pair_request_timeout_ms,
        ),
    )
    .max(1_000);
    let discovery_port = config.discovery_port;
    let discovery_enabled = config.discovery_enabled;
    let node = Arc::new(crate::engine::Engine::start(config)?);
    if node.device_id() != identity.device_id {
        node.shutdown();
        return Err(Error::Arg(
            "transport identity mismatch with facade identity",
        ));
    }
    let events = node
        .take_event_receiver()
        .ok_or(Error::Io("engine event receiver unavailable".into()))?;
    Ok(Arc::new(LiveNode {
        node,
        events: Mutex::new(events),
        synthetic: Mutex::new(Vec::new()),
        discovery_port,
        discovery_enabled,
    }))
}

fn live_event_json(event: &crate::engine::EngineEvent) -> Value {
    use crate::engine::EngineEvent as E;
    match event {
        E::Sync(e) => tagged("sync", crate::sync_ffi::event_to_json(e)),
        E::Pairing(e) => tagged("pairing", pairing_event_json(e)),
        E::Transfer(e) => tagged("transfer", transfer_event_json(e)),
        E::Discovered(d) => tagged(
            "discovery",
            obj(vec![
                ("type", sv("deviceDiscovered")),
                ("device", discovered_json(d)),
            ]),
        ),
        E::DiscoveryExpired(id) => tagged(
            "discovery",
            obj(vec![("type", sv("deviceExpired")), ("deviceId", sv(id))]),
        ),
        E::Rendezvous(e) => tagged("rendezvous", rendezvous_event_json(e)),
        E::PublicRendezvous(e) => remote_event(vec![
            ("type", sv("publicRendezvous")),
            ("event", rendezvous_event_json(e)),
        ]),
    }
}

/// drain 真节点事件 + 异步完成事件(单次上限防 UI 一帧吃太多)。
/// rendezvous signal 里 kind=remote 的载荷在此拦截喂远控状态机,
/// 转成 module=remote 事件(授权弹窗/会话/输入),不再以原始
/// signal 事件重复上报。
fn drain_live_events(engine: &Engine, live: &LiveNode) -> Vec<Value> {
    let mut out: Vec<Value> = lock(&live.synthetic).drain(..).collect();
    let rx = lock(&live.events);
    let mut raw: Vec<crate::engine::EngineEvent> = Vec::new();
    while out.len() + raw.len() < 512 {
        match rx.try_recv() {
            Ok(event) => raw.push(event),
            Err(_) => break,
        }
    }
    drop(rx);
    for event in &raw {
        let signal = match event {
            crate::engine::EngineEvent::Rendezvous(rendezvous::Event::Signal {
                from,
                payload,
            })
            | crate::engine::EngineEvent::PublicRendezvous(rendezvous::Event::Signal {
                from,
                payload,
            }) => Some((from, payload)),
            _ => None,
        };
        if let Some((from, payload)) = signal {
            if is_remote_signal(payload) {
                out.extend(handle_remote_signal(engine, from, payload, now_ms()));
                continue;
            }
            if remote_public::is_public_signal(payload) {
                out.extend(handle_public_signal(engine, from, payload, now_ms()));
                continue;
            }
        }
        out.push(live_event_json(event));
    }
    out
}

fn live_info_json(engine: &Engine, live: &LiveNode) -> Value {
    let node = &live.node;
    let online: Vec<String> = node
        .peers()
        .into_iter()
        .filter(|p| node.is_online(&p.device_id))
        .map(|p| p.device_id)
        .collect();
    empty_outcome(vec![
        ("abiVersion", iv(5)),
        ("deviceId", sv(&engine.identity.device_id)),
        ("deviceName", sv(&engine.identity.device_name)),
        ("deviceModel", sv(&engine.identity.device_model)),
        ("fingerprint", sv(&engine.identity.fingerprint)),
        ("certPem", sv(&engine.identity.cert_pem)),
        ("grpcPort", iv(node.grpc_port() as i64)),
        ("requestedGrpcPort", iv(node.requested_grpc_port() as i64)),
        (
            "dataDir",
            opt_sv(
                &engine
                    .data_dir
                    .as_ref()
                    .map(|d| d.to_string_lossy().into_owned()),
            ),
        ),
        ("vaultEnabled", bv(*lock(&engine.vault_enabled))),
        ("transportRunning", bv(true)),
        ("discoveryPort", iv(live.discovery_port as i64)),
        ("discoveryEnabled", bv(live.discovery_enabled)),
        ("rendezvousConnected", bv(node.rendezvous_connected())),
        ("onlinePeerIds", strs(&online)),
    ])
}

/// transport 模式分发:真节点为唯一数据源。阻塞型操作
/// (主动配对等对方批准、解绑拨号通知)异步线程执行,完成经
/// pollEvents 的 pairCompleted / unpairCompleted 事件回报,
/// 壳 UI 线程不被卡住。
fn dispatch_live(engine: &Engine, module: &str, name: &str, v: &Value) -> Result<Value> {
    let live = engine.live.as_ref().expect("live checked by caller");
    let node = &live.node;
    match (module, name) {
        ("engine", "info") => Ok(live_info_json(engine, live)),
        // tick 在真节点内由维护线程推进;壳侧 tick/pollEvents
        // 只 drain 事件(与 sans-IO tick 的 events 形状一致)。
        ("engine", "tick") | ("engine", "pollEvents") => {
            let mut events = drain_live_events(engine, live);
            // 远控状态机周期推进:待授权/申请超时、空闲断开、
            // KeepAlive 与移动冲刷;入站回应与周期信号一并经
            // 真节点 send_signal 冲刷(中转未连则排队如实标注)。
            events.extend(remote_tick(engine, now_of(v)));
            let _ = flush_remote_outbox(engine);
            let signals = take_remote_report_signals(engine);
            let queued = lock(&engine.remote).outbox.len();
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(events),
                vec![
                    ("transportRunning", bv(true)),
                    ("grpcPort", iv(node.grpc_port() as i64)),
                    ("signals", Value::Array(signals)),
                    ("queuedSignals", iv(queued as i64)),
                    ("transportRouted", bv(queued == 0)),
                ],
            ))
        }
        // 远控:本地双状态机 + 事件;出站信令经真节点
        // send_signal 真路由(未连中转排队,transportRouted
        // 如实标注,见 remote_outcome)。
        ("remote", _) => dispatch_remote(engine, name, v),
        ("engine", "rescanDiscovery") | ("discovery", "rescan") => {
            node.rescan_discovery();
            Ok(empty_outcome(vec![]))
        }
        ("engine", "probeDevice") | ("discovery", "probe") => {
            node.probe_device(req_str(v, "host")?);
            Ok(empty_outcome(vec![]))
        }
        ("engine", "ensureSession") => {
            node.ensure_session(
                req_str(v, "peerId")?,
                opt_str(v, "host"),
                v.get("port").and_then(|x| x.as_i64()).map(|p| p as i32),
            );
            Ok(empty_outcome(vec![]))
        }
        ("engine", "forceDisconnect") => {
            node.force_disconnect(req_str(v, "peerId")?);
            Ok(empty_outcome(vec![]))
        }
        ("engine", "createGroup") => {
            let members = str_array(v, "memberDeviceIds").unwrap_or_default();
            let group = node.create_group(req_str(v, "name")?, &members)?;
            Ok(empty_outcome(vec![("group", group_to_json(&group))]))
        }
        ("engine", "renameGroup") => {
            node.rename_group(req_str(v, "groupId")?, req_str(v, "name")?)?;
            Ok(empty_outcome(vec![]))
        }
        ("engine", "leaveGroup") => {
            node.leave_group(req_str(v, "groupId")?)?;
            Ok(empty_outcome(vec![]))
        }
        ("engine", "dissolveGroup") => {
            node.dissolve_group(req_str(v, "groupId")?)?;
            Ok(empty_outcome(vec![]))
        }
        ("discovery", "current") => Ok(empty_outcome(vec![(
            "devices",
            Value::Array(
                node.discovered_devices()
                    .iter()
                    .map(discovered_json)
                    .collect(),
            ),
        )])),
        ("discovery", "get") => {
            let device_id = req_str(v, "deviceId")?;
            Ok(empty_outcome(vec![(
                "device",
                node.discovered_devices()
                    .iter()
                    .find(|d| d.device_id() == device_id)
                    .map(discovered_json)
                    .unwrap_or(Value::Null),
            )]))
        }
        ("discovery", "config") => Ok(empty_outcome(vec![
            ("port", iv(live.discovery_port as i64)),
            ("multicastGroup", sv(discovery::DEFAULT_MULTICAST_GROUP)),
            ("protocolVersion", sv(discovery::PROTOCOL_VERSION)),
            ("enabled", bv(live.discovery_enabled)),
            ("transportRunning", bv(true)),
        ])),
        ("pairing", "pendingRequests") => Ok(outcome(
            Value::Array(Vec::new()),
            Value::Array(
                node.pending_pair_requests()
                    .iter()
                    .map(|p| {
                        tagged(
                            "pairing",
                            obj(vec![
                                ("type", sv("pairRequested")),
                                ("pending", pending_json(p)),
                            ]),
                        )
                    })
                    .collect(),
            ),
            vec![(
                "pending",
                Value::Array(
                    node.pending_pair_requests()
                        .iter()
                        .map(pending_json)
                        .collect(),
                ),
            )],
        )),
        ("pairing", "respond") => {
            node.respond_pair(req_str(v, "requestId")?, opt_bool(v, "accept"))?;
            Ok(empty_outcome(vec![]))
        }
        ("pairing", "pinFor") => Ok(empty_outcome(vec![(
            "pin",
            sv(&node.pin_for(req_str(v, "peerFingerprint")?)),
        )])),
        ("pairing", "myInfo") => Ok(empty_outcome(vec![(
            "info",
            pairing_info_json(&pairing::DeviceInfo {
                device_id: engine.identity.device_id.clone(),
                device_name: engine.identity.device_name.clone(),
                platform: pairing::platform_name().to_string(),
                cert_fingerprint: engine.identity.fingerprint.clone(),
                port: node.grpc_port() as i32,
                protocol_version: discovery::PROTOCOL_VERSION.to_string(),
                device_model: engine.identity.device_model.clone(),
                cert_der: engine.identity.cert_der().unwrap_or_default(),
                unknown: Vec::new(),
            }),
        )])),
        // 主动配对:deviceId(已发现)或 host+port 直连,异步执行。
        ("pairing", "requestPair") | ("pairing", "requestPairAt") => {
            let device_id = opt_str(v, "deviceId").map(|s| s.to_string());
            let host = opt_str(v, "host").map(|s| s.to_string());
            let port = v.get("port").and_then(|x| x.as_i64()).map(|p| p as i32);
            let expected_fp = opt_str(v, "expectedFingerprint").map(|s| s.to_string());
            let discovered = device_id.as_ref().and_then(|id| {
                node.discovered_devices()
                    .into_iter()
                    .find(|d| d.device_id() == id)
            });
            if device_id.is_some() && discovered.is_none() && host.is_none() {
                return Err(Error::Arg("device not discovered yet"));
            }
            let live2 = live.clone();
            std::thread::spawn(move || {
                let node = &live2.node;
                let result = match (&discovered, &host) {
                    (Some(device), _) => node.request_pair(device),
                    (None, Some(host)) => node.request_pair_at(
                        host,
                        port.unwrap_or(crate::engine::DEFAULT_GRPC_PORT as i32),
                        device_id.as_deref(),
                        expected_fp.as_deref(),
                    ),
                    _ => Err(Error::Arg("requestPair needs deviceId or host")),
                };
                let event = match result {
                    Ok(r) => obj(vec![
                        ("module", sv("pairing")),
                        ("type", sv("pairCompleted")),
                        ("accepted", bv(r.accepted)),
                        ("message", sv(&r.message)),
                        (
                            "peerId",
                            opt_sv(&r.peer_info.as_ref().map(|p| p.device_id.clone())),
                        ),
                        ("peerInfo", opt_pairing_info_json(&r.peer_info)),
                    ]),
                    Err(e) => obj(vec![
                        ("module", sv("pairing")),
                        ("type", sv("pairCompleted")),
                        ("accepted", bv(false)),
                        ("message", sv(&format!("{e:?}"))),
                        ("peerId", opt_sv(&device_id)),
                        ("peerInfo", Value::Null),
                    ]),
                };
                lock(&live2.synthetic).push(event);
            });
            Ok(empty_outcome(vec![("status", sv("started"))]))
        }
        ("pairing", "cancelOutgoingRequest") | ("pairing", "cancelPairRequest") => {
            let target = req_str(v, "targetDeviceId")?.to_string();
            let node2 = node.clone();
            std::thread::spawn(move || node2.cancel_pair_request(&target));
            Ok(empty_outcome(vec![("status", sv("started"))]))
        }
        // 解绑:本地清 + 拨号通知,异步执行防 UI 卡顿。
        ("pairing", "unpairLocal") | ("pairing", "unpair") => {
            let device_id = req_str(v, "deviceId")?.to_string();
            let peer = node.peer_by_id(&device_id);
            let live2 = live.clone();
            let id2 = device_id.clone();
            std::thread::spawn(move || {
                let result = live2.node.unpair(&id2);
                lock(&live2.synthetic).push(obj(vec![
                    ("module", sv("pairing")),
                    ("type", sv("unpairCompleted")),
                    ("deviceId", sv(&id2)),
                    ("ok", bv(result.is_ok())),
                    (
                        "message",
                        sv(&result
                            .map(|_| String::new())
                            .unwrap_or_else(|e| format!("{e:?}"))),
                    ),
                ]));
            });
            Ok(empty_outcome(vec![
                ("status", sv("started")),
                (
                    "peer",
                    peer.as_ref().map(peer_to_json).unwrap_or(Value::Null),
                ),
            ]))
        }
        ("sync", "sendText") => {
            let peer_id = req_str(v, "peerId")?;
            let message = node.send_text_with(
                peer_id,
                req_str(v, "text")?,
                opt_str(v, "entities").unwrap_or(""),
                opt_i64(v, "expireAfterSec", 0) as i32,
            )?;
            // outgoing 已由真节点投递/排队(离线 ops 落库待
            // Hello 重放),不再回给壳二次投递。
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(Vec::new()),
                vec![
                    ("message", message_to_json(&message)),
                    ("ok", bv(true)),
                    ("linkKind", sv(node.link_kind(peer_id))),
                    ("online", bv(node.is_online(peer_id))),
                ],
            ))
        }
        ("sync", "sendGroupText") => {
            let message = node.send_group_text(req_str(v, "groupId")?, req_str(v, "text")?)?;
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(Vec::new()),
                vec![("message", message_to_json(&message)), ("ok", bv(true))],
            ))
        }
        ("sync", "linkKind") => Ok(obj(vec![(
            "kind",
            sv(node.link_kind(req_str(v, "peerId")?)),
        )])),
        ("sync", "isOnline") => Ok(obj(vec![(
            "online",
            bv(node.is_online(req_str(v, "peerId")?)),
        )])),
        ("sync", "markRead") => {
            node.mark_read(req_str(v, "convKey")?)?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("sync", "setReaction") => {
            node.set_reaction(
                req_str(v, "convKey")?,
                req_str(v, "msgId")?,
                opt_str(v, "emoji").unwrap_or(""),
            )?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("sync", "editMessage") => {
            let ok = node.edit_message(
                req_str(v, "msgId")?,
                req_str(v, "text")?,
                opt_str(v, "entities").unwrap_or(""),
            )?;
            Ok(empty_outcome(vec![("ok", bv(ok))]))
        }
        ("sync", "deleteMessages") => {
            node.delete_messages(
                req_str(v, "peerId")?,
                &str_array(v, "msgIds")?,
                opt_bool(v, "clearAll"),
            )?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("sync", "deleteGroupMessages") => {
            node.delete_group_messages(
                req_str(v, "groupId")?,
                &str_array(v, "msgIds")?,
                opt_bool(v, "clearAll"),
            )?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("sync", "sendClipboard") => {
            node.send_clipboard(req_str(v, "peerId")?, req_str(v, "text")?)?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("sync", "sendGroupClipboard") => {
            node.send_group_clipboard(req_str(v, "groupId")?, req_str(v, "text")?)?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("sync", "resendMessage") | ("sync", "repushMessage") => {
            node.resend_message(req_str(v, "msgId")?)?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("transfer", "sendFile") => {
            let options = crate::engine::SendFileOptions {
                kind: v.get("kind").and_then(|x| x.as_i64()),
                duration_ms: opt_i64(v, "durationMs", 0),
                caption: opt_str(v, "caption").unwrap_or("").to_string(),
                entities: opt_str(v, "entities").unwrap_or("").to_string(),
                album_id: opt_str(v, "albumId").unwrap_or("").to_string(),
                spoiler: opt_bool(v, "spoiler"),
                expire_after_sec: opt_i64(v, "expireAfterSec", 0) as i32,
            };
            let path = PathBuf::from(req_str(v, "path")?);
            let message = if let Some(group_id) = opt_str(v, "groupId") {
                node.send_group_file(group_id, &path, &options)?
            } else {
                node.send_file(req_str(v, "peerId")?, &path, &options)?
            };
            Ok(empty_outcome(vec![
                ("message", message_to_json(&message)),
                ("ok", bv(true)),
            ]))
        }
        ("transfer", "receiveFile") => {
            let peer_id = req_str(v, "peerId")?.to_string();
            let msg_id = req_str(v, "msgId")?;
            let message = node
                .store()
                .get_message(msg_id)?
                .ok_or(Error::Arg("message not found"))?;
            node.receive_file(&peer_id, &message);
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        ("transfer", "cancelReceive") => {
            node.cancel_receive(req_str(v, "fileId")?);
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        // store 直读真节点 store(与门面 store 同库,但以真
        // 节点连接为准,避免双连接读到未提交快照差异)。
        ("store", _) => crate::store_ffi::dispatch(&node.store(), &rewritten(v, name)),
        // 纯函数/无状态方法放行既有 sans-IO 分发。
        ("discovery", "parseAnnounce")
        | ("discovery", "scanRanges")
        | ("discovery", "parseExtraTarget")
        | ("sync", "mailboxSafe") => match module {
            "discovery" => dispatch_discovery(engine, name, v),
            _ => crate::sync_ffi::dispatch(&engine.sync, &rewritten(v, name)),
        },
        _ => Err(Error::Arg(
            "method not available in transport mode (live node owns state)",
        )),
    }
}

fn dispatch_engine(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    match name {
        "info" => Ok(empty_outcome(vec![
            ("abiVersion", iv(5)),
            ("deviceId", sv(&engine.identity.device_id)),
            ("deviceName", sv(&engine.identity.device_name)),
            ("deviceModel", sv(&engine.identity.device_model)),
            ("fingerprint", sv(&engine.identity.fingerprint)),
            ("certPem", sv(&engine.identity.cert_pem)),
            ("grpcPort", iv(*lock(&engine.grpc_port) as i64)),
            (
                "dataDir",
                opt_sv(
                    &engine
                        .data_dir
                        .as_ref()
                        .map(|d| d.to_string_lossy().into_owned()),
                ),
            ),
            ("vaultEnabled", bv(*lock(&engine.vault_enabled))),
        ])),
        "setGrpcPort" => {
            let port = req_i64(v, "port")?.clamp(0, 65535) as i32;
            *lock(&engine.grpc_port) = port;
            lock(&engine.pairing).set_grpc_port(port);
            Ok(empty_outcome(vec![("grpcPort", iv(port as i64))]))
        }
        // 单定时器驱动四状态机:过期/超时/停滞/重连一次推进,
        // events 带 module 标记合并返回。
        "tick" => {
            let now = now_of(v);
            let rand = rand_of(v);
            let expired = lock(&engine.discovery).expire_stale(now);
            let pairing_out = lock(&engine.pairing).tick(now);
            apply_pairing_events(engine, &pairing_out.events);
            let transfer_out = lock(&engine.transfer).tick(now);
            apply_transfer_events(engine, &transfer_out.events);
            let rendezvous_out = lock(&engine.rendezvous).tick(now, rand);
            apply_rendezvous_events(engine, &rendezvous_out.events);

            let mut events: Vec<Value> = expired
                .iter()
                .map(|id| {
                    tagged(
                        "discovery",
                        obj(vec![("type", sv("deviceExpired")), ("deviceId", sv(id))]),
                    )
                })
                .collect();
            events.extend(
                pairing_out
                    .events
                    .iter()
                    .map(|e| tagged("pairing", pairing_event_json(e))),
            );
            events.extend(
                transfer_out
                    .events
                    .iter()
                    .map(|e| tagged("transfer", transfer_event_json(e))),
            );
            // rendezvous signal 里 kind=remote 的拦截喂远控
            // 状态机,转 module=remote 事件;其余原样上报。
            let mut frames = rendezvous_out.frames.clone();
            for e in &rendezvous_out.events {
                if let rendezvous::Event::Signal { from, payload } = e {
                    if is_remote_signal(payload) {
                        events.extend(handle_remote_signal(engine, from, payload, now));
                        continue;
                    }
                }
                events.push(tagged("rendezvous", rendezvous_event_json(e)));
            }
            events.extend(remote_tick(engine, now));
            // rendezvous 刚连上/周期推进时冲刷远控出站队列。
            frames.extend(flush_remote_outbox(engine));
            let signals = take_remote_report_signals(engine);
            Ok(outcome(
                outgoing_json(&transfer_out.outgoing),
                Value::Array(events),
                vec![
                    ("expired", strs(&expired)),
                    ("completions", completions_json(&pairing_out.completions)),
                    ("frames", frames_json(&frames)),
                    ("actions", actions_json(&rendezvous_out.actions)),
                    ("signals", Value::Array(signals)),
                ],
            ))
        }
        _ => Err(Error::Arg("unknown engine method")),
    }
}

/// 给事件对象补 module 标记(engine.tick 合并流用)。
fn tagged(module: &str, event: Value) -> Value {
    match event {
        Value::Object(mut pairs) => {
            pairs.insert(0, ("module".to_string(), sv(module)));
            Value::Object(pairs)
        }
        other => other,
    }
}

// ------------------------------------------------------------ discovery

fn discovery_info_json(info: &discovery::DeviceInfo) -> Value {
    obj(vec![
        ("deviceId", sv(&info.device_id)),
        ("deviceName", sv(&info.device_name)),
        ("platform", sv(&info.platform)),
        ("certFingerprint", sv(&info.cert_fingerprint)),
        ("port", iv(info.port as i64)),
        ("protocolVersion", sv(&info.protocol_version)),
        ("deviceModel", sv(&info.device_model)),
        ("certDerBase64", sv(&base64_encode(&info.cert_der))),
    ])
}

fn discovered_json(d: &discovery::DiscoveredDevice) -> Value {
    obj(vec![
        ("info", discovery_info_json(&d.info)),
        ("host", sv(&d.host)),
        ("port", iv(d.port as i64)),
        ("lastSeenMs", iv(d.last_seen_ms)),
    ])
}

fn reject_reason_str(reason: RejectReason) -> &'static str {
    match reason {
        RejectReason::Unparseable => "unparseable",
        RejectReason::BadMagic => "badMagic",
        RejectReason::BadProtocolVersion => "badProtocolVersion",
        RejectReason::EmptyDeviceId => "emptyDeviceId",
        RejectReason::SelfAnnouncement => "selfAnnouncement",
        RejectReason::BadPort => "badPort",
        RejectReason::NonPositiveTimestamp => "nonPositiveTimestamp",
        RejectReason::MissingCertOrSignature => "missingCertOrSignature",
        RejectReason::FingerprintMismatch => "fingerprintMismatch",
        RejectReason::FingerprintChanged => "fingerprintChanged",
        RejectReason::BadSignature => "badSignature",
        RejectReason::ReplayOrStaleTimestamp => "replayOrStaleTimestamp",
    }
}

fn dispatch_discovery(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    match name {
        "config" => Ok(empty_outcome(vec![
            ("port", iv(discovery::DEFAULT_DISCOVERY_PORT as i64)),
            ("multicastGroup", sv(discovery::DEFAULT_MULTICAST_GROUP)),
            ("protocolVersion", sv(discovery::PROTOCOL_VERSION)),
            (
                "announceIntervalMs",
                iv(discovery::DEFAULT_ANNOUNCE_INTERVAL_MS),
            ),
            ("scanIntervalMs", iv(discovery::DEFAULT_SCAN_INTERVAL_MS)),
            ("netWatchIntervalMs", iv(discovery::NET_WATCH_INTERVAL_MS)),
            ("watchdogSilenceMs", iv(discovery::WATCHDOG_SILENCE_MS)),
            (
                "maxPendingDatagrams",
                uv(discovery::MAX_PENDING_DATAGRAMS as u64),
            ),
        ])),
        "buildAnnounce" => {
            let port = match v.get("grpcPort").and_then(|x| x.as_i64()) {
                Some(p) => p.clamp(0, 65535) as i32,
                None => *lock(&engine.grpc_port),
            };
            let timestamp_ms = now_of(v);
            let packet = discovery::build_announce_packet(&engine.identity, port, timestamp_ms)?;
            let datagram = packet.encode();
            Ok(outcome(
                Value::Array(vec![obj(vec![
                    ("kind", sv("datagram")),
                    ("datagramBase64", sv(&base64_encode(&datagram))),
                ])]),
                Value::Array(Vec::new()),
                vec![
                    ("datagramBase64", sv(&base64_encode(&datagram))),
                    ("timestampMs", iv(timestamp_ms)),
                    (
                        "device",
                        packet
                            .device
                            .as_ref()
                            .map(discovery_info_json)
                            .unwrap_or(Value::Null),
                    ),
                ],
            ))
        }
        "parseAnnounce" => {
            let data = req_b64(v, "datagramBase64")?;
            let own = opt_str(v, "ownDeviceId").unwrap_or(&engine.identity.device_id);
            match discovery::DiscoveryPacket::decode(&data) {
                Ok(packet) => {
                    let verdict = discovery::verify_announce(&packet, own);
                    Ok(empty_outcome(vec![
                        ("valid", bv(verdict.is_ok())),
                        (
                            "rejectReason",
                            match verdict {
                                Ok(()) => Value::Null,
                                Err(r) => sv(reject_reason_str(r)),
                            },
                        ),
                        (
                            "packet",
                            obj(vec![
                                ("magic", uv(packet.magic as u64)),
                                ("timestampMs", iv(packet.timestamp_ms)),
                                (
                                    "device",
                                    packet
                                        .device
                                        .as_ref()
                                        .map(discovery_info_json)
                                        .unwrap_or(Value::Null),
                                ),
                                ("certDerBase64", sv(&base64_encode(&packet.cert_der))),
                                ("signatureBase64", sv(&base64_encode(&packet.signature))),
                            ]),
                        ),
                    ]))
                }
                Err(_) => Ok(empty_outcome(vec![
                    ("valid", bv(false)),
                    ("rejectReason", sv("unparseable")),
                    ("packet", Value::Null),
                ])),
            }
        }
        "handleDatagram" => {
            let data = req_b64(v, "datagramBase64")?;
            let host = req_str(v, "host")?.to_string();
            let src_port = req_i64(v, "srcPort")?.clamp(0, 65535) as u16;
            let now = now_of(v);
            let datagram_outcome =
                lock(&engine.discovery).handle_datagram(&data, &host, src_port, now);
            match datagram_outcome {
                DatagramOutcome::Accepted {
                    device,
                    is_new,
                    address_changed,
                    reply_due,
                } => {
                    // 胶水:已配对设备刷新最近地址(未配对不入 store)。
                    if matches!(engine.store.get_peer(device.device_id()), Ok(Some(_))) {
                        let _ = engine.store.update_peer_seen(
                            device.device_id(),
                            &device.host,
                            device.port as i64,
                            now,
                        );
                    }
                    let device_json = discovered_json(&device);
                    Ok(outcome(
                        Value::Array(Vec::new()),
                        Value::Array(vec![obj(vec![
                            ("type", sv("deviceAccepted")),
                            ("device", device_json.clone()),
                            ("isNew", bv(is_new)),
                            ("addressChanged", bv(address_changed)),
                            ("replyDue", bv(reply_due)),
                        ])]),
                        vec![
                            ("accepted", bv(true)),
                            ("isNew", bv(is_new)),
                            ("addressChanged", bv(address_changed)),
                            ("replyDue", bv(reply_due)),
                            ("device", device_json),
                            ("rejectReason", Value::Null),
                        ],
                    ))
                }
                DatagramOutcome::Rejected(reason) => Ok(outcome(
                    Value::Array(Vec::new()),
                    Value::Array(vec![obj(vec![
                        ("type", sv("datagramRejected")),
                        ("reason", sv(reject_reason_str(reason))),
                    ])]),
                    vec![
                        ("accepted", bv(false)),
                        ("replyDue", bv(false)),
                        ("device", Value::Null),
                        ("rejectReason", sv(reject_reason_str(reason))),
                    ],
                )),
            }
        }
        "current" => {
            let devices = lock(&engine.discovery).current();
            Ok(empty_outcome(vec![(
                "devices",
                Value::Array(devices.iter().map(discovered_json).collect()),
            )]))
        }
        "get" => {
            let device_id = req_str(v, "deviceId")?;
            let tracker = lock(&engine.discovery);
            Ok(empty_outcome(vec![(
                "device",
                tracker
                    .get(device_id)
                    .map(discovered_json)
                    .unwrap_or(Value::Null),
            )]))
        }
        "expireStale" => {
            let expired = lock(&engine.discovery).expire_stale(now_of(v));
            let events = expired
                .iter()
                .map(|id| obj(vec![("type", sv("deviceExpired")), ("deviceId", sv(id))]))
                .collect();
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(events),
                vec![("expired", strs(&expired))],
            ))
        }
        "noteStarted" => {
            lock(&engine.discovery).note_started(now_of(v));
            Ok(empty_outcome(vec![]))
        }
        "reset" => {
            lock(&engine.discovery).reset();
            Ok(empty_outcome(vec![]))
        }
        "checkWatchdog" => {
            let mut tracker = lock(&engine.discovery);
            let fired = tracker.check_watchdog(now_of(v), opt_bool(v, "expectTraffic"));
            Ok(empty_outcome(vec![
                ("watchdogFired", bv(fired)),
                ("lastRecvAnyMs", iv(tracker.last_recv_any_ms())),
            ]))
        }
        "scanRanges" => {
            let addresses = str_array(v, "addresses")?;
            let addr_refs: Vec<&str> = addresses.iter().map(|s| s.as_str()).collect();
            let mut masks = HashMap::new();
            if let Some(Value::Object(pairs)) = v.get("masks") {
                for (k, val) in pairs {
                    if let Some(mask) = val.as_str() {
                        masks.insert(k.clone(), mask.to_string());
                    }
                }
            }
            let ranges = discovery::local_scan_ranges(
                &addr_refs,
                &masks,
                opt_bool(v, "unicastOnly"),
                opt_bool(v, "includeLoopbackScan"),
            );
            Ok(empty_outcome(vec![
                (
                    "ranges",
                    Value::Array(
                        ranges
                            .iter()
                            .map(|(base, host_bits)| {
                                obj(vec![
                                    ("base", uv(*base as u64)),
                                    ("baseAddress", sv(&discovery::int_to_addr(*base))),
                                    ("hostBits", uv(*host_bits as u64)),
                                ])
                            })
                            .collect(),
                    ),
                ),
                (
                    "broadcastAddresses",
                    strs(&discovery::broadcast_addresses(&addr_refs, &masks)),
                ),
            ]))
        }
        "parseExtraTarget" => {
            let target = req_str(v, "target")?;
            let port = opt_i64(v, "discoveryPort", discovery::DEFAULT_DISCOVERY_PORT as i64)
                .clamp(0, 65535) as u16;
            Ok(empty_outcome(vec![(
                "target",
                match discovery::parse_extra_target(target, port) {
                    Some((host, p)) => obj(vec![("host", sv(&host)), ("port", iv(p as i64))]),
                    None => Value::Null,
                },
            )]))
        }
        _ => Err(Error::Arg("unknown discovery method")),
    }
}

// ------------------------------------------------------------ pairing

fn pairing_info_json(info: &pairing::DeviceInfo) -> Value {
    obj(vec![
        ("deviceId", sv(&info.device_id)),
        ("deviceName", sv(&info.device_name)),
        ("platform", sv(&info.platform)),
        ("certFingerprint", sv(&info.cert_fingerprint)),
        ("port", iv(info.port as i64)),
        ("protocolVersion", sv(&info.protocol_version)),
        ("deviceModel", sv(&info.device_model)),
        ("certDerBase64", sv(&base64_encode(&info.cert_der))),
    ])
}

fn opt_pairing_info_json(info: &Option<pairing::DeviceInfo>) -> Value {
    match info {
        Some(info) => pairing_info_json(info),
        None => Value::Null,
    }
}

fn pending_json(p: &pairing::PendingRequest) -> Value {
    obj(vec![
        ("requestId", sv(&p.request_id)),
        ("requester", pairing_info_json(&p.requester)),
        ("pin", sv(&p.pin)),
        ("host", sv(&p.host)),
        ("deadlineMs", iv(p.deadline_ms)),
    ])
}

fn pairing_event_json(event: &pairing::Event) -> Value {
    match event {
        pairing::Event::PairRequested(pending) => obj(vec![
            ("type", sv("pairRequested")),
            ("pending", pending_json(pending)),
        ]),
        pairing::Event::PeersChanged => obj(vec![("type", sv("peersChanged"))]),
        pairing::Event::PeerPaired { peer } => obj(vec![
            ("type", sv("peerPaired")),
            ("peer", peer_to_json(peer)),
        ]),
        pairing::Event::PeerRemoved {
            device_id,
            device_name,
            remote,
            removed_messages,
        } => obj(vec![
            ("type", sv("peerRemoved")),
            ("deviceId", sv(device_id)),
            ("deviceName", sv(device_name)),
            ("remote", bv(*remote)),
            (
                "removedMessages",
                Value::Array(removed_messages.iter().map(message_to_json).collect()),
            ),
        ]),
        pairing::Event::AnswerDelivered { answer_blob } => obj(vec![
            ("type", sv("answerDelivered")),
            ("answerBlob", sv(answer_blob)),
        ]),
    }
}

fn pairing_events_json(events: &[pairing::Event]) -> Value {
    Value::Array(events.iter().map(pairing_event_json).collect())
}

/// 胶水:配对入账/解绑同步 rendezvous 对端令牌表。
fn apply_pairing_events(engine: &Engine, events: &[pairing::Event]) {
    for event in events {
        match event {
            pairing::Event::PeerPaired { peer } if !peer.token.is_empty() => {
                lock(&engine.rendezvous).upsert_peer(peer.device_id.clone(), peer.token.clone());
            }
            pairing::Event::PeerRemoved { device_id, .. } => {
                lock(&engine.rendezvous).remove_peer(device_id);
            }
            _ => {}
        }
    }
}

fn pair_response_json(r: &pairing::PairResponse) -> Value {
    obj(vec![
        ("accepted", bv(r.accepted)),
        ("responder", opt_pairing_info_json(&r.responder)),
        (
            "sessionToken",
            sv(&String::from_utf8_lossy(&r.session_token)),
        ),
        ("sessionTokenBase64", sv(&base64_encode(&r.session_token))),
        ("message", sv(&r.message)),
        ("confirmNonce", sv(&r.confirm_nonce)),
    ])
}

fn completions_json(completions: &[pairing::Completion]) -> Value {
    Value::Array(
        completions
            .iter()
            .map(|c| {
                obj(vec![
                    ("requestId", sv(&c.request_id)),
                    ("response", pair_response_json(&c.response)),
                    ("responseBase64", sv(&base64_encode(&c.response.encode()))),
                ])
            })
            .collect(),
    )
}

fn resolve_outcome_json(engine: &Engine, out: &pairing::ResolveOutcome) -> Value {
    apply_pairing_events(engine, &out.events);
    outcome(
        Value::Array(Vec::new()),
        pairing_events_json(&out.events),
        vec![("completions", completions_json(&out.completions))],
    )
}

fn client_outcome_json(engine: &Engine, out: &pairing::ClientOutcome) -> Value {
    match out {
        pairing::ClientOutcome::Confirm { request } => outcome(
            Value::Array(Vec::new()),
            Value::Array(Vec::new()),
            vec![
                ("status", sv("confirm")),
                (
                    "request",
                    obj(vec![
                        ("requestId", sv(&request.request_id)),
                        ("requesterId", sv(&request.requester_id)),
                        ("signatureBase64", sv(&base64_encode(&request.signature))),
                    ]),
                ),
                ("requestBase64", sv(&base64_encode(&request.encode()))),
            ],
        ),
        pairing::ClientOutcome::Paired {
            peer_info,
            token,
            observed_fingerprint,
            events,
        } => {
            apply_pairing_events(engine, events);
            outcome(
                Value::Array(Vec::new()),
                pairing_events_json(events),
                vec![
                    ("status", sv("paired")),
                    ("peerInfo", pairing_info_json(peer_info)),
                    ("token", sv(token)),
                    ("observedFingerprint", sv(observed_fingerprint)),
                ],
            )
        }
        pairing::ClientOutcome::Rejected { message } => outcome(
            Value::Array(Vec::new()),
            Value::Array(Vec::new()),
            vec![("status", sv("rejected")), ("message", sv(message))],
        ),
    }
}

fn oob_blob_of(v: &Value, now: i64) -> Result<OobBlob> {
    if let Some(blob) = opt_str(v, "blob").filter(|s| !s.is_empty()) {
        OobBlob::decode_at(blob, now)
    } else if let Some(blob_json) = v.get("blobJson").filter(|b| b.is_object()) {
        OobBlob::from_api_json(blob_json)
    } else {
        Err(arg_err())
    }
}

fn dispatch_pairing(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    let now = now_of(v);
    match name {
        "myInfo" => Ok(empty_outcome(vec![(
            "info",
            pairing_info_json(&lock(&engine.pairing).my_info()),
        )])),
        "pinFor" => Ok(empty_outcome(vec![(
            "pin",
            sv(&lock(&engine.pairing).pin_for(req_str(v, "peerFingerprint")?)),
        )])),
        "setGrpcPort" => dispatch_engine(engine, "setGrpcPort", v),
        "setRequestTimeoutMs" => {
            lock(&engine.pairing).set_request_timeout_ms(req_i64(v, "timeoutMs")?);
            Ok(empty_outcome(vec![]))
        }
        "onPairRequest" => {
            let request = pairing::PairRequest::decode(&req_b64(v, "requestBase64")?)?;
            let host = req_str(v, "host")?.to_string();
            let out = lock(&engine.pairing).on_pair_request(&request, &host, now)?;
            match out {
                pairing::RequestOutcome::Pending {
                    event,
                    completions,
                    events,
                } => {
                    apply_pairing_events(engine, &events);
                    Ok(outcome(
                        Value::Array(Vec::new()),
                        pairing_events_json(&events),
                        vec![
                            ("status", sv("pending")),
                            ("pending", pending_json(&event)),
                            ("response", Value::Null),
                            ("responseBase64", Value::Null),
                            ("completions", completions_json(&completions)),
                        ],
                    ))
                }
                pairing::RequestOutcome::Rejected {
                    response,
                    completions,
                } => Ok(outcome(
                    Value::Array(Vec::new()),
                    Value::Array(Vec::new()),
                    vec![
                        ("status", sv("rejected")),
                        ("pending", Value::Null),
                        ("response", pair_response_json(&response)),
                        ("responseBase64", sv(&base64_encode(&response.encode()))),
                        ("completions", completions_json(&completions)),
                    ],
                )),
            }
        }
        // UI 订阅晚到回放:pending 列表 + 同形 pairRequested 事件。
        "pendingRequests" => {
            let pending = lock(&engine.pairing).pending_requests(now);
            let events = pending
                .iter()
                .map(|p| {
                    obj(vec![
                        ("type", sv("pairRequested")),
                        ("pending", pending_json(p)),
                    ])
                })
                .collect();
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(events),
                vec![(
                    "pending",
                    Value::Array(pending.iter().map(pending_json).collect()),
                )],
            ))
        }
        "respond" => {
            let out = lock(&engine.pairing).respond(
                req_str(v, "requestId")?,
                opt_bool(v, "accept"),
                now,
            )?;
            Ok(resolve_outcome_json(engine, &out))
        }
        "tick" => {
            let out = lock(&engine.pairing).tick(now);
            Ok(resolve_outcome_json(engine, &out))
        }
        "onConfirmPair" => {
            let request = pairing::PairConfirmRequest::decode(&req_b64(v, "requestBase64")?)?;
            let out = lock(&engine.pairing).on_confirm_pair(&request, now)?;
            apply_pairing_events(engine, &out.events);
            Ok(outcome(
                Value::Array(Vec::new()),
                pairing_events_json(&out.events),
                vec![
                    (
                        "response",
                        obj(vec![
                            ("ok", bv(out.response.ok)),
                            ("message", sv(&out.response.message)),
                        ]),
                    ),
                    ("responseBase64", sv(&base64_encode(&out.response.encode()))),
                ],
            ))
        }
        "onCancelPair" => {
            let request = pairing::PairCancelRequest::decode(&req_b64(v, "requestBase64")?)?;
            let out = lock(&engine.pairing).on_cancel_pair(&request, now);
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(Vec::new()),
                vec![
                    ("response", obj(vec![("ok", bv(out.response.ok))])),
                    ("responseBase64", sv(&base64_encode(&out.response.encode()))),
                    (
                        "completion",
                        match &out.completion {
                            Some(c) => completions_json(std::slice::from_ref(c))
                                .as_array()
                                .and_then(|a| a.first().cloned())
                                .unwrap_or(Value::Null),
                            None => Value::Null,
                        },
                    ),
                ],
            ))
        }
        "generateTapToken" => Ok(empty_outcome(vec![(
            "tapToken",
            sv(&lock(&engine.pairing).generate_tap_token(now)?),
        )])),
        "revokeTapToken" => {
            lock(&engine.pairing).revoke_tap_token();
            Ok(empty_outcome(vec![]))
        }
        "onPairWithTap" => {
            let request = pairing::TapPairRequest::decode(&req_b64(v, "requestBase64")?)?;
            let host = req_str(v, "host")?.to_string();
            let out = lock(&engine.pairing).on_pair_with_tap(&request, &host, now)?;
            apply_pairing_events(engine, &out.events);
            Ok(outcome(
                Value::Array(Vec::new()),
                pairing_events_json(&out.events),
                vec![
                    (
                        "response",
                        obj(vec![
                            ("accepted", bv(out.response.accepted)),
                            ("responder", opt_pairing_info_json(&out.response.responder)),
                            (
                                "sessionToken",
                                sv(&String::from_utf8_lossy(&out.response.session_token)),
                            ),
                            (
                                "sessionTokenBase64",
                                sv(&base64_encode(&out.response.session_token)),
                            ),
                            ("message", sv(&out.response.message)),
                        ]),
                    ),
                    ("responseBase64", sv(&base64_encode(&out.response.encode()))),
                ],
            ))
        }
        "beginRemoteOffer" => Ok(empty_outcome(vec![(
            "offerToken",
            sv(&lock(&engine.pairing).begin_remote_offer(now)?),
        )])),
        "cancelRemoteOffer" => {
            lock(&engine.pairing).cancel_remote_offer();
            Ok(empty_outcome(vec![]))
        }
        "pendingRemoteOfferToken" => Ok(empty_outcome(vec![(
            "offerToken",
            opt_sv(&lock(&engine.pairing).pending_remote_offer_token()),
        )])),
        "pendingDeliveryToken" => Ok(empty_outcome(vec![(
            "offerToken",
            opt_sv(&lock(&engine.pairing).pending_delivery_token()),
        )])),
        "acceptRemoteOffer" | "acceptRemoteAnswer" => {
            let blob = oob_blob_of(v, now)?;
            let out = if name == "acceptRemoteOffer" {
                lock(&engine.pairing).accept_remote_offer(&blob, now)?
            } else {
                lock(&engine.pairing).accept_remote_answer(&blob, now)?
            };
            apply_pairing_events(engine, &out.events);
            Ok(outcome(
                Value::Array(Vec::new()),
                pairing_events_json(&out.events),
                vec![("peer", peer_to_json(&out.peer))],
            ))
        }
        "onDeliverAnswer" => {
            let request = pairing::DeliverAnswerRequest::decode(&req_b64(v, "requestBase64")?)?;
            let out = lock(&engine.pairing).on_deliver_answer(&request, now);
            apply_pairing_events(engine, &out.events);
            Ok(outcome(
                Value::Array(Vec::new()),
                pairing_events_json(&out.events),
                vec![
                    (
                        "response",
                        obj(vec![
                            ("ok", bv(out.response.ok)),
                            ("message", sv(&out.response.message)),
                        ]),
                    ),
                    ("responseBase64", sv(&base64_encode(&out.response.encode()))),
                ],
            ))
        }
        "beginDeliverAnswer" => {
            let request = lock(&engine.pairing).begin_deliver_answer(req_str(v, "answerBlob")?);
            Ok(empty_outcome(vec![
                (
                    "request",
                    obj(vec![
                        ("requester", opt_pairing_info_json(&request.requester)),
                        ("offerToken", sv(&request.offer_token)),
                        ("answerBlob", sv(&request.answer_blob)),
                    ]),
                ),
                ("requestBase64", sv(&base64_encode(&request.encode()))),
            ]))
        }
        "noteRemoteAnswer" => {
            let event = lock(&engine.pairing).note_remote_answer(req_str(v, "answerBlob")?);
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(vec![pairing_event_json(&event)]),
                vec![],
            ))
        }
        "onUnpair" => {
            let request = pairing::UnpairRequest::decode(&req_b64(v, "requestBase64")?)?;
            let out = lock(&engine.pairing).on_unpair(
                &request,
                opt_str(v, "callerDeviceId"),
                opt_str(v, "callerToken"),
            )?;
            match out {
                pairing::UnpairOutcome::Done { response, events } => {
                    apply_pairing_events(engine, &events);
                    Ok(outcome(
                        Value::Array(Vec::new()),
                        pairing_events_json(&events),
                        vec![
                            ("status", sv("done")),
                            ("response", obj(vec![("ok", bv(response.ok))])),
                            ("responseBase64", sv(&base64_encode(&response.encode()))),
                        ],
                    ))
                }
                pairing::UnpairOutcome::Unauthorized => Ok(empty_outcome(vec![
                    ("status", sv("unauthorized")),
                    ("response", Value::Null),
                    ("responseBase64", Value::Null),
                ])),
                pairing::UnpairOutcome::DeviceMismatch => Ok(empty_outcome(vec![
                    ("status", sv("deviceMismatch")),
                    ("response", Value::Null),
                    ("responseBase64", Value::Null),
                ])),
            }
        }
        "applyRemoteUnpair" => {
            let events = lock(&engine.pairing).apply_remote_unpair(req_str(v, "peerId")?)?;
            apply_pairing_events(engine, &events);
            Ok(outcome(
                Value::Array(Vec::new()),
                pairing_events_json(&events),
                vec![],
            ))
        }
        "unpairLocal" => {
            let out = lock(&engine.pairing).unpair_local(req_str(v, "deviceId")?)?;
            apply_pairing_events(engine, &out.events);
            Ok(outcome(
                Value::Array(Vec::new()),
                pairing_events_json(&out.events),
                vec![(
                    "peer",
                    match &out.peer {
                        Some(peer) => peer_to_json(peer),
                        None => Value::Null,
                    },
                )],
            ))
        }
        "confirmUnpairDelivered" => {
            lock(&engine.pairing).confirm_unpair_delivered(req_str(v, "deviceId")?)?;
            Ok(empty_outcome(vec![]))
        }
        "unpairOutboxPlan" => {
            let peers = lock(&engine.pairing).unpair_outbox_plan()?;
            Ok(empty_outcome(vec![(
                "peers",
                Value::Array(peers.iter().map(peer_to_json).collect()),
            )]))
        }
        "beginPairRequest" => {
            let request = lock(&engine.pairing).begin_pair_request(
                req_str(v, "host")?,
                opt_i64(v, "port", 0) as i32,
                opt_str(v, "targetDeviceId"),
            )?;
            Ok(empty_outcome(vec![
                ("requestId", sv(&request.request_id)),
                (
                    "request",
                    obj(vec![
                        ("requester", opt_pairing_info_json(&request.requester)),
                        ("requestId", sv(&request.request_id)),
                    ]),
                ),
                ("requestBase64", sv(&base64_encode(&request.encode()))),
            ]))
        }
        "onPairResponse" => {
            let response = pairing::PairResponse::decode(&req_b64(v, "responseBase64")?)?;
            let out = lock(&engine.pairing).on_pair_response(
                req_str(v, "requestId")?,
                &response,
                opt_str(v, "observedFingerprint"),
                opt_str(v, "expectedFingerprint"),
                opt_str(v, "targetDeviceId"),
                req_str(v, "host")?,
                opt_i64(v, "port", 0) as i32,
            )?;
            Ok(client_outcome_json(engine, &out))
        }
        "onConfirmResponse" => {
            let response = pairing::PairConfirmResponse::decode(&req_b64(v, "responseBase64")?)?;
            let out = lock(&engine.pairing).on_confirm_response(
                req_str(v, "requestId")?,
                &response,
                now,
            )?;
            Ok(client_outcome_json(engine, &out))
        }
        "cancelOutgoingRequest" => {
            let cancel =
                lock(&engine.pairing).cancel_outgoing_request(req_str(v, "targetDeviceId")?);
            Ok(empty_outcome(vec![(
                "cancel",
                match cancel {
                    Some(c) => obj(vec![
                        ("requestBase64", sv(&base64_encode(&c.request.encode()))),
                        ("host", sv(&c.host)),
                        ("port", iv(c.port as i64)),
                    ]),
                    None => Value::Null,
                },
            )]))
        }
        "beginTapPair" => {
            let request = lock(&engine.pairing).begin_tap_pair(req_str(v, "tapToken")?);
            Ok(empty_outcome(vec![
                (
                    "request",
                    obj(vec![
                        ("requester", opt_pairing_info_json(&request.requester)),
                        ("tapToken", sv(&request.tap_token)),
                    ]),
                ),
                ("requestBase64", sv(&base64_encode(&request.encode()))),
            ]))
        }
        "onTapResponse" => {
            let response = pairing::TapPairResponse::decode(&req_b64(v, "responseBase64")?)?;
            let out = lock(&engine.pairing).on_tap_response(
                &response,
                opt_str(v, "observedFingerprint"),
                opt_str(v, "expectedFingerprint").unwrap_or(""),
                opt_str(v, "expectedDeviceId"),
                req_str(v, "host")?,
                opt_i64(v, "port", 0) as i32,
                now,
            )?;
            Ok(client_outcome_json(engine, &out))
        }
        "shutdown" => {
            let out = lock(&engine.pairing).shutdown();
            Ok(resolve_outcome_json(engine, &out))
        }
        _ => Err(Error::Arg("unknown pairing method")),
    }
}

// ------------------------------------------------------------ transfer

fn fail_reason_json(reason: &TransferFailReason) -> Value {
    let (kind, extra): (&str, Vec<(&str, Value)>) = match reason {
        TransferFailReason::SourceMissing => ("sourceMissing", vec![]),
        TransferFailReason::SourceUnreadable(e) => ("sourceUnreadable", vec![("detail", sv(e))]),
        TransferFailReason::Undelivered => ("undelivered", vec![]),
        TransferFailReason::AckTimeout => ("ackTimeout", vec![]),
        TransferFailReason::Stall { retries, detail } => (
            "stall",
            vec![("retries", uv(*retries as u64)), ("detail", sv(detail))],
        ),
        TransferFailReason::Sha256Mismatch => ("sha256Mismatch", vec![]),
        TransferFailReason::SizeMismatch { received, declared } => (
            "sizeMismatch",
            vec![("received", uv(*received)), ("declared", uv(*declared))],
        ),
        TransferFailReason::DeclaredSizeInvalid { declared, offset } => (
            "declaredSizeInvalid",
            vec![("declared", iv(*declared)), ("offset", uv(*offset))],
        ),
        TransferFailReason::FrameTooLarge { frame_bytes, max } => (
            "frameTooLarge",
            vec![
                ("frameBytes", uv(*frame_bytes as u64)),
                ("max", uv(*max as u64)),
            ],
        ),
        TransferFailReason::ExceedsDeclared {
            received,
            frame_bytes,
            declared,
        } => (
            "exceedsDeclared",
            vec![
                ("received", uv(*received)),
                ("frameBytes", uv(*frame_bytes as u64)),
                ("declared", uv(*declared)),
            ],
        ),
        TransferFailReason::Io(e) => ("io", vec![("detail", sv(e))]),
        TransferFailReason::Cancelled => ("cancelled", vec![]),
        TransferFailReason::Purged => ("purged", vec![]),
    };
    let mut pairs = vec![("kind", sv(kind)), ("message", sv(&reason.to_string()))];
    pairs.extend(extra);
    obj(pairs)
}

fn progress_json(p: &TransferProgress) -> Value {
    obj(vec![
        ("type", sv("progress")),
        ("fileId", sv(&p.file_id)),
        ("msgId", sv(&p.msg_id)),
        ("peerId", sv(&p.peer_id)),
        ("fileName", sv(&p.file_name)),
        ("totalBytes", uv(p.total_bytes)),
        ("doneBytes", uv(p.done_bytes)),
        ("direction", sv(p.direction.as_str())),
        ("state", sv(p.state.as_str())),
        ("error", opt_sv(&p.error)),
        ("via", sv(p.via)),
        ("bytesPerSec", uv(p.bytes_per_sec)),
    ])
}

fn transfer_event_json(event: &TransferEvent) -> Value {
    match event {
        TransferEvent::Progress(p) => progress_json(p),
        TransferEvent::FileStateChanged {
            msg_id,
            state,
            file_path,
        } => obj(vec![
            ("type", sv("fileStateChanged")),
            ("msgId", sv(msg_id)),
            ("state", iv(*state)),
            ("filePath", opt_sv(file_path)),
        ]),
        TransferEvent::ReceiveFinished {
            file_id,
            msg_id,
            peer_id,
            stored_path,
            total_bytes,
        } => obj(vec![
            ("type", sv("receiveFinished")),
            ("fileId", sv(file_id)),
            ("msgId", sv(msg_id)),
            ("peerId", sv(peer_id)),
            ("storedPath", sv(&stored_path.to_string_lossy())),
            ("totalBytes", uv(*total_bytes)),
        ]),
        TransferEvent::ReceiveFailed {
            file_id,
            msg_id,
            peer_id,
            reason,
            received,
        } => obj(vec![
            ("type", sv("receiveFailed")),
            ("fileId", sv(file_id)),
            ("msgId", sv(msg_id)),
            ("peerId", sv(peer_id)),
            ("reason", fail_reason_json(reason)),
            ("received", uv(*received)),
        ]),
        TransferEvent::Retrying {
            file_id,
            peer_id,
            retry,
            max_retries,
            reason,
        } => obj(vec![
            ("type", sv("retrying")),
            ("fileId", sv(file_id)),
            ("peerId", sv(peer_id)),
            ("retry", uv(*retry as u64)),
            ("maxRetries", uv(*max_retries as u64)),
            ("reason", sv(reason)),
        ]),
        TransferEvent::ServeStarted {
            peer_id,
            file_id,
            offset,
            total_bytes,
        } => obj(vec![
            ("type", sv("serveStarted")),
            ("peerId", sv(peer_id)),
            ("fileId", sv(file_id)),
            ("offset", uv(*offset)),
            ("totalBytes", uv(*total_bytes)),
        ]),
        TransferEvent::ServeFinished {
            peer_id,
            file_id,
            total_bytes,
        } => obj(vec![
            ("type", sv("serveFinished")),
            ("peerId", sv(peer_id)),
            ("fileId", sv(file_id)),
            ("totalBytes", uv(*total_bytes)),
        ]),
        TransferEvent::ServeAborted {
            peer_id,
            file_id,
            reason,
        } => obj(vec![
            ("type", sv("serveAborted")),
            ("peerId", sv(peer_id)),
            ("fileId", sv(file_id)),
            ("reason", fail_reason_json(reason)),
        ]),
    }
}

/// 胶水:文件状态变更落 store(消息不存在时 UPDATE 无操作)。
fn apply_transfer_events(engine: &Engine, events: &[TransferEvent]) {
    for event in events {
        if let TransferEvent::FileStateChanged {
            msg_id,
            state,
            file_path,
        } = event
        {
            let _ = engine
                .store
                .update_file_state(msg_id, *state, file_path.as_deref());
        }
    }
}

fn transfer_outcome_json(engine: &Engine, out: &TransferOutcome) -> Value {
    apply_transfer_events(engine, &out.events);
    outcome(
        outgoing_json(&out.outgoing),
        Value::Array(out.events.iter().map(transfer_event_json).collect()),
        vec![],
    )
}

/// 入向文件帧:优先 envelopeBase64(整信封),否则结构化字段对象。
fn envelope_payload(v: &Value) -> Result<Option<Payload>> {
    match opt_str(v, "envelopeBase64").filter(|s| !s.is_empty()) {
        Some(b64) => Ok(Envelope::decode(&base64_decode(b64)?)?.payload),
        None => Ok(None),
    }
}

fn dispatch_transfer(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    let now = now_of(v);
    match name {
        "registerSource" => {
            let file_id = req_str(v, "fileId")?.to_string();
            let source: Arc<dyn crate::transfer::FileSource> =
                if let Some(path) = opt_str(v, "path").filter(|s| !s.is_empty()) {
                    Arc::new(PathSource::new(path.to_string()))
                } else if v.get("dataBase64").is_some() {
                    Arc::new(MemorySource::new(req_b64(v, "dataBase64")?))
                } else {
                    return Err(arg_err());
                };
            lock(&engine.transfer).register_source(file_id, source);
            Ok(empty_outcome(vec![("hasSource", bv(true))]))
        }
        "unregisterSource" => {
            lock(&engine.transfer).unregister_source(req_str(v, "fileId")?);
            Ok(empty_outcome(vec![]))
        }
        "hasSource" => Ok(empty_outcome(vec![(
            "hasSource",
            bv(lock(&engine.transfer).has_source(req_str(v, "fileId")?)),
        )])),
        "isReceiving" => Ok(empty_outcome(vec![(
            "receiving",
            bv(lock(&engine.transfer).is_receiving(req_str(v, "fileId")?)),
        )])),
        "isServing" => Ok(empty_outcome(vec![(
            "serving",
            bv(lock(&engine.transfer).is_serving(req_str(v, "peerId")?, req_str(v, "fileId")?)),
        )])),
        "receivedBytes" => Ok(empty_outcome(vec![(
            "receivedBytes",
            match lock(&engine.transfer).received_bytes(req_str(v, "fileId")?) {
                Some(n) => uv(n),
                None => Value::Null,
            },
        )])),
        "setVault" => {
            let enabled = opt_bool(v, "enabled");
            if enabled {
                let dir = engine
                    .data_dir
                    .as_deref()
                    .ok_or(Error::Arg("useVault needs dataDir"))?;
                lock(&engine.transfer).set_vault(Some(Arc::new(FileVault::open(dir)?)));
            } else {
                lock(&engine.transfer).set_vault(None);
            }
            *lock(&engine.vault_enabled) = enabled;
            Ok(empty_outcome(vec![("vaultEnabled", bv(enabled))]))
        }
        "startReceive" => {
            let file_id = req_str(v, "fileId")?.to_string();
            let file_name = opt_str(v, "fileName")
                .filter(|s| !s.is_empty())
                .unwrap_or(&file_id)
                .to_string();
            let memory = opt_bool(v, "memory");
            // finalPath 缺省:<dataDir>/received/<fileName 基名>;
            // partPath 缺省 finalPath + ".part"。
            let final_path = match opt_str(v, "finalPath").filter(|s| !s.is_empty()) {
                Some(p) => PathBuf::from(p),
                None if memory => PathBuf::from(&file_name),
                None => {
                    let dir = engine.data_dir.as_deref().ok_or(Error::Arg(
                        "transfer.startReceive needs finalPath or dataDir",
                    ))?;
                    let base = Path::new(&file_name)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|n| !n.is_empty() && n != "." && n != "..")
                        .unwrap_or_else(|| file_id.clone());
                    dir.join("received").join(base)
                }
            };
            let sink: Box<dyn crate::transfer::ReceiveSink> = if memory {
                let sink = match opt_str(v, "initialDataBase64") {
                    Some(b64) if !b64.is_empty() => MemorySink::with_data(base64_decode(b64)?),
                    _ => MemorySink::new(),
                };
                lock(&engine.memory_sinks).insert(file_id.clone(), sink.handle());
                Box::new(sink)
            } else {
                let part_path = match opt_str(v, "partPath").filter(|s| !s.is_empty()) {
                    Some(p) => PathBuf::from(p),
                    None => PathBuf::from(format!("{}.part", final_path.display())),
                };
                Box::new(PartFileSink::open(part_path)?)
            };
            let req = ReceiveRequest {
                peer_id: req_str(v, "peerId")?.to_string(),
                msg_id: opt_str(v, "msgId").unwrap_or("").to_string(),
                file_id,
                file_name,
                file_size: v.get("fileSize").and_then(|x| x.as_i64()),
                file_sha256: opt_str(v, "fileSha256").map(|s| s.to_string()),
                final_path,
                sink,
            };
            let out = lock(&engine.transfer).start_receive(now, req);
            Ok(transfer_outcome_json(engine, &out))
        }
        "handleFileData" => {
            let frame = match envelope_payload(v)? {
                Some(Payload::FileData(frame)) => frame,
                Some(_) => return Err(Error::Arg("envelope is not FileData")),
                None => {
                    let f = v
                        .get("frame")
                        .filter(|f| f.is_object())
                        .ok_or_else(arg_err)?;
                    FileData {
                        file_id: req_str(f, "fileId")?.to_string(),
                        offset: opt_i64(f, "offset", 0),
                        data: match opt_str(f, "dataBase64") {
                            Some(b64) if !b64.is_empty() => base64_decode(b64)?,
                            _ => Vec::new(),
                        },
                        last: opt_bool(f, "last"),
                        attempt: opt_i64(f, "attempt", 0).max(0) as u32,
                        present: 0,
                        unknown: Vec::new(),
                    }
                }
            };
            let out = lock(&engine.transfer).handle_file_data(now, req_str(v, "peerId")?, frame);
            Ok(transfer_outcome_json(engine, &out))
        }
        "handleFetchRequest" => {
            let req = match envelope_payload(v)? {
                Some(Payload::FileFetch(req)) => req,
                Some(_) => return Err(Error::Arg("envelope is not FileFetchRequest")),
                None => {
                    let f = v
                        .get("request")
                        .filter(|f| f.is_object())
                        .ok_or_else(arg_err)?;
                    FileFetchRequest {
                        file_id: req_str(f, "fileId")?.to_string(),
                        offset: opt_i64(f, "offset", 0),
                        attempt: opt_i64(f, "attempt", 0).max(0) as u32,
                        present: 0,
                        unknown: Vec::new(),
                    }
                }
            };
            let out = lock(&engine.transfer).handle_fetch_request(now, req_str(v, "peerId")?, req);
            Ok(transfer_outcome_json(engine, &out))
        }
        "handleFileDataAck" => {
            let ack = match envelope_payload(v)? {
                Some(Payload::FileDataAck(ack)) => ack,
                Some(_) => return Err(Error::Arg("envelope is not FileDataAck")),
                None => {
                    let f = v.get("ack").filter(|f| f.is_object()).ok_or_else(arg_err)?;
                    FileDataAck {
                        file_id: req_str(f, "fileId")?.to_string(),
                        acked_offset: opt_i64(f, "ackedOffset", 0),
                        attempt: opt_i64(f, "attempt", 0).max(0) as u32,
                        present: 0,
                        unknown: Vec::new(),
                    }
                }
            };
            let out = lock(&engine.transfer).handle_file_data_ack(now, req_str(v, "peerId")?, ack);
            Ok(transfer_outcome_json(engine, &out))
        }
        "cancelReceive" => {
            let out = lock(&engine.transfer).cancel_receive(req_str(v, "fileId")?);
            Ok(transfer_outcome_json(engine, &out))
        }
        "handleFileCancel" => {
            let out = lock(&engine.transfer)
                .handle_file_cancel(req_str(v, "peerId")?, req_str(v, "fileId")?);
            Ok(transfer_outcome_json(engine, &out))
        }
        "purgeFile" => {
            let file_id = req_str(v, "fileId")?;
            let out = lock(&engine.transfer).purge_file(file_id);
            lock(&engine.memory_sinks).remove(file_id);
            Ok(transfer_outcome_json(engine, &out))
        }
        "noteUndelivered" => {
            let payload = envelope_payload(v)?.ok_or_else(arg_err)?;
            let out = lock(&engine.transfer).note_undelivered(now, req_str(v, "peerId")?, &payload);
            Ok(transfer_outcome_json(engine, &out))
        }
        "tick" => {
            let out = lock(&engine.transfer).tick(now);
            Ok(transfer_outcome_json(engine, &out))
        }
        "memoryData" => {
            let file_id = req_str(v, "fileId")?;
            let state = lock(&engine.memory_sinks)
                .get(file_id)
                .cloned()
                .ok_or(Error::Arg("no memory sink for fileId"))?;
            let state = lock(&state);
            Ok(empty_outcome(vec![
                ("dataBase64", sv(&base64_encode(&state.data))),
                ("bytes", uv(state.data.len() as u64)),
                (
                    "finishedPath",
                    opt_sv(
                        &state
                            .finished_path
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned()),
                    ),
                ),
                ("discarded", bv(state.discarded)),
            ]))
        }
        "forgetMemory" => {
            lock(&engine.memory_sinks).remove(req_str(v, "fileId")?);
            Ok(empty_outcome(vec![]))
        }
        _ => Err(Error::Arg("unknown transfer method")),
    }
}

// ------------------------------------------------------------ remote
//
// 远控 facade:remote.rs 双状态机(主控 RemoteController + 被控
// RemoteHost)暴露为 remote.request/respond/end/sendInput 等方法,
// 形状对齐 Qt 壳约定:
//   remote.request{peerId,permissions{view,input,clipboard,file}}
//   remote.respond{peerId,accept,permissions{...}}
//   remote.end{peerId}
//   remote.sendInput{peerId,event{kind:"pointerDown"|"pointerUp"|
//     "keyDown",x,y(0..1 归一化),button(Qt::MouseButton int),
//     key(Qt::Key int),text,modifiers(Qt::KeyboardModifiers int)}}
// 事件经 engine.pollEvents / engine.tick / rendezvous outcome 以
// module="remote" 上报:type=remoteRequested(触发授权弹窗)/
// remoteAccepted/remoteRejected/remoteEnded/remoteInput(门控
// 通过的键鼠,平台注入层消费,facade 内不注入)/remoteInputDropped。
//
// 信令载荷 {kind:"remote",v:1,messageBase64:<RemoteMessage 线
// 字节>} 走 rendezvous signal 加密通道(令牌密封,AAD 绑收发
// 双方):入站 from=deviceId 经 store 解析为已配对指纹作为传输层
// 认证指纹喂状态机(不信任消息内自报值,remote.rs 信任模型)。
// 出站两模式均真路由:sans-IO 经 rendezvous.send_signal
// 生成帧进 outcome.frames(壳写 WS);transport 经真节点
// crate::engine::Engine::send_signal 直写中转 WS(帧不回
// outcome),入站 signal 在 pollEvents 拦截。中转未配置/
// 未连接时排队待 tick/pollEvents 冲刷,transportRouted=false
// + queuedSignals 如实标注,不假装已发出;transportRouted
// =true 表示出站队列已全部交给中转传输(signals[] 只报本次
// 新生成,壳不得再手动投递)。
// 媒体帧管线不在 facade 内(见 remote_pipeline / remote-desktop)。

/// 出站信令通道:已配对令牌密封 / 公网主控方向(主连接
/// raw)/ 公网被控方向(别名连接 raw)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalChannel {
    Paired,
    PublicMain,
    PublicAlias,
}

/// 远控 facade 状态:双状态机 + 出站信令队列。
struct RemoteFacade {
    host: RemoteHost,
    controller: RemoteController,
    /// 本机平台被控能力上限(respond 时 input=false 再降 ViewOnly)。
    platform_capability: Capability,
    displays: Vec<DisplayInfo>,
    host_peer_id: Option<String>,
    controller_peer_id: Option<String>,
    /// 公网远控被控状态机(remote_public;验证码/审计/
    /// 待授权/会话),与已配对 host 并存但互斥占用。
    public_host: PublicHost,
    /// 公网远控主控状态机(拨号后 Some,终结后保留供
    /// state 查询,下次拨号替换)。
    public_controller: Option<PublicController>,
    /// sans-IO 模式别名连接状态机(壳驱动第二条 WS);
    /// transport 模式别名连接在真节点内,此处恒 None。
    public_alias: Option<RendezvousClient>,
    /// 待发信令 (to deviceId, payload, 通道);同通道保序,
    /// 冲刷失败留队待 tick/pollEvents 重试。
    outbox: Vec<(String, Value, SignalChannel)>,
    /// 本次调用新入队信号(outcome.signals 只报新增,避免壳
    /// 手动路由时把历史队列重复投递)。
    report_signals: Vec<(String, Value)>,
}

impl RemoteFacade {
    fn new(cfg: &Value, identity: &Identity) -> Result<RemoteFacade> {
        let remote_cfg = cfg.get("remote").filter(|r| r.is_object());
        let platform = opt_str(cfg, "platform").unwrap_or("");
        let capability = match remote_cfg
            .and_then(|r| opt_str(r, "capability"))
            .and_then(parse_capability)
        {
            Some(c) => c,
            None => match platform {
                // iOS 系统禁止注入只能看屏;Android 无障碍注入。
                "ios" => Capability::ViewOnly,
                "android" => Capability::Accessibility,
                _ if cfg!(target_os = "ios") => Capability::ViewOnly,
                _ if cfg!(target_os = "android") => Capability::Accessibility,
                _ => Capability::FullControl,
            },
        };
        let displays = remote_cfg
            .and_then(|r| r.get("displays"))
            .map(parse_displays)
            .transpose()?
            .unwrap_or_default();
        let name = if identity.device_name.is_empty() {
            identity.device_id.clone()
        } else {
            identity.device_name.clone()
        };
        let mut host_cfg = HostConfig::new(&identity.fingerprint, &name, capability);
        host_cfg.displays = displays.clone();
        // 策略上限缺省只开标注;剪贴板/文件在 respond 时按
        // 壳 permissions 收紧/放行(accept 时状态机复核)。
        if let Some(p) = remote_cfg.and_then(|r| r.get("allowedPermissions")) {
            host_cfg.allowed_permissions = parse_permissions(Some(p)).1;
        }
        let public_host = PublicHost::new(identity.clone(), host_cfg.clone(), true)?;
        let host = RemoteHost::new(host_cfg, Box::new(std::collections::HashSet::new()))?;
        let controller =
            RemoteController::new(ControllerConfig::new(&identity.fingerprint, &name))?;
        Ok(RemoteFacade {
            host,
            controller,
            platform_capability: capability,
            displays,
            host_peer_id: None,
            controller_peer_id: None,
            public_host,
            public_controller: None,
            public_alias: None,
            outbox: Vec::new(),
            report_signals: Vec::new(),
        })
    }

    /// 已配对指纹表从 store 刷新(配对/解绑后自动跟随)。
    fn refresh_paired(&mut self, store: &Store) {
        if let Ok(peers) = store.all_peers() {
            let fps: std::collections::HashSet<String> = peers
                .into_iter()
                .map(|p| p.cert_fingerprint)
                .filter(|fp| remote::is_valid_fingerprint(fp))
                .collect();
            self.host.set_paired(Box::new(fps));
        }
    }

    fn queue_messages(&mut self, to_peer_id: &str, messages: &[RemoteMessage]) {
        for msg in messages {
            match remote_signal_payload(msg) {
                Ok(payload) => {
                    self.outbox
                        .push((to_peer_id.to_string(), payload.clone(), SignalChannel::Paired));
                    self.report_signals.push((to_peer_id.to_string(), payload));
                }
                Err(_) => {}
            }
        }
    }

    /// 公网信令入队:被控回应走别名通道,主控拨号/输入
    /// 走主连接通道(由调用方按方向选)。
    fn queue_public(&mut self, outcome: &PublicOutcome, channel: SignalChannel) {
        for sig in &outcome.send {
            self.outbox
                .push((sig.to.clone(), sig.payload.clone(), channel));
            self.report_signals.push((sig.to.clone(), sig.payload.clone()));
        }
    }

    fn state_str(&self) -> &'static str {
        if self.host.session_info().is_some() || self.controller.is_active() {
            "active"
        } else if self.host.pending_request().is_some() {
            "incoming"
        } else if self.controller.is_waiting() {
            "requesting"
        } else {
            "idle"
        }
    }
}

fn parse_capability(s: &str) -> Option<Capability> {
    match s {
        "viewOnly" | "view_only" | "view" => Some(Capability::ViewOnly),
        "accessibility" => Some(Capability::Accessibility),
        "fullControl" | "full_control" | "full" => Some(Capability::FullControl),
        _ => None,
    }
}

fn capability_str(c: Capability) -> &'static str {
    match c {
        Capability::ViewOnly => "viewOnly",
        Capability::Accessibility => "accessibility",
        Capability::FullControl => "fullControl",
    }
}

/// 壳 permissions 形状 {view,input,clipboard,file} →
/// (是否允许操作, remote.rs Permissions)。
/// view→ANNOTATE(看屏指导标注),clipboard→双向剪贴板,
/// file→FILE_DROP;input 决定 capability 不占权限位。
/// 也接受数组形状 ["annotate","clipboardToHost",...]。
fn parse_permissions(v: Option<&Value>) -> (bool, Permissions) {
    let mut input = true;
    let mut perms = Permissions::ANNOTATE;
    match v {
        Some(Value::Object(_)) => {
            let obj = v.unwrap();
            input = !matches!(obj.get("input"), Some(Value::Bool(false)));
            if matches!(obj.get("view"), Some(Value::Bool(false))) {
                perms = Permissions::NONE;
            }
            if opt_bool(obj, "annotate") {
                perms = perms | Permissions::ANNOTATE;
            }
            if opt_bool(obj, "clipboard") || opt_bool(obj, "clipboardToHost") {
                perms = perms | Permissions::CLIPBOARD_TO_HOST;
            }
            if opt_bool(obj, "clipboard") || opt_bool(obj, "clipboardToController") {
                perms = perms | Permissions::CLIPBOARD_TO_CONTROLLER;
            }
            if opt_bool(obj, "file") || opt_bool(obj, "fileDrop") {
                perms = perms | Permissions::FILE_DROP;
            }
        }
        Some(Value::Array(items)) => {
            perms = Permissions::NONE;
            input = false;
            for item in items.iter().filter_map(|x| x.as_str()) {
                match item {
                    "input" => input = true,
                    "view" | "annotate" => perms = perms | Permissions::ANNOTATE,
                    "clipboard" => {
                        perms = perms
                            | Permissions::CLIPBOARD_TO_HOST
                            | Permissions::CLIPBOARD_TO_CONTROLLER
                    }
                    "clipboardToHost" => perms = perms | Permissions::CLIPBOARD_TO_HOST,
                    "clipboardToController" => {
                        perms = perms | Permissions::CLIPBOARD_TO_CONTROLLER
                    }
                    "file" | "fileDrop" => perms = perms | Permissions::FILE_DROP,
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (input, perms)
}

fn permissions_json(p: Permissions) -> Value {
    obj(vec![
        ("view", bv(true)),
        (
            "clipboard",
            bv(p.contains(Permissions::CLIPBOARD_TO_HOST)
                || p.contains(Permissions::CLIPBOARD_TO_CONTROLLER)),
        ),
        ("file", bv(p.contains(Permissions::FILE_DROP))),
        ("annotate", bv(p.contains(Permissions::ANNOTATE))),
        (
            "clipboardToHost",
            bv(p.contains(Permissions::CLIPBOARD_TO_HOST)),
        ),
        (
            "clipboardToController",
            bv(p.contains(Permissions::CLIPBOARD_TO_CONTROLLER)),
        ),
        ("bits", iv(p.bits() as i64)),
    ])
}

fn parse_displays(v: &Value) -> Result<Vec<DisplayInfo>> {
    let arr = v.as_array().ok_or_else(arg_err)?;
    let mut out = Vec::new();
    for (i, d) in arr.iter().enumerate() {
        out.push(DisplayInfo {
            id: opt_i64(d, "id", i as i64).clamp(0, 65535) as u16,
            width_px: opt_i64(d, "width", 0).clamp(0, 65535) as u32,
            height_px: opt_i64(d, "height", 0).clamp(0, 65535) as u32,
            scale_milli: opt_i64(d, "scaleMilli", 1000).clamp(1, 8000) as u32,
            primary: opt_bool(d, "primary") || i == 0,
        });
    }
    Ok(out)
}

fn displays_json(displays: &[DisplayInfo]) -> Value {
    Value::Array(
        displays
            .iter()
            .map(|d| {
                obj(vec![
                    ("id", iv(d.id as i64)),
                    ("width", iv(d.width_px as i64)),
                    ("height", iv(d.height_px as i64)),
                    ("scaleMilli", iv(d.scale_milli as i64)),
                    ("primary", bv(d.primary)),
                ])
            })
            .collect(),
    )
}

fn session_json(info: &SessionInfo, peer_id: Option<&str>) -> Value {
    obj(vec![
        ("sessionId", uv(info.session_id)),
        (
            "peerId",
            match peer_id {
                Some(id) => sv(id),
                None => Value::Null,
            },
        ),
        ("peerName", sv(&info.peer_name)),
        ("peerFingerprint", sv(&info.peer_fingerprint)),
        ("capability", sv(capability_str(info.capability))),
        ("permissions", permissions_json(info.permissions)),
        ("startedMs", iv(info.started_ms)),
        ("unattended", bv(info.unattended)),
        ("safetyCode", sv(&info.safety_code)),
    ])
}

/// 当前数据源 store:transport 模式用真节点 store(与门面同库
/// 但以真节点连接为准),sans-IO 用门面 store。
fn engine_store(engine: &Engine) -> Arc<Store> {
    match &engine.live {
        Some(live) => live.node.store(),
        None => Arc::clone(&engine.store),
    }
}

/// peerId → (指纹, 名字);未配对/指纹非法明确报错,
/// 不让申请假装发出。
fn resolve_peer(engine: &Engine, peer_id: &str) -> Result<(String, String)> {
    let store = engine_store(engine);
    let peer = store
        .get_peer(peer_id)?
        .ok_or(Error::Arg("peer not paired (unknown peerId)"))?;
    if !remote::is_valid_fingerprint(&peer.cert_fingerprint) {
        return Err(Error::Arg("peer fingerprint unavailable"));
    }
    Ok((peer.cert_fingerprint, peer.device_name))
}

fn peer_id_of_fingerprint(engine: &Engine, fingerprint: &str) -> Option<String> {
    engine_store(engine)
        .all_peers()
        .ok()?
        .into_iter()
        .find(|p| p.cert_fingerprint == fingerprint)
        .map(|p| p.device_id)
}

fn is_remote_signal(payload: &Value) -> bool {
    payload.get("kind").and_then(|k| k.as_str()) == Some("remote")
}

fn remote_signal_payload(msg: &RemoteMessage) -> Result<Value> {
    Ok(obj(vec![
        ("kind", sv("remote")),
        ("v", iv(1)),
        ("messageBase64", sv(&base64_encode(&msg.encode()?))),
    ]))
}

fn remote_event(pairs: Vec<(&str, Value)>) -> Value {
    let mut all = vec![("module", sv("remote"))];
    all.extend(pairs);
    obj(all)
}

fn input_event_json(event: &InputEvent) -> Value {
    let mut pairs: Vec<(&str, Value)> = vec![
        ("kind", sv(event.kind_name())),
        ("summary", sv(&event.log_summary())),
    ];
    let coord = |pairs: &mut Vec<(&str, Value)>, display_id: u16, x: u32, y: u32| {
        pairs.push(("displayId", iv(display_id as i64)));
        pairs.push(("xMicro", iv(x as i64)));
        pairs.push(("yMicro", iv(y as i64)));
        pairs.push((
            "x",
            Value::Num(format!("{:.6}", remote::micro_to_norm(x))),
        ));
        pairs.push((
            "y",
            Value::Num(format!("{:.6}", remote::micro_to_norm(y))),
        ));
    };
    match event {
        InputEvent::MouseMove { display_id, x, y } => coord(&mut pairs, *display_id, *x, *y),
        InputEvent::MouseButton {
            display_id,
            x,
            y,
            button,
            pressed,
            click_count,
        } => {
            coord(&mut pairs, *display_id, *x, *y);
            pairs.push(("button", iv(*button as i64)));
            pairs.push(("pressed", bv(*pressed)));
            pairs.push(("clickCount", iv(*click_count as i64)));
        }
        InputEvent::Wheel {
            display_id,
            x,
            y,
            delta_x_milli,
            delta_y_milli,
        } => {
            coord(&mut pairs, *display_id, *x, *y);
            pairs.push(("deltaXMilli", iv(*delta_x_milli as i64)));
            pairs.push(("deltaYMilli", iv(*delta_y_milli as i64)));
        }
        InputEvent::Key {
            code,
            pressed,
            modifiers,
        } => {
            pairs.push(("code", iv(*code as i64)));
            pairs.push(("pressed", bv(*pressed)));
            pairs.push(("modifiers", iv(modifiers.bits() as i64)));
        }
        InputEvent::TextInput { text } => {
            // 文本内容交注入层(事件即注入通道),日志侧只记摘要。
            pairs.push(("text", sv(text)));
        }
        InputEvent::Clipboard { format, data } => {
            pairs.push(("format", sv(format.as_str())));
            pairs.push(("dataBase64", sv(&base64_encode(data))));
        }
        InputEvent::FileDrag {
            phase,
            display_id,
            x,
            y,
            file_count,
            total_bytes,
        } => {
            coord(&mut pairs, *display_id, *x, *y);
            pairs.push(("phase", iv(*phase as i64)));
            pairs.push(("fileCount", iv(*file_count as i64)));
            pairs.push(("totalBytes", uv(*total_bytes)));
        }
        InputEvent::Annotation {
            kind,
            display_id,
            x,
            y,
            color_rgba,
        } => {
            coord(&mut pairs, *display_id, *x, *y);
            pairs.push(("annotationKind", iv(*kind as i64)));
            pairs.push(("colorRgba", uv(*color_rgba as u64)));
        }
    }
    obj(pairs)
}

fn host_event_json(
    engine: &Engine,
    remote: &RemoteFacade,
    event: &HostEvent,
) -> Value {
    let peer_id = |fp: &str| {
        peer_id_of_fingerprint(engine, fp)
            .or_else(|| remote.host_peer_id.clone())
            .map(|id| sv(&id))
            .unwrap_or(Value::Null)
    };
    match event {
        HostEvent::RequestReceived(p) => remote_event(vec![
            ("type", sv("remoteRequested")),
            ("peerId", peer_id(&p.request.controller_fingerprint)),
            ("peerName", sv(&p.request.controller_name)),
            ("peerFingerprint", sv(&p.request.controller_fingerprint)),
            ("shortFingerprint", sv(&p.short_fingerprint)),
            ("safetyCode", sv(&p.safety_code)),
            ("requestId", uv(p.request.request_id)),
            (
                "requestedCapability",
                sv(capability_str(p.request.requested_capability)),
            ),
            (
                "requestedPermissions",
                permissions_json(p.request.requested_permissions),
            ),
            ("capability", sv(capability_str(p.granted_capability))),
            ("permissions", permissions_json(p.granted_permissions)),
            ("reason", sv(&p.request.reason)),
            ("deadlineMs", iv(p.deadline_ms)),
        ]),
        HostEvent::RequestRejected {
            request_id,
            peer_fingerprint,
            reason,
        } => remote_event(vec![
            ("type", sv("remoteRequestRejected")),
            ("peerId", peer_id(peer_fingerprint)),
            ("requestId", uv(*request_id)),
            ("reason", sv(reason.as_str())),
        ]),
        HostEvent::RequestExpired {
            request_id,
            peer_fingerprint,
        } => remote_event(vec![
            ("type", sv("remoteRequestExpired")),
            ("peerId", peer_id(peer_fingerprint)),
            ("requestId", uv(*request_id)),
        ]),
        HostEvent::RequestCancelled {
            request_id,
            peer_fingerprint,
        } => remote_event(vec![
            ("type", sv("remoteEnded")),
            ("peerId", peer_id(peer_fingerprint)),
            ("requestId", uv(*request_id)),
            ("message", sv("request cancelled")),
        ]),
        HostEvent::SessionStarted(info) => remote_event(vec![
            ("type", sv("remoteAccepted")),
            ("role", sv("host")),
            (
                "peerId",
                peer_id(&info.peer_fingerprint),
            ),
            ("session", session_json(info, remote.host_peer_id.as_deref())),
        ]),
        HostEvent::SessionEnded {
            session_id,
            peer_fingerprint,
            reason,
            duration_ms,
        } => remote_event(vec![
            ("type", sv("remoteEnded")),
            ("role", sv("host")),
            ("peerId", peer_id(peer_fingerprint)),
            ("sessionId", uv(*session_id)),
            ("message", sv(reason.as_str())),
            ("durationMs", iv(*duration_ms)),
        ]),
        HostEvent::Input(event) => remote_event(vec![
            ("type", sv("remoteInput")),
            (
                "peerId",
                remote
                    .host_peer_id
                    .as_ref()
                    .map(|id| sv(id))
                    .unwrap_or(Value::Null),
            ),
            ("event", input_event_json(event)),
        ]),
        HostEvent::InputDropped { summary, reason } => remote_event(vec![
            ("type", sv("remoteInputDropped")),
            ("summary", sv(summary)),
            ("reason", sv(reason)),
            ("message", sv(reason)),
        ]),
        HostEvent::PasswordFailed {
            peer_fingerprint,
            failures,
            locked_until_ms,
        } => remote_event(vec![
            ("type", sv("remotePasswordFailed")),
            ("peerId", peer_id(peer_fingerprint)),
            ("failures", iv(*failures as i64)),
            (
                "lockedUntilMs",
                locked_until_ms.map(iv).unwrap_or(Value::Null),
            ),
        ]),
        HostEvent::MessageDropped { detail } => remote_event(vec![
            ("type", sv("remoteMessageDropped")),
            ("message", sv(detail)),
        ]),
    }
}

fn controller_event_json(
    _engine: &Engine,
    remote: &RemoteFacade,
    event: &ControllerEvent,
) -> Value {
    let peer_id = remote
        .controller_peer_id
        .as_ref()
        .map(|id| sv(id))
        .unwrap_or(Value::Null);
    match event {
        ControllerEvent::RequestSent {
            request_id,
            target_fingerprint,
        } => remote_event(vec![
            ("type", sv("remoteRequestSent")),
            ("peerId", peer_id),
            ("peerFingerprint", sv(target_fingerprint)),
            ("requestId", uv(*request_id)),
        ]),
        ControllerEvent::SessionStarted { info, displays } => remote_event(vec![
            ("type", sv("remoteAccepted")),
            ("role", sv("controller")),
            ("peerId", peer_id),
            (
                "session",
                session_json(info, remote.controller_peer_id.as_deref()),
            ),
            ("displays", displays_json(displays)),
        ]),
        ControllerEvent::RequestRejected { reason, message } => remote_event(vec![
            ("type", sv("remoteRejected")),
            ("peerId", peer_id),
            ("reason", sv(reason.as_str())),
            ("message", sv(message)),
        ]),
        ControllerEvent::RequestTimedOut { request_id } => remote_event(vec![
            ("type", sv("remoteRejected")),
            ("peerId", peer_id),
            ("requestId", uv(*request_id)),
            ("reason", sv("timeout")),
            ("message", sv("request timed out")),
        ]),
        ControllerEvent::RequestCancelled { request_id } => remote_event(vec![
            ("type", sv("remoteEnded")),
            ("peerId", peer_id),
            ("requestId", uv(*request_id)),
            ("message", sv("request cancelled")),
        ]),
        ControllerEvent::SessionEnded { session_id, reason } => remote_event(vec![
            ("type", sv("remoteEnded")),
            ("role", sv("controller")),
            ("peerId", peer_id),
            ("sessionId", uv(*session_id)),
            ("message", sv(reason.as_str())),
        ]),
        ControllerEvent::ClipboardReceived { format, data } => remote_event(vec![
            ("type", sv("remoteClipboard")),
            ("peerId", peer_id),
            ("format", sv(format.as_str())),
            ("dataBase64", sv(&base64_encode(data))),
        ]),
        ControllerEvent::ClipboardDropped { reason } => remote_event(vec![
            ("type", sv("remoteInputDropped")),
            ("peerId", peer_id),
            ("reason", sv(reason)),
            ("message", sv(reason)),
        ]),
        ControllerEvent::MessageDropped { detail } => remote_event(vec![
            ("type", sv("remoteMessageDropped")),
            ("peerId", peer_id),
            ("message", sv(detail)),
        ]),
    }
}

/// 冲刷出站信令队列,两模式均真路由,队首失败停队保序:
/// - transport:真节点 Engine::send_signal 直写中转 WS,
///   帧不回 outcome(返回空帧);未配置/未连接中转时
///   send_signal 报错,信号留队待 pollEvents/tick 重试。
/// - sans-IO:rendezvous.send_signal 生成帧返回,壳写 WS。
fn flush_outbox_locked(engine: &Engine, remote: &mut RemoteFacade) -> Vec<Vec<u8>> {
    // 逐条尝试、失败留队(同通道保序;某通道未连不阻塞
    // 其他通道,如别名未上线时已配对信令照常发出)。
    let mut frames = Vec::new();
    let mut remaining = Vec::new();
    let queue = std::mem::take(&mut remote.outbox);
    for (to, payload, channel) in queue {
        let sent = match (&engine.live, channel) {
            (Some(live), SignalChannel::Paired) => live.node.send_signal(&to, &payload).is_ok(),
            (Some(live), SignalChannel::PublicMain) => {
                live.node.send_public_signal(&to, &payload).is_ok()
            }
            (Some(live), SignalChannel::PublicAlias) => {
                live.node.send_public_signal_alias(&to, &payload).is_ok()
            }
            (None, SignalChannel::Paired) => {
                // 令牌表跟随 store(新配对对端 rendezvous 可能还没种)。
                if let Ok(peers) = peer_tokens(&engine_store(engine)) {
                    lock(&engine.rendezvous).set_peers(peers);
                }
                match lock(&engine.rendezvous).send_signal(&to, &payload) {
                    Ok(out) => {
                        frames.extend(out.frames);
                        true
                    }
                    Err(_) => false,
                }
            }
            (None, SignalChannel::PublicMain) => {
                match lock(&engine.rendezvous).send_public_signal(&to, &payload) {
                    Ok(out) => {
                        frames.extend(out.frames);
                        true
                    }
                    Err(_) => false,
                }
            }
            (None, SignalChannel::PublicAlias) => match remote.public_alias.as_mut() {
                Some(alias) => match alias.send_public_signal(&to, &payload) {
                    Ok(out) => {
                        frames.extend(out.frames);
                        true
                    }
                    Err(_) => false,
                },
                None => false,
            },
        };
        if !sent {
            remaining.push((to, payload, channel));
        }
    }
    remote.outbox = remaining;
    frames
}

fn flush_remote_outbox(engine: &Engine) -> Vec<Vec<u8>> {
    let mut remote = lock(&engine.remote);
    flush_outbox_locked(engine, &mut remote)
}

/// 取走本次新生成信号报告(engine.tick/pollEvents/rendezvous
/// outcome 用,避免积压到下一次 remote.* outcome 重复上报)。
fn take_remote_report_signals(engine: &Engine) -> Vec<Value> {
    let mut remote = lock(&engine.remote);
    remote
        .report_signals
        .drain(..)
        .map(|(to, payload)| obj(vec![("to", sv(&to)), ("payload", payload)]))
        .collect()
}

/// 入站 remote signal:解析认证指纹 → 路由到被控/主控状态机 →
/// 事件 + 回应信号入队(冲刷归调用方上下文)。
fn handle_remote_signal(
    engine: &Engine,
    from_peer_id: &str,
    payload: &Value,
    now: i64,
) -> Vec<Value> {
    let Some(b64) = payload.get("messageBase64").and_then(|x| x.as_str()) else {
        return vec![remote_event(vec![
            ("type", sv("remoteMessageDropped")),
            ("peerId", sv(from_peer_id)),
            ("message", sv("remote signal missing messageBase64")),
        ])];
    };
    let msg = match base64_decode(b64).and_then(|bytes| RemoteMessage::decode(&bytes)) {
        Ok(msg) => msg,
        Err(e) => {
            return vec![remote_event(vec![
                ("type", sv("remoteMessageDropped")),
                ("peerId", sv(from_peer_id)),
                ("message", sv(&format!("bad remote message: {e}"))),
            ])]
        }
    };
    let (auth_fp, _name) = match resolve_peer(engine, from_peer_id) {
        Ok(v) => v,
        Err(_) => {
            return vec![remote_event(vec![
                ("type", sv("remoteMessageDropped")),
                ("peerId", sv(from_peer_id)),
                ("message", sv("remote signal from unpaired peer")),
            ])]
        }
    };
    let mut remote = lock(&engine.remote);
    remote.refresh_paired(&engine_store(engine));
    // 路由:Request/Input 归被控,Accept/Reject 归主控,
    // End/KeepAlive 按会话对端指纹判定角色。
    let to_host = match &msg {
        RemoteMessage::Request(_) => true,
        RemoteMessage::Accept(_) | RemoteMessage::Reject(_) => false,
        RemoteMessage::Input(m) => {
            let host_match = remote
                .host
                .session_info()
                .map(|s| s.session_id == m.session_id)
                .unwrap_or(false);
            let ctrl_match = remote
                .controller
                .session_info()
                .map(|s| s.session_id == m.session_id)
                .unwrap_or(false);
            host_match || !ctrl_match
        }
        RemoteMessage::End(_) | RemoteMessage::KeepAlive(_) => {
            let host_peer = remote
                .host
                .session_info()
                .map(|s| s.peer_fingerprint == auth_fp)
                .unwrap_or(false)
                || remote
                    .host
                    .pending_request()
                    .map(|p| p.request.controller_fingerprint == auth_fp)
                    .unwrap_or(false);
            let ctrl_peer = remote
                .controller
                .session_info()
                .map(|s| s.peer_fingerprint == auth_fp)
                .unwrap_or(false)
                || (remote.controller.is_waiting()
                    && remote.controller_peer_id.as_deref() == Some(from_peer_id));
            host_peer || !ctrl_peer
        }
    };
    let mut events = Vec::new();
    if to_host {
        if matches!(msg, RemoteMessage::Request(_)) {
            remote.host_peer_id = Some(from_peer_id.to_string());
        }
        let out = remote.host.on_message(&auth_fp, msg, now);
        for e in &out.events {
            events.push(host_event_json(engine, &remote, e));
            if matches!(e, HostEvent::SessionEnded { .. }) {
                remote.host_peer_id = None;
            }
        }
        remote.queue_messages(from_peer_id, &out.send);
    } else {
        let out = remote.controller.on_message(&auth_fp, msg, now);
        for e in &out.events {
            events.push(controller_event_json(engine, &remote, e));
            if matches!(
                e,
                ControllerEvent::SessionEnded { .. }
                    | ControllerEvent::RequestRejected { .. }
                    | ControllerEvent::RequestTimedOut { .. }
                    | ControllerEvent::RequestCancelled { .. }
            ) {
                remote.controller_peer_id = None;
            }
        }
        remote.queue_messages(from_peer_id, &out.send);
    }
    events
}


/// 公网事件 JSON(module=remote,public=true 与已配对
/// 事件区分;type 以 public 前缀或复用 remote* 终态)。
fn public_event_json(engine: &Engine, remote: &RemoteFacade, event: &PublicEvent) -> Value {
    let target_wire = remote
        .public_controller
        .as_ref()
        .map(|c| c.target().wire());
    let with_public = |mut v: Value, peer_id: Option<String>| -> Value {
        if let Value::Object(pairs) = &mut v {
            pairs.retain(|(k, _)| k != "peerId" && k != "public");
            pairs.push((
                "peerId".to_string(),
                peer_id.map(|id| sv(&id)).unwrap_or(Value::Null),
            ));
            pairs.push(("public".to_string(), bv(true)));
        }
        v
    };
    match event {
        PublicEvent::HostRequested {
            pending,
            from_device_id,
            click_required,
        } => remote_event(vec![
            ("type", sv("publicRequested")),
            ("public", bv(true)),
            ("peerId", sv(from_device_id)),
            ("peerName", sv(&pending.request.controller_name)),
            (
                "peerFingerprint",
                sv(&pending.request.controller_fingerprint),
            ),
            ("shortFingerprint", sv(&pending.short_fingerprint)),
            ("safetyCode", sv(&pending.safety_code)),
            ("requestId", uv(pending.request.request_id)),
            (
                "requestedCapability",
                sv(capability_str(pending.request.requested_capability)),
            ),
            (
                "requestedPermissions",
                permissions_json(pending.request.requested_permissions),
            ),
            ("capability", sv(capability_str(pending.granted_capability))),
            ("permissions", permissions_json(pending.granted_permissions)),
            ("reason", sv(&pending.request.reason)),
            ("deadlineMs", iv(pending.deadline_ms)),
            ("clickRequired", bv(*click_required)),
        ]),
        PublicEvent::HostCodeRejected { from, verdict } => remote_event(vec![
            ("type", sv("publicCodeRejected")),
            ("public", bv(true)),
            ("role", sv("host")),
            ("peerFingerprint", sv(from)),
            ("verdict", sv(verdict.as_str())),
        ]),
        PublicEvent::HostRateLimited { from } => remote_event(vec![
            ("type", sv("publicRateLimited")),
            ("public", bv(true)),
            ("peerId", sv(from)),
        ]),
        // 被控终态/输入事件 peerId 置 null(对端 deviceId
        // 已在 publicRequested 给出,壳以 sessionId 关联)。
        PublicEvent::Host(e) => with_public(host_event_json(engine, remote, e), None),
        PublicEvent::ControllerHostVerified {
            fingerprint,
            safety_code,
        } => remote_event(vec![
            ("type", sv("publicHostVerified")),
            ("public", bv(true)),
            (
                "peerId",
                target_wire.as_ref().map(|id| sv(id)).unwrap_or(Value::Null),
            ),
            ("peerFingerprint", sv(fingerprint)),
            ("safetyCode", sv(safety_code)),
        ]),
        PublicEvent::ControllerCodeRejected { verdict } => remote_event(vec![
            ("type", sv("publicCodeRejected")),
            ("public", bv(true)),
            ("role", sv("controller")),
            (
                "peerId",
                target_wire.as_ref().map(|id| sv(id)).unwrap_or(Value::Null),
            ),
            ("verdict", sv(verdict)),
        ]),
        PublicEvent::ControllerRejected { reason } => remote_event(vec![
            ("type", sv("publicRejected")),
            ("public", bv(true)),
            (
                "peerId",
                target_wire.as_ref().map(|id| sv(id)).unwrap_or(Value::Null),
            ),
            ("reason", sv(reason)),
            ("message", sv(reason)),
        ]),
        PublicEvent::Controller(e) => {
            with_public(controller_event_json(engine, remote, e), target_wire)
        }
        PublicEvent::Dropped { detail } => remote_event(vec![
            ("type", sv("publicMessageDropped")),
            ("public", bv(true)),
            ("message", sv(detail)),
        ]),
    }
}

/// 入站公网信令:按 role 路由被控/主控状态机,回应入队
/// (被控走别名通道,主控走主连接),冲刷归调用方。
fn handle_public_signal(
    engine: &Engine,
    from: &str,
    payload: &Value,
    now: i64,
) -> Vec<Value> {
    let mut remote = lock(&engine.remote);
    // 已配对远控占用时公网拨号回 busy(双会话互斥)。
    let paired_busy =
        remote.host.pending_request().is_some() || remote.host.session_info().is_some();
    remote.public_host.set_external_busy(paired_busy);
    let outcome = match payload.get("role").and_then(|v| v.as_str()) {
        Some("controller") => {
            let out = remote.public_host.on_signal(from, payload, now);
            remote.queue_public(&out, SignalChannel::PublicAlias);
            out
        }
        Some("host") => match remote.public_controller.as_mut() {
            Some(ctrl) => {
                let out = ctrl.on_signal(from, payload, now);
                remote.queue_public(&out, SignalChannel::PublicMain);
                out
            }
            None => PublicOutcome {
                send: Vec::new(),
                events: vec![PublicEvent::Dropped {
                    detail: "public signal without controller".to_string(),
                }],
            },
        },
        _ => PublicOutcome {
            send: Vec::new(),
            events: vec![PublicEvent::Dropped {
                detail: "public signal missing role".to_string(),
            }],
        },
    };
    outcome
        .events
        .iter()
        .map(|e| public_event_json(engine, &remote, e))
        .collect()
}

fn public_state_json(engine: &Engine, remote: &RemoteFacade) -> Value {
    let host = &remote.public_host;
    let alias_connected = match &engine.live {
        Some(live) => live.node.public_alias_connected(),
        None => remote
            .public_alias
            .as_ref()
            .map(|a| a.is_connected())
            .unwrap_or(false),
    };
    let alias_started = engine.live.is_some() && alias_connected
        || remote.public_alias.is_some()
        || (engine.live.is_some() && host.has_code());
    let ctrl = remote.public_controller.as_ref();
    obj(vec![
        ("publicId", sv(&host.public_id().display())),
        ("publicIdWire", sv(&host.public_id().wire())),
        ("relayUrl", sv(remote_public::PUBLIC_RELAY_URL)),
        ("aliasStarted", bv(alias_started)),
        ("aliasConnected", bv(alias_connected)),
        ("codeIssued", bv(host.has_code())),
        (
            "codeExpiresMs",
            host.code_expires_ms().map(iv).unwrap_or(Value::Null),
        ),
        ("requireClickConfirm", bv(host.require_click_confirm())),
        (
            "hostState",
            sv(if host.session_info().is_some() {
                "active"
            } else if host.pending_request().is_some() {
                "incoming"
            } else if host.has_code() {
                "waiting"
            } else {
                "idle"
            }),
        ),
        (
            "hostSession",
            host.session_info()
                .as_ref()
                .map(|s| session_json(s, None))
                .unwrap_or(Value::Null),
        ),
        (
            "pendingRequest",
            match host.pending_request() {
                Some(p) => obj(vec![
                    ("requestId", uv(p.request.request_id)),
                    ("peerName", sv(&p.request.controller_name)),
                    (
                        "peerFingerprint",
                        sv(&p.request.controller_fingerprint),
                    ),
                    ("safetyCode", sv(&p.safety_code)),
                    ("shortFingerprint", sv(&p.short_fingerprint)),
                    ("deadlineMs", iv(p.deadline_ms)),
                ]),
                None => Value::Null,
            },
        ),
        (
            "controllerState",
            sv(match ctrl {
                None => "idle",
                Some(c) if c.is_active() => "active",
                Some(c) if c.is_waiting() => "requesting",
                Some(c) if c.is_done() => "done",
                Some(_) => "dialing",
            }),
        ),
        (
            "controllerTarget",
            ctrl.map(|c| sv(&c.target().display()))
                .unwrap_or(Value::Null),
        ),
        (
            "controllerSession",
            ctrl.and_then(|c| c.session_info())
                .as_ref()
                .map(|s| session_json(s, ctrl.map(|c| c.target().wire()).as_deref()))
                .unwrap_or(Value::Null),
        ),
        ("auditCount", iv(host.audit().len() as i64)),
    ])
}

fn public_audit_json(remote: &RemoteFacade) -> Value {
    Value::Array(
        remote
            .public_host
            .audit()
            .iter()
            .map(|event| match event {
                AuditEvent::CodeIssued { device_id, at_ms } => obj(vec![
                    ("type", sv("codeIssued")),
                    ("deviceId", sv(device_id)),
                    ("atMs", iv(*at_ms)),
                ]),
                AuditEvent::AttemptRejected {
                    from,
                    verdict,
                    at_ms,
                } => obj(vec![
                    ("type", sv("attemptRejected")),
                    ("from", sv(from)),
                    ("verdict", sv(verdict.as_str())),
                    ("atMs", iv(*at_ms)),
                ]),
                AuditEvent::RateLimited { from, at_ms } => obj(vec![
                    ("type", sv("rateLimited")),
                    ("from", sv(from)),
                    ("atMs", iv(*at_ms)),
                ]),
                AuditEvent::SessionAccepted {
                    from,
                    click_confirmed,
                    at_ms,
                } => obj(vec![
                    ("type", sv("sessionAccepted")),
                    ("from", sv(from)),
                    ("clickConfirmed", bv(*click_confirmed)),
                    ("atMs", iv(*at_ms)),
                ]),
                AuditEvent::SessionEnded { from, at_ms } => obj(vec![
                    ("type", sv("sessionEnded")),
                    ("from", sv(from)),
                    ("atMs", iv(*at_ms)),
                ]),
            })
            .collect(),
    )
}

/// 远控周期推进(超时/空闲/KeepAlive),事件 module=remote,
/// 出站信号入队待冲刷。
fn remote_tick(engine: &Engine, now: i64) -> Vec<Value> {
    let mut remote = lock(&engine.remote);
    let mut events = Vec::new();
    let host_out = remote.host.tick(now);
    if let Some(peer_id) = remote.host_peer_id.clone() {
        remote.queue_messages(&peer_id, &host_out.send);
    }
    for e in &host_out.events {
        events.push(host_event_json(engine, &remote, e));
        if matches!(e, HostEvent::SessionEnded { .. }) {
            remote.host_peer_id = None;
        }
    }
    let ctrl_out = remote.controller.tick(now);
    if let Some(peer_id) = remote.controller_peer_id.clone() {
        remote.queue_messages(&peer_id, &ctrl_out.send);
    }
    for e in &ctrl_out.events {
        events.push(controller_event_json(engine, &remote, e));
        if matches!(
            e,
            ControllerEvent::SessionEnded { .. }
                | ControllerEvent::RequestTimedOut { .. }
        ) {
            remote.controller_peer_id = None;
        }
    }
    // 公网双状态机周期推进(握手/申请超时、KeepAlive)。
    let paired_busy =
        remote.host.pending_request().is_some() || remote.host.session_info().is_some();
    remote.public_host.set_external_busy(paired_busy);
    let public_host_out = remote.public_host.tick(now);
    remote.queue_public(&public_host_out, SignalChannel::PublicAlias);
    for e in &public_host_out.events {
        events.push(public_event_json(engine, &remote, e));
    }
    if let Some(ctrl) = remote.public_controller.as_mut() {
        let public_ctrl_out = ctrl.tick(now);
        remote.queue_public(&public_ctrl_out, SignalChannel::PublicMain);
        for e in &public_ctrl_out.events {
            events.push(public_event_json(engine, &remote, e));
        }
    }
    events
}

fn opt_f64(v: &Value, key: &str) -> Option<f64> {
    match v.get(key) {
        Some(Value::Num(raw)) => raw.parse::<f64>().ok(),
        _ => None,
    }
}

fn coord_micro(v: &Value, float_key: &str, micro_key: &str) -> Result<u32> {
    if let Some(micro) = v.get(micro_key).and_then(|x| x.as_i64()) {
        if (0..=remote::NORM_MAX as i64).contains(&micro) {
            return Ok(micro as u32);
        }
        return Err(Error::Arg("coordinate out of range"));
    }
    let f = opt_f64(v, float_key).ok_or_else(arg_err)?;
    if !f.is_finite() {
        return Err(Error::Arg("coordinate not finite"));
    }
    remote::norm_to_micro(f.clamp(0.0, 1.0) as f32)
}

fn parse_mouse_button(v: &Value) -> MouseButton {
    if let Some(idx) = v.get("buttonIndex").and_then(|x| x.as_i64()) {
        return match idx {
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            3 => MouseButton::Back,
            4 => MouseButton::Forward,
            _ => MouseButton::Left,
        };
    }
    match v.get("button") {
        Some(Value::Str(s)) => match s.as_str() {
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            "back" => MouseButton::Back,
            "forward" => MouseButton::Forward,
            _ => MouseButton::Left,
        },
        // Qt::MouseButton:Left=1 Right=2 Middle=4 Back=8 Forward=16。
        Some(other) => match other.as_i64().unwrap_or(1) {
            2 => MouseButton::Right,
            4 => MouseButton::Middle,
            8 => MouseButton::Back,
            16 => MouseButton::Forward,
            _ => MouseButton::Left,
        },
        None => MouseButton::Left,
    }
}

fn parse_modifiers(v: &Value) -> Modifiers {
    let mut bits: u16 = 0;
    match v.get("modifiers") {
        Some(Value::Object(_)) => {
            let m = v.get("modifiers").unwrap();
            if opt_bool(m, "shift") {
                bits |= Modifiers::SHIFT.bits();
            }
            if opt_bool(m, "ctrl") || opt_bool(m, "control") {
                bits |= Modifiers::CTRL.bits();
            }
            if opt_bool(m, "alt") {
                bits |= Modifiers::ALT.bits();
            }
            if opt_bool(m, "meta") {
                bits |= Modifiers::META.bits();
            }
        }
        Some(Value::Array(items)) => {
            for item in items.iter().filter_map(|x| x.as_str()) {
                match item {
                    "shift" => bits |= Modifiers::SHIFT.bits(),
                    "ctrl" | "control" => bits |= Modifiers::CTRL.bits(),
                    "alt" => bits |= Modifiers::ALT.bits(),
                    "meta" => bits |= Modifiers::META.bits(),
                    _ => {}
                }
            }
        }
        Some(other) => {
            let raw = other.as_i64().unwrap_or(0);
            if raw >= 0x0100_0000 {
                // Qt::KeyboardModifiers 位。
                if raw & 0x0200_0000 != 0 {
                    bits |= Modifiers::SHIFT.bits();
                }
                if raw & 0x0400_0000 != 0 {
                    bits |= Modifiers::CTRL.bits();
                }
                if raw & 0x0800_0000 != 0 {
                    bits |= Modifiers::ALT.bits();
                }
                if raw & 0x1000_0000 != 0 {
                    bits |= Modifiers::META.bits();
                }
            } else if raw >= 0 {
                bits = (raw as u16) & 0b11_1111;
            }
        }
        None => {}
    }
    Modifiers::from_bits(bits).unwrap_or(Modifiers::NONE)
}

/// Qt::Key → USB HID usage(键盘页 0x07);未映射返回 None,
/// 调用方回退 TextInput(有 text 时)。
fn qt_key_to_hid(key: i64) -> Option<u32> {
    let usage = match key {
        0x41..=0x5a => 0x04 + (key - 0x41) as u32, // A..Z
        0x31..=0x39 => 0x1e + (key - 0x31) as u32, // 1..9
        0x30 => 0x27,                             // 0
        0x0100_0000 => 0x29,                      // Escape
        0x0100_0001 => 0x2b,                      // Tab
        0x0100_0003 => 0x2a,                      // Backspace
        0x0100_0004 | 0x0100_0005 => 0x28,        // Return/Enter
        0x0100_0006 => 0x49,                      // Insert
        0x0100_0007 => 0x4c,                      // Delete
        0x0100_0010 => 0x4a,                      // Home
        0x0100_0011 => 0x4d,                      // End
        0x0100_0012 => 0x50,                      // Left
        0x0100_0013 => 0x52,                      // Up
        0x0100_0014 => 0x4f,                      // Right
        0x0100_0015 => 0x51,                      // Down
        0x0100_0016 => 0x4b,                      // PageUp
        0x0100_0017 => 0x4e,                      // PageDown
        0x0100_0030..=0x0100_003b => 0x3a + (key - 0x0100_0030) as u32, // F1..F12
        0x20 => 0x2c,                             // Space
        0x2d => 0x2d,                             // -
        0x3d => 0x2e,                             // =
        0x5b => 0x2f,                             // [
        0x5d => 0x30,                             // ]
        0x5c => 0x31,                             // backslash
        0x3b => 0x33,                             // ;
        0x27 => 0x34,                             // '
        0x60 => 0x35,                             // `
        0x2c => 0x36,                             // ,
        0x2e => 0x37,                             // .
        0x2f => 0x38,                             // /
        _ => return None,
    };
    Some((0x07 << 16) | usage)
}

fn key_name_to_hid(name: &str) -> Option<u32> {
    if name.len() == 1 {
        let c = name.chars().next().unwrap();
        if c.is_ascii_alphabetic() {
            return qt_key_to_hid(c.to_ascii_uppercase() as i64);
        }
        return qt_key_to_hid(c as i64);
    }
    let qt = match name {
        "Escape" | "Esc" => 0x0100_0000,
        "Tab" => 0x0100_0001,
        "Backspace" => 0x0100_0003,
        "Enter" | "Return" => 0x0100_0004,
        "Delete" => 0x0100_0007,
        "Home" => 0x0100_0010,
        "End" => 0x0100_0011,
        "Left" | "ArrowLeft" => 0x0100_0012,
        "Up" | "ArrowUp" => 0x0100_0013,
        "Right" | "ArrowRight" => 0x0100_0014,
        "Down" | "ArrowDown" => 0x0100_0015,
        "PageUp" => 0x0100_0016,
        "PageDown" => 0x0100_0017,
        "Space" | " " => 0x20,
        _ => {
            if let Some(n) = name
                .strip_prefix('F')
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|n| (1..=12).contains(n))
            {
                return qt_key_to_hid(0x0100_0030 + n - 1);
            }
            return None;
        }
    };
    qt_key_to_hid(qt)
}

/// 壳键鼠事件 JSON → InputEvent(Qt 形状为主,别名兼容其他壳)。
fn parse_input_event(v: &Value) -> Result<InputEvent> {
    let kind = req_str(v, "kind")?;
    let display_id = opt_i64(v, "displayId", 0).clamp(0, 65535) as u16;
    let xy = |v: &Value| -> Result<(u32, u32)> {
        Ok((coord_micro(v, "x", "xMicro")?, coord_micro(v, "y", "yMicro")?))
    };
    match kind {
        "pointerMove" | "mouseMove" | "move" => {
            let (x, y) = xy(v)?;
            Ok(InputEvent::MouseMove { display_id, x, y })
        }
        "pointerDown" | "mouseDown" | "buttonDown" | "pointerUp" | "mouseUp"
        | "buttonUp" => {
            let (x, y) = xy(v)?;
            Ok(InputEvent::MouseButton {
                display_id,
                x,
                y,
                button: parse_mouse_button(v),
                pressed: kind.ends_with("Down"),
                click_count: opt_i64(v, "clickCount", 1).clamp(0, 3) as u8,
            })
        }
        "wheel" | "scroll" => {
            let (x, y) = xy(v)?;
            let milli = |float_key: &str, milli_key: &str| -> i32 {
                if let Some(m) = v.get(milli_key).and_then(|n| n.as_i64()) {
                    return m.clamp(-100_000, 100_000) as i32;
                }
                // deltaX/deltaY 为行数(浮点),转千分之一行。
                (opt_f64(v, float_key).unwrap_or(0.0) * 1000.0)
                    .round()
                    .clamp(-100_000.0, 100_000.0) as i32
            };
            Ok(InputEvent::Wheel {
                display_id,
                x,
                y,
                delta_x_milli: milli("deltaX", "deltaXMilli"),
                delta_y_milli: milli("deltaY", "deltaYMilli"),
            })
        }
        "keyDown" | "keyUp" | "key" => {
            let pressed = kind != "keyUp"
                && !matches!(v.get("pressed"), Some(Value::Bool(false)));
            let code = v
                .get("code")
                .or_else(|| v.get("hidCode"))
                .and_then(|n| n.as_i64())
                .filter(|c| *c > 0)
                .map(|c| c as u32)
                .or_else(|| {
                    v.get("key")
                        .and_then(|k| k.as_i64())
                        .and_then(qt_key_to_hid)
                })
                .or_else(|| {
                    v.get("key")
                        .and_then(|k| k.as_str())
                        .and_then(key_name_to_hid)
                });
            match code {
                Some(code) => Ok(InputEvent::Key {
                    code,
                    pressed,
                    modifiers: parse_modifiers(v),
                }),
                None => {
                    // 未映射键但有上屏文本:走 TextInput(IME 口径)。
                    let text = opt_str(v, "text").filter(|t| !t.is_empty());
                    match (pressed, text) {
                        (true, Some(text)) => Ok(InputEvent::TextInput {
                            text: text.to_string(),
                        }),
                        _ => Err(Error::Arg("unmapped key event")),
                    }
                }
            }
        }
        "textInput" | "text" => Ok(InputEvent::TextInput {
            text: req_str(v, "text")?.to_string(),
        }),
        "clipboard" => {
            let format = match opt_str(v, "format").unwrap_or("text") {
                "html" => remote::ClipboardFormat::Html,
                "png" => remote::ClipboardFormat::Png,
                _ => remote::ClipboardFormat::Text,
            };
            let data = if let Some(text) = opt_str(v, "text") {
                text.as_bytes().to_vec()
            } else {
                req_b64(v, "dataBase64")?
            };
            Ok(InputEvent::Clipboard { format, data })
        }
        "annotation" => {
            let (x, y) = xy(v)?;
            let kind = match opt_str(v, "annotationKind").unwrap_or("pointer") {
                "drawStart" => remote::AnnotationKind::DrawStart,
                "drawPoint" => remote::AnnotationKind::DrawPoint,
                "drawEnd" => remote::AnnotationKind::DrawEnd,
                "clear" => remote::AnnotationKind::Clear,
                _ => remote::AnnotationKind::Pointer,
            };
            Ok(InputEvent::Annotation {
                kind,
                display_id,
                x,
                y,
                color_rgba: opt_i64(v, "colorRgba", 0xff00_00ff_i64) as u32,
            })
        }
        _ => Err(Error::Arg("unknown remote input event kind")),
    }
}

fn remote_state_json(engine: &Engine, remote: &RemoteFacade) -> Value {
    let host_session = remote.host.session_info();
    let ctrl_session = remote.controller.session_info();
    obj(vec![
        ("state", sv(remote.state_str())),
        (
            "role",
            sv(if host_session.is_some() || remote.host.pending_request().is_some() {
                "host"
            } else if ctrl_session.is_some() || remote.controller.is_waiting() {
                "controller"
            } else {
                "idle"
            }),
        ),
        (
            "peerId",
            remote
                .host_peer_id
                .as_ref()
                .or(remote.controller_peer_id.as_ref())
                .map(|id| sv(id))
                .unwrap_or(Value::Null),
        ),
        (
            "sessionId",
            host_session
                .as_ref()
                .or(ctrl_session.as_ref())
                .map(|s| uv(s.session_id))
                .unwrap_or(Value::Null),
        ),
        ("capability", sv(capability_str(remote.platform_capability))),
        ("displays", displays_json(&remote.displays)),
        (
            "pendingRequest",
            match remote.host.pending_request() {
                Some(p) => obj(vec![
                    ("requestId", uv(p.request.request_id)),
                    ("peerName", sv(&p.request.controller_name)),
                    ("safetyCode", sv(&p.safety_code)),
                    ("shortFingerprint", sv(&p.short_fingerprint)),
                    ("deadlineMs", iv(p.deadline_ms)),
                ]),
                None => Value::Null,
            },
        ),
        (
            "hostSession",
            host_session
                .as_ref()
                .map(|s| session_json(s, remote.host_peer_id.as_deref()))
                .unwrap_or(Value::Null),
        ),
        (
            "controllerSession",
            ctrl_session
                .as_ref()
                .map(|s| session_json(s, remote.controller_peer_id.as_deref()))
                .unwrap_or(Value::Null),
        ),
        ("public", public_state_json(engine, remote)),
        ("queuedSignals", iv(remote.outbox.len() as i64)),
        // 出站队列已全部交给中转传输(sans-IO 帧/transport
        // 真节点 WS)为 true;仍有排队(中转未连)为 false。
        // state 查询不冲刷,冲刷在 remote.*/tick/pollEvents。
        ("transportRouted", bv(remote.outbox.is_empty())),
    ])
}

/// remote 方法 outcome:事件 + 状态 + 待发信号/帧 + 路由标注。
fn remote_outcome(
    engine: &Engine,
    remote: &mut RemoteFacade,
    events: Vec<Value>,
    extra: Vec<(&str, Value)>,
) -> Value {
    let frames = flush_outbox_locked(engine, remote);
    // signals 只报本次新生成的;transportRouted=true 时帧已
    // 经 rendezvous 发出,壳不得再手动投递 signals。
    let signals: Vec<Value> = remote
        .report_signals
        .drain(..)
        .map(|(to, payload)| obj(vec![("to", sv(&to)), ("payload", payload)]))
        .collect();
    let mut pairs = vec![
        ("ok", bv(true)),
        ("state", sv(remote.state_str())),
        ("queuedSignals", iv(remote.outbox.len() as i64)),
        // 两模式同义:队列已全部交给中转传输为 true
        // (transport 直写 WS,sans-IO 帧在 frames 里)。
        ("transportRouted", bv(remote.outbox.is_empty())),
        ("signals", Value::Array(signals)),
        ("frames", frames_json(&frames)),
    ];
    pairs.extend(extra);
    outcome(Value::Array(Vec::new()), Value::Array(events), pairs)
}

fn dispatch_remote(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    let now = now_of(v);
    match name {
        "state" => {
            let remote = lock(&engine.remote);
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(Vec::new()),
                vec![("remote", remote_state_json(engine, &remote))],
            ))
        }
        "configure" => {
            let mut remote = lock(&engine.remote);
            if let Some(c) = opt_str(v, "capability").and_then(parse_capability) {
                remote.platform_capability = c;
            }
            if let Some(d) = v.get("displays") {
                remote.displays = parse_displays(d)?;
            }
            let mut cfg = HostConfig::new(
                &engine.identity.fingerprint,
                &engine.identity.device_name,
                remote.platform_capability,
            );
            cfg.displays = remote.displays.clone();
            cfg.allowed_permissions = parse_permissions(
                v.get("allowedPermissions").or_else(|| v.get("permissions")),
            )
            .1;
            remote.host.update_config(cfg.clone())?;
            remote.public_host.update_host_config(cfg)?;
            Ok(remote_outcome(engine, &mut remote, Vec::new(), Vec::new()))
        }
        "request" => {
            let peer_id = req_str(v, "peerId")?.to_string();
            let (fingerprint, _peer_name) = resolve_peer(engine, &peer_id)?;
            let (input, perms) = parse_permissions(v.get("permissions"));
            let capability = opt_str(v, "capability")
                .and_then(parse_capability)
                .unwrap_or(if input {
                    Capability::FullControl
                } else {
                    Capability::ViewOnly
                });
            let mut options = match opt_str(v, "mode") {
                Some("unattended") => RequestOptions::unattended(
                    capability,
                    perms,
                    opt_str(v, "password").unwrap_or(""),
                ),
                _ => RequestOptions::interactive(capability, perms),
            };
            options.reason = opt_str(v, "reason").unwrap_or("").to_string();
            let mut remote = lock(&engine.remote);
            if remote
                .public_controller
                .as_ref()
                .map(|c| c.is_active() || c.is_waiting())
                .unwrap_or(false)
            {
                return Err(Error::Arg("public remote controller busy"));
            }
            let out = remote.controller.request(&fingerprint, options, now)?;
            remote.controller_peer_id = Some(peer_id.clone());
            let events: Vec<Value> = out
                .events
                .iter()
                .map(|e| controller_event_json(engine, &remote, e))
                .collect();
            remote.queue_messages(&peer_id, &out.send);
            Ok(remote_outcome(
                engine,
                &mut remote,
                events,
                vec![("peerId", sv(&peer_id))],
            ))
        }
        "respond" => {
            let accept = match v.get("accept") {
                Some(Value::Bool(b)) => *b,
                _ => return Err(arg_err()),
            };
            let peer_id = opt_str(v, "peerId").map(|s| s.to_string());
            let mut remote = lock(&engine.remote);
            remote.refresh_paired(&engine_store(engine));
            let pending = remote
                .host
                .pending_request()
                .ok_or(Error::Arg("no pending remote request"))?;
            if let Some(peer_id) = &peer_id {
                let pending_peer =
                    peer_id_of_fingerprint(engine, &pending.request.controller_fingerprint);
                if pending_peer.as_deref() != Some(peer_id.as_str())
                    && remote.host_peer_id.as_deref() != Some(peer_id.as_str())
                {
                    return Err(Error::Arg("remote respond peerId mismatch"));
                }
            }
            let to_peer = remote
                .host_peer_id
                .clone()
                .or_else(|| {
                    peer_id_of_fingerprint(engine, &pending.request.controller_fingerprint)
                })
                .ok_or(Error::Arg("pending request peer unknown"))?;
            let out = if accept {
                // 按壳 permissions 收紧授予:input=false 降
                // ViewOnly,剪贴板/文件按开关;accept 时复核。
                let (input, perms) = parse_permissions(v.get("permissions"));
                let cap = if input {
                    remote.platform_capability
                } else {
                    Capability::ViewOnly
                };
                let mut cfg = HostConfig::new(
                    &engine.identity.fingerprint,
                    &engine.identity.device_name,
                    cap,
                );
                cfg.displays = remote.displays.clone();
                cfg.allowed_permissions = perms;
                remote.host.update_config(cfg)?;
                remote.host.accept(now)?
            } else {
                remote.host.reject(now)?
            };
            if !accept {
                remote.host_peer_id = None;
            }
            let events: Vec<Value> = out
                .events
                .iter()
                .map(|e| host_event_json(engine, &remote, e))
                .collect();
            remote.queue_messages(&to_peer, &out.send);
            Ok(remote_outcome(
                engine,
                &mut remote,
                events,
                vec![("peerId", sv(&to_peer)), ("accepted", bv(accept))],
            ))
        }
        "end" => {
            let peer_id = opt_str(v, "peerId").map(|s| s.to_string());
            let mut remote = lock(&engine.remote);
            let mut events = Vec::new();
            let mut ended = false;
            // 主控侧:等待中取消申请,会话中断开。
            if (remote.controller.is_active() || remote.controller.is_waiting())
                && peer_id
                    .as_ref()
                    .map(|id| remote.controller_peer_id.as_deref() == Some(id.as_str()))
                    .unwrap_or(true)
            {
                let out = remote.controller.end(now);
                if let Some(to) = remote.controller_peer_id.clone() {
                    remote.queue_messages(&to, &out.send);
                }
                for e in &out.events {
                    events.push(controller_event_json(engine, &remote, e));
                }
                remote.controller_peer_id = None;
                ended = true;
            }
            // 被控侧:会话一键断开;待授权时 end 等价拒绝。
            if remote.host.session_info().is_some()
                && peer_id
                    .as_ref()
                    .map(|id| remote.host_peer_id.as_deref() == Some(id.as_str()))
                    .unwrap_or(true)
            {
                let out = remote.host.end_session(now);
                if let Some(to) = remote.host_peer_id.clone() {
                    remote.queue_messages(&to, &out.send);
                }
                for e in &out.events {
                    events.push(host_event_json(engine, &remote, e));
                }
                remote.host_peer_id = None;
                ended = true;
            } else if remote.host.pending_request().is_some() {
                let out = remote.host.reject(now)?;
                if let Some(to) = remote.host_peer_id.clone() {
                    remote.queue_messages(&to, &out.send);
                }
                for e in &out.events {
                    events.push(host_event_json(engine, &remote, e));
                }
                remote.host_peer_id = None;
                ended = true;
            }
            Ok(remote_outcome(
                engine,
                &mut remote,
                events,
                vec![("ended", bv(ended))],
            ))
        }
        "sendInput" => {
            let peer_id = opt_str(v, "peerId").map(|s| s.to_string());
            let event_value = v.get("event").ok_or_else(arg_err)?;
            let event = parse_input_event(event_value)?;
            let mut remote = lock(&engine.remote);
            if let Some(peer_id) = &peer_id {
                if remote.controller_peer_id.as_deref() != Some(peer_id.as_str()) {
                    return Err(Error::Arg(
                        "remote sendInput peerId is not the active session peer",
                    ));
                }
            }
            // 未授权(无 Active 会话/ViewOnly/权限未授予)由
            // 状态机报错,零字节上线。
            let out = remote.controller.send_input(event, now)?;
            let sent = out.send.len();
            if let Some(to) = remote.controller_peer_id.clone() {
                remote.queue_messages(&to, &out.send);
            }
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("sent", iv(sent as i64))],
            ))
        }
        "flushInput" => {
            let mut remote = lock(&engine.remote);
            let out = remote.controller.flush_input(now);
            let sent = out.send.len();
            if let Some(to) = remote.controller_peer_id.clone() {
                remote.queue_messages(&to, &out.send);
            }
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("sent", iv(sent as i64))],
            ))
        }
        "handleSignal" => {
            let from = req_str(v, "from")?;
            let payload = v.get("payload").ok_or_else(arg_err)?;
            if !is_remote_signal(payload) {
                return Err(Error::Arg("not a remote signal payload"));
            }
            let events = handle_remote_signal(engine, from, payload, now);
            let mut remote = lock(&engine.remote);
            Ok(remote_outcome(engine, &mut remote, events, Vec::new()))
        }
        "tick" | "pollEvents" => {
            let events = remote_tick(engine, now);
            let mut remote = lock(&engine.remote);
            Ok(remote_outcome(engine, &mut remote, events, Vec::new()))
        }
        // ------------------------------------------------ 公网远控
        // remote.public* :9 位 ID + 一次性验证码,未配对
        // 临时协助(remote_public)。被控 publicEnable 发码
        // 并注册别名(transport 真节点第二连接;sans-IO
        // 返回 aliasFrames/aliasActions 由壳驱动第二条 WS,
        // 入帧喂 publicHandleFrame);主控 publicRequest
        // 拨 ID+码,publicSendInput 键鼠,publicEnd 断开;
        // 被控 publicRespond 弹窗确认。事件 module=remote
        // 且 public=true。
        "publicInfo" | "publicState" => {
            let remote = lock(&engine.remote);
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(Vec::new()),
                vec![("public", public_state_json(engine, &remote))],
            ))
        }
        "publicEnable" => {
            let require_click = !matches!(
                v.get("requireClickConfirm"),
                Some(Value::Bool(false))
            );
            let url = opt_str(v, "url")
                .unwrap_or(remote_public::PUBLIC_RELAY_URL)
                .to_string();
            let mut remote = lock(&engine.remote);
            remote.public_host.set_require_click_confirm(require_click);
            // 与已配对 host 同步能力/显示器/权限上限。
            let mut cfg = HostConfig::new(
                &engine.identity.fingerprint,
                &engine.identity.device_name,
                remote.platform_capability,
            );
            cfg.displays = remote.displays.clone();
            cfg.allowed_permissions = parse_permissions(
                v.get("allowedPermissions").or_else(|| v.get("permissions")),
            )
            .1;
            remote.public_host.update_host_config(cfg)?;
            let (code, expires) = remote.public_host.issue_code(now)?;
            let mut extra = vec![
                ("publicId", sv(&remote.public_host.public_id().display())),
                (
                    "publicIdWire",
                    sv(&remote.public_host.public_id().wire()),
                ),
                ("code", sv(&code)),
                ("codeExpiresMs", iv(expires)),
                ("requireClickConfirm", bv(require_click)),
                ("relayUrl", sv(&url)),
            ];
            if let Some(live) = &engine.live {
                let root_certs = opt_str(v, "rootCertsPem").map(|s| s.to_string());
                live.node.start_public_alias(&url, root_certs)?;
                extra.push(("aliasConnected", bv(live.node.public_alias_connected())));
            } else {
                if remote.public_alias.is_none() {
                    let alias = remote_public::alias_identity(&engine.identity)?;
                    remote.public_alias = Some(RendezvousClient::new(
                        alias,
                        RendezvousConfig::default(),
                    )?);
                }
                let out = remote
                    .public_alias
                    .as_mut()
                    .expect("alias client present")
                    .start(now);
                extra.push(("aliasFrames", frames_json(&out.frames)));
                extra.push(("aliasActions", actions_json(&out.actions)));
                extra.push((
                    "aliasGeneration",
                    uv(remote
                        .public_alias
                        .as_ref()
                        .map(|a| a.generation())
                        .unwrap_or(0)),
                ));
            }
            extra.push(("public", public_state_json(engine, &remote)));
            Ok(remote_outcome(engine, &mut remote, Vec::new(), extra))
        }
        "publicDisable" => {
            let mut remote = lock(&engine.remote);
            let end_out = remote.public_host.end(now);
            remote.queue_public(&end_out, SignalChannel::PublicAlias);
            remote.public_host.revoke_code();
            let events: Vec<Value> = end_out
                .events
                .iter()
                .map(|e| public_event_json(engine, &remote, e))
                .collect();
            let mut extra = Vec::new();
            if let Some(live) = &engine.live {
                // 先冲刷 End 再停别名(队列里别名信号靠
                // remote_outcome 冲刷,停连接后发不出)。
                let frames = flush_outbox_locked(engine, &mut remote);
                drop(frames);
                live.node.stop_public_alias();
            } else if remote.public_alias.is_some() {
                // 先冲刷 End 帧(须回壳写 WS)再停别名状态机。
                let mut frames = flush_outbox_locked(engine, &mut remote);
                let out = remote
                    .public_alias
                    .as_mut()
                    .expect("alias present")
                    .stop();
                frames.extend(out.frames);
                extra.push(("aliasFrames", frames_json(&frames)));
                extra.push(("aliasActions", actions_json(&out.actions)));
            }
            extra.push(("public", public_state_json(engine, &remote)));
            Ok(remote_outcome(engine, &mut remote, events, extra))
        }
        "publicIssueCode" => {
            let mut remote = lock(&engine.remote);
            let (code, expires) = remote.public_host.issue_code(now)?;
            let public = public_state_json(engine, &remote);
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![
                    ("code", sv(&code)),
                    ("codeExpiresMs", iv(expires)),
                    ("public", public),
                ],
            ))
        }
        "publicSetClickConfirm" => {
            let require = match v.get("requireClickConfirm") {
                Some(Value::Bool(b)) => *b,
                _ => return Err(arg_err()),
            };
            let mut remote = lock(&engine.remote);
            remote.public_host.set_require_click_confirm(require);
            let public = public_state_json(engine, &remote);
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("public", public)],
            ))
        }
        "publicResolve" => {
            // 订阅 9 位 ID 查在线(presence 事件异步回报;
            // 已知在线快照同步返回)。
            let target = DeviceId::parse(req_str(v, "deviceId")?)?;
            let wire = target.wire();
            let mut extra = vec![
                ("publicId", sv(&target.display())),
                ("publicIdWire", sv(&wire)),
            ];
            if let Some(live) = &engine.live {
                match live.node.subscribe_ids(std::slice::from_ref(&wire)) {
                    Ok(()) => extra.push(("subscribed", bv(true))),
                    Err(e) => {
                        extra.push(("subscribed", bv(false)));
                        extra.push(("message", sv(&format!("{e}"))));
                    }
                }
                extra.push(("online", Value::Null));
            } else {
                let out = lock(&engine.rendezvous).subscribe_ids(std::slice::from_ref(&wire));
                let online = lock(&engine.rendezvous)
                    .online_peers()
                    .iter()
                    .any(|p| p.id == wire);
                extra.push(("subscribed", bv(!out.frames.is_empty())));
                extra.push(("online", bv(online)));
                extra.push(("subscribeFrames", frames_json(&out.frames)));
            }
            let mut remote = lock(&engine.remote);
            Ok(remote_outcome(engine, &mut remote, Vec::new(), extra))
        }
        "publicRequest" => {
            let target = DeviceId::parse(req_str(v, "deviceId")?)?;
            let code = req_str(v, "code")?.to_string();
            let (input, perms) = parse_permissions(v.get("permissions"));
            let capability = opt_str(v, "capability")
                .and_then(parse_capability)
                .unwrap_or(if input {
                    Capability::FullControl
                } else {
                    Capability::ViewOnly
                });
            let mut options = RequestOptions::interactive(capability, perms);
            options.reason = opt_str(v, "reason").unwrap_or("").to_string();
            let mut remote = lock(&engine.remote);
            if remote.controller.is_active() || remote.controller.is_waiting() {
                return Err(Error::Arg("paired remote controller busy"));
            }
            if remote
                .public_controller
                .as_ref()
                .map(|c| c.is_active() || c.is_waiting())
                .unwrap_or(false)
            {
                return Err(Error::Arg("public remote controller busy"));
            }
            // 先订阅目标 ID(在线解析 + presence),再发 hello。
            let wire = target.wire();
            let mut subscribe_frames = Vec::new();
            if let Some(live) = &engine.live {
                let _ = live.node.subscribe_ids(std::slice::from_ref(&wire));
            } else {
                let out = lock(&engine.rendezvous).subscribe_ids(std::slice::from_ref(&wire));
                subscribe_frames = out.frames;
            }
            let (ctrl, dial_out) = PublicController::dial(
                engine.identity.clone(),
                target,
                &code,
                options,
                now,
            )?;
            remote.public_controller = Some(ctrl);
            remote.queue_public(&dial_out, SignalChannel::PublicMain);
            let mut extra = vec![
                ("publicId", sv(&target.display())),
                ("publicIdWire", sv(&wire)),
            ];
            if !subscribe_frames.is_empty() {
                extra.push(("subscribeFrames", frames_json(&subscribe_frames)));
            }
            extra.push(("public", public_state_json(engine, &remote)));
            Ok(remote_outcome(engine, &mut remote, Vec::new(), extra))
        }
        "publicRespond" => {
            let accept = match v.get("accept") {
                Some(Value::Bool(b)) => *b,
                _ => return Err(arg_err()),
            };
            let mut remote = lock(&engine.remote);
            if accept {
                let (input, perms) = parse_permissions(v.get("permissions"));
                let cap = if input {
                    remote.platform_capability
                } else {
                    Capability::ViewOnly
                };
                let mut cfg = HostConfig::new(
                    &engine.identity.fingerprint,
                    &engine.identity.device_name,
                    cap,
                );
                cfg.displays = remote.displays.clone();
                cfg.allowed_permissions = perms;
                remote.public_host.update_host_config(cfg)?;
            }
            let out = remote.public_host.respond(accept, now)?;
            remote.queue_public(&out, SignalChannel::PublicAlias);
            let events: Vec<Value> = out
                .events
                .iter()
                .map(|e| public_event_json(engine, &remote, e))
                .collect();
            let public = public_state_json(engine, &remote);
            Ok(remote_outcome(
                engine,
                &mut remote,
                events,
                vec![("accepted", bv(accept)), ("public", public)],
            ))
        }
        "publicSendInput" => {
            let event_value = v.get("event").ok_or_else(arg_err)?;
            let event = parse_input_event(event_value)?;
            let mut remote = lock(&engine.remote);
            let ctrl = remote
                .public_controller
                .as_mut()
                .ok_or(Error::Arg("no public remote controller"))?;
            let out = ctrl.send_input(event, now)?;
            let sent = out.send.len();
            remote.queue_public(&out, SignalChannel::PublicMain);
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("sent", iv(sent as i64))],
            ))
        }
        "publicFlushInput" => {
            let mut remote = lock(&engine.remote);
            let out = match remote.public_controller.as_mut() {
                Some(ctrl) => ctrl.flush_input(now),
                None => PublicOutcome::default(),
            };
            let sent = out.send.len();
            remote.queue_public(&out, SignalChannel::PublicMain);
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("sent", iv(sent as i64))],
            ))
        }
        "publicEnd" => {
            let mut remote = lock(&engine.remote);
            let mut events = Vec::new();
            if let Some(ctrl) = remote.public_controller.as_mut() {
                let out = ctrl.end(now);
                remote.queue_public(&out, SignalChannel::PublicMain);
                events.extend(
                    out.events
                        .iter()
                        .map(|e| public_event_json(engine, &remote, e)),
                );
            }
            let host_out = remote.public_host.end(now);
            remote.queue_public(&host_out, SignalChannel::PublicAlias);
            events.extend(
                host_out
                    .events
                    .iter()
                    .map(|e| public_event_json(engine, &remote, e)),
            );
            let public = public_state_json(engine, &remote);
            Ok(remote_outcome(
                engine,
                &mut remote,
                events,
                vec![("public", public)],
            ))
        }
        "publicAudit" => {
            let remote = lock(&engine.remote);
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(Vec::new()),
                vec![("audit", public_audit_json(&remote))],
            ))
        }
        "publicHandleSignal" => {
            let from = req_str(v, "from")?.to_string();
            let payload = v.get("payload").ok_or_else(arg_err)?.clone();
            if !remote_public::is_public_signal(&payload) {
                return Err(Error::Arg("not a public remote signal payload"));
            }
            let events = handle_public_signal(engine, &from, &payload, now);
            let mut remote = lock(&engine.remote);
            Ok(remote_outcome(engine, &mut remote, events, Vec::new()))
        }
        "publicHandleFrame" | "publicHandleClosed" | "publicTick" => {
            // sans-IO 别名连接驱动(transport 模式别名在
            // 真节点内,事件经 pollEvents 到达,此处报错
            // 防壳误驱动两条连接)。
            if engine.live.is_some() {
                return Err(Error::Arg(
                    "public alias is driven by transport node; use engine.pollEvents",
                ));
            }
            let rand = rand_of(v);
            let mut remote = lock(&engine.remote);
            let alias_out = {
                let alias = remote
                    .public_alias
                    .as_mut()
                    .ok_or(Error::Arg("public alias not started (publicEnable first)"))?;
                match name {
                    "publicHandleFrame" => {
                        let generation = req_i64(v, "generation")?.max(0) as u64;
                        let frame = if let Some(text) = opt_str(v, "frameText") {
                            text.as_bytes().to_vec()
                        } else {
                            req_b64(v, "frameBase64")?
                        };
                        alias.handle_frame(generation, &frame, now, rand)
                    }
                    "publicHandleClosed" => {
                        let generation = req_i64(v, "generation")?.max(0) as u64;
                        alias.handle_closed(generation, now, rand)
                    }
                    _ => alias.tick(now, rand),
                }
            };
            let mut events = Vec::new();
            // 别名入站公网信令拦截喂被控状态机;其余事件
            // (connected/serverError 等)以 publicRendezvous
            // 形态上报。
            let mut pending_signals = Vec::new();
            for e in &alias_out.events {
                if let rendezvous::Event::Signal { from, payload } = e {
                    if remote_public::is_public_signal(payload) {
                        pending_signals.push((from.clone(), payload.clone()));
                        continue;
                    }
                }
                events.push(remote_event(vec![
                    ("type", sv("publicRendezvous")),
                    ("event", rendezvous_event_json(e)),
                ]));
            }
            let paired_busy = remote.host.pending_request().is_some()
                || remote.host.session_info().is_some();
            remote.public_host.set_external_busy(paired_busy);
            for (from, payload) in pending_signals {
                let out = remote.public_host.on_signal(&from, &payload, now);
                remote.queue_public(&out, SignalChannel::PublicAlias);
                events.extend(
                    out.events
                        .iter()
                        .map(|e| public_event_json(engine, &remote, e)),
                );
            }
            if name == "publicTick" {
                let host_out = remote.public_host.tick(now);
                remote.queue_public(&host_out, SignalChannel::PublicAlias);
                events.extend(
                    host_out
                        .events
                        .iter()
                        .map(|e| public_event_json(engine, &remote, e)),
                );
                if let Some(ctrl) = remote.public_controller.as_mut() {
                    let ctrl_out = ctrl.tick(now);
                    remote.queue_public(&ctrl_out, SignalChannel::PublicMain);
                    events.extend(
                        ctrl_out
                            .events
                            .iter()
                            .map(|e| public_event_json(engine, &remote, e)),
                    );
                }
            }
            let extra = vec![
                ("aliasFrames", frames_json(&alias_out.frames)),
                ("aliasActions", actions_json(&alias_out.actions)),
                (
                    "aliasConnected",
                    bv(remote
                        .public_alias
                        .as_ref()
                        .map(|a| a.is_connected())
                        .unwrap_or(false)),
                ),
                ("public", public_state_json(engine, &remote)),
            ];
            Ok(remote_outcome(engine, &mut remote, events, extra))
        }
        _ => Err(Error::Arg("unknown remote method")),
    }
}

// ------------------------------------------------------------ rendezvous

fn frames_json(frames: &[Vec<u8>]) -> Value {
    Value::Array(
        frames
            .iter()
            .map(|frame| {
                obj(vec![
                    ("frameBase64", sv(&base64_encode(frame))),
                    (
                        "frameText",
                        match std::str::from_utf8(frame) {
                            Ok(text) => sv(text),
                            Err(_) => Value::Null,
                        },
                    ),
                ])
            })
            .collect(),
    )
}

fn actions_json(actions: &[rendezvous::Action]) -> Value {
    Value::Array(
        actions
            .iter()
            .map(|action| match action {
                rendezvous::Action::Connect { generation } => obj(vec![
                    ("type", sv("connect")),
                    ("generation", uv(*generation)),
                ]),
                rendezvous::Action::Close { generation } => {
                    obj(vec![("type", sv("close")), ("generation", uv(*generation))])
                }
                rendezvous::Action::ScheduleReconnect {
                    after_ms,
                    generation,
                } => obj(vec![
                    ("type", sv("scheduleReconnect")),
                    ("afterMs", uv(*after_ms)),
                    ("generation", uv(*generation)),
                ]),
            })
            .collect(),
    )
}

fn peer_online_json(peer: &rendezvous::PeerOnline) -> Value {
    obj(vec![
        ("id", sv(&peer.id)),
        ("endpoint", opt_sv(&peer.endpoint)),
    ])
}

fn rendezvous_event_json(event: &rendezvous::Event) -> Value {
    match event {
        rendezvous::Event::Connected { server_time_ms } => obj(vec![
            ("type", sv("connected")),
            (
                "serverTimeMs",
                match server_time_ms {
                    Some(t) => iv(*t),
                    None => Value::Null,
                },
            ),
        ]),
        rendezvous::Event::Disconnected => obj(vec![("type", sv("disconnected"))]),
        rendezvous::Event::PeerOnline(peer) => obj(vec![
            ("type", sv("peerOnline")),
            ("peer", peer_online_json(peer)),
        ]),
        rendezvous::Event::PeerOffline(id) => {
            obj(vec![("type", sv("peerOffline")), ("id", sv(id))])
        }
        rendezvous::Event::Signal { from, payload } => obj(vec![
            ("type", sv("signal")),
            ("from", sv(from)),
            ("payload", payload.clone()),
        ]),
        rendezvous::Event::PairAnswer { from, blob } => obj(vec![
            ("type", sv("pairAnswer")),
            ("from", sv(from)),
            ("blob", sv(blob)),
        ]),
        rendezvous::Event::Mail {
            id,
            from,
            envelope_bytes,
        } => obj(vec![
            ("type", sv("mail")),
            ("id", uv(*id)),
            ("from", sv(from)),
            ("envelopeBase64", sv(&base64_encode(envelope_bytes))),
        ]),
        rendezvous::Event::ServerError(message) => {
            obj(vec![("type", sv("serverError")), ("message", sv(message))])
        }
        rendezvous::Event::Error(message) => {
            obj(vec![("type", sv("error")), ("message", sv(message))])
        }
        rendezvous::Event::FrameDropped(reason) => {
            obj(vec![("type", sv("frameDropped")), ("reason", sv(reason))])
        }
    }
}

/// 胶水:中转连接状态同步 sync 的邮箱可达判定。
fn apply_rendezvous_events(engine: &Engine, events: &[rendezvous::Event]) {
    for event in events {
        match event {
            rendezvous::Event::Connected { .. } => engine.sync.set_rendezvous_connected(true),
            rendezvous::Event::Disconnected => engine.sync.set_rendezvous_connected(false),
            _ => {}
        }
    }
}

fn rendezvous_outcome_json(engine: &Engine, out: &rendezvous::Outcome) -> Value {
    apply_rendezvous_events(engine, &out.events);
    // kind=remote 的 signal 拦截喂远控状态机(授权弹窗事件
    // module=remote),回应信号经 rendezvous 真路由发出,
    // 帧并入 outcome.frames;其余 signal 原样上报给壳。
    let mut events: Vec<Value> = Vec::new();
    let mut frames = out.frames.clone();
    for e in &out.events {
        if let rendezvous::Event::Signal { from, payload } = e {
            if is_remote_signal(payload) {
                events.extend(handle_remote_signal(engine, from, payload, now_ms()));
                continue;
            }
            if remote_public::is_public_signal(payload) {
                events.extend(handle_public_signal(engine, from, payload, now_ms()));
                continue;
            }
        }
        events.push(rendezvous_event_json(e));
    }
    frames.extend(flush_remote_outbox(engine));
    let signals = take_remote_report_signals(engine);
    outcome(
        Value::Array(Vec::new()),
        Value::Array(events),
        vec![
            ("frames", frames_json(&frames)),
            ("actions", actions_json(&out.actions)),
            ("signals", Value::Array(signals)),
        ],
    )
}

fn candidates_of(v: &Value) -> Vec<IceCandidate> {
    match v.get("candidates").and_then(|x| x.as_array()) {
        Some(items) => items.iter().map(IceCandidate::from_value).collect(),
        None => Vec::new(),
    }
}

fn dispatch_rendezvous(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    let now = now_of(v);
    let rand = rand_of(v);
    match name {
        "state" => {
            let client = lock(&engine.rendezvous);
            Ok(empty_outcome(vec![
                (
                    "phase",
                    sv(match client.phase() {
                        rendezvous::Phase::Idle => "idle",
                        rendezvous::Phase::AwaitingChallenge => "awaitingChallenge",
                        rendezvous::Phase::Authenticating => "authenticating",
                        rendezvous::Phase::Up => "up",
                        rendezvous::Phase::Backoff => "backoff",
                        rendezvous::Phase::Stopped => "stopped",
                    }),
                ),
                ("generation", uv(client.generation())),
                ("connected", bv(client.is_connected())),
                (
                    "onlinePeers",
                    Value::Array(client.online_peers().iter().map(peer_online_json).collect()),
                ),
                ("backoffMs", uv(client.backoff_ms())),
                (
                    "nextDeadlineMs",
                    match client.next_deadline_ms() {
                        Some(t) => iv(t),
                        None => Value::Null,
                    },
                ),
            ]))
        }
        "setPeers" => {
            let arr = v
                .get("peers")
                .and_then(|x| x.as_array())
                .ok_or_else(arg_err)?;
            let mut peers = Vec::new();
            for item in arr {
                peers.push((
                    req_str(item, "deviceId")?.to_string(),
                    req_str(item, "token")?.to_string(),
                ));
            }
            lock(&engine.rendezvous).set_peers(peers);
            Ok(empty_outcome(vec![]))
        }
        "syncPeersFromStore" => {
            let peers = peer_tokens(&engine.store)?;
            let count = peers.len();
            lock(&engine.rendezvous).set_peers(peers);
            Ok(empty_outcome(vec![("peerCount", uv(count as u64))]))
        }
        "upsertPeer" => {
            lock(&engine.rendezvous).upsert_peer(
                req_str(v, "deviceId")?.to_string(),
                req_str(v, "token")?.to_string(),
            );
            Ok(empty_outcome(vec![]))
        }
        "removePeer" => {
            lock(&engine.rendezvous).remove_peer(req_str(v, "deviceId")?);
            Ok(empty_outcome(vec![]))
        }
        "setFallbackToken" => {
            lock(&engine.rendezvous).set_fallback_token(opt_str(v, "token").map(|s| s.to_string()));
            Ok(empty_outcome(vec![]))
        }
        "setEndpoint" => {
            lock(&engine.rendezvous).set_endpoint(opt_str(v, "endpoint").map(|s| s.to_string()))?;
            Ok(empty_outcome(vec![]))
        }
        "start" => {
            let out = lock(&engine.rendezvous).start(now);
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "stop" => {
            let out = lock(&engine.rendezvous).stop();
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "handleClosed" => {
            let generation = req_i64(v, "generation")?.max(0) as u64;
            let out = lock(&engine.rendezvous).handle_closed(generation, now, rand);
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "tick" => {
            let out = lock(&engine.rendezvous).tick(now, rand);
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "handleFrame" => {
            let generation = req_i64(v, "generation")?.max(0) as u64;
            let frame = if let Some(text) = opt_str(v, "frameText") {
                text.as_bytes().to_vec()
            } else {
                req_b64(v, "frameBase64")?
            };
            let out = lock(&engine.rendezvous).handle_frame(generation, &frame, now, rand);
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "subscribePeers" => {
            let out = lock(&engine.rendezvous).subscribe_peers();
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "subscribeIds" => {
            let ids = str_array(v, "ids")?;
            let out = lock(&engine.rendezvous).subscribe_ids(&ids);
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "sendSignal" => {
            let payload = v
                .get("payload")
                .filter(|p| p.is_object())
                .ok_or_else(arg_err)?;
            let out = lock(&engine.rendezvous).send_signal(req_str(v, "to")?, payload)?;
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "sendOffer" => {
            let out = lock(&engine.rendezvous).send_offer(
                req_str(v, "to")?,
                req_str(v, "sdp")?,
                &candidates_of(v),
            )?;
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "sendAnswer" => {
            let out = lock(&engine.rendezvous).send_answer(
                req_str(v, "to")?,
                req_str(v, "sdp")?,
                &candidates_of(v),
            )?;
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "sendIce" => {
            let out = lock(&engine.rendezvous).send_ice(req_str(v, "to")?, &candidates_of(v))?;
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "sendPairAnswer" => {
            let out = lock(&engine.rendezvous)
                .send_pair_answer(req_str(v, "to")?, req_str(v, "blob")?)?;
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "pushMailbox" => {
            let envelope = req_b64(v, "envelopeBase64")?;
            let out = lock(&engine.rendezvous).push_mailbox(req_str(v, "to")?, &envelope)?;
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "fetchMailbox" => {
            let out = lock(&engine.rendezvous).fetch_mailbox();
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "ackMail" => {
            let arr = v
                .get("ids")
                .and_then(|x| x.as_array())
                .ok_or_else(arg_err)?;
            let ids: Vec<u64> = arr
                .iter()
                .filter_map(|x| x.as_i64())
                .filter(|n| *n > 0)
                .map(|n| n as u64)
                .collect();
            let out = lock(&engine.rendezvous).ack_mail(&ids);
            Ok(rendezvous_outcome_json(engine, &out))
        }
        "registerPushToken" => {
            let out = lock(&engine.rendezvous)
                .register_push_token(req_str(v, "token")?, req_str(v, "platform")?)?;
            Ok(rendezvous_outcome_json(engine, &out))
        }
        _ => Err(Error::Arg("unknown rendezvous method")),
    }
}

#[cfg(test)]
mod remote_facade_tests {
    use super::*;
    use crate::store::Peer;

    fn temp_engine(tag: &str, name: &str) -> Engine {
        let dir = std::env::temp_dir().join(format!(
            "llcore-remote-facade-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        build_engine(&format!(
            r#"{{"dataDir":"{}","deviceName":"{name}"}}"#,
            dir.display()
        ))
        .unwrap()
    }

    fn pair_up(a: &Engine, b: &Engine) {
        let peer_of = |e: &Engine| Peer {
            device_id: e.identity.device_id.clone(),
            device_name: e.identity.device_name.clone(),
            platform: "test".into(),
            cert_fingerprint: e.identity.fingerprint.clone(),
            token: "test-token".into(),
            device_model: String::new(),
            is_self_device: false,
            last_host: None,
            last_port: None,
            paired_at_ms: 0,
            last_seen_ms: None,
            my_applied_seq: 0,
            peer_applied_seq: 0,
            peer_epoch: 0,
            cert_der_base64: String::new(),
        };
        a.store.upsert_peer(&peer_of(b)).unwrap();
        b.store.upsert_peer(&peer_of(a)).unwrap();
    }

    fn call(engine: &Engine, req: &str) -> Value {
        dispatch(engine, req).unwrap_or_else(|e| panic!("call failed {req}: {e}"))
    }

    fn events_of(outcome: &Value) -> Vec<Value> {
        outcome
            .get("events")
            .and_then(|e| e.as_array())
            .unwrap_or(&[])
            .to_vec()
    }

    fn has_type(events: &[Value], ty: &str) -> bool {
        events
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some(ty))
    }

    /// 把 outcome.signals 逐条投递给对端 handleSignal,
    /// 返回对端事件(模拟 rendezvous signal 通道)。
    fn deliver(from: &Engine, to: &Engine, outcome: &Value, now: i64) -> Vec<Value> {
        let signals = outcome
            .get("signals")
            .and_then(|s| s.as_array())
            .unwrap_or(&[])
            .to_vec();
        let mut events = Vec::new();
        for signal in signals {
            let payload = signal.get("payload").unwrap().clone();
            let req = obj(vec![
                ("method", sv("remote.handleSignal")),
                ("from", sv(&from.identity.device_id)),
                ("payload", payload),
                ("nowMs", iv(now)),
            ])
            .to_json();
            let out = call(to, &req);
            events.extend(events_of(&out));
            // 对端回应信号继续投递回发起方(单跳足够覆盖
            // Accept/Reject/End 的回应链)。
            let back = out
                .get("signals")
                .and_then(|s| s.as_array())
                .unwrap_or(&[])
                .to_vec();
            for signal in back {
                let payload = signal.get("payload").unwrap().clone();
                let req = obj(vec![
                    ("method", sv("remote.handleSignal")),
                    ("from", sv(&to.identity.device_id)),
                    ("payload", payload),
                    ("nowMs", iv(now + 1)),
                ])
                .to_json();
                let out = call(from, &req);
                events.extend(events_of(&out));
            }
        }
        events
    }

    #[test]
    fn remote_request_respond_input_end_roundtrip() {
        let a = temp_engine("a", "Alice");
        let b = temp_engine("b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (
            a.identity.device_id.clone(),
            b.identity.device_id.clone(),
        );

        // 未授权:无会话 sendInput 报错;未知对端 request 报错;
        // 无待授权 respond 报错。均不产生信号。
        assert!(dispatch(
            &a,
            &format!(
                r#"{{"method":"remote.sendInput","peerId":"{id_b}","nowMs":100,"event":{{"kind":"pointerDown","x":0.5,"y":0.5,"button":1}}}}"#
            )
        )
        .is_err());
        assert!(dispatch(
            &a,
            r#"{"method":"remote.request","peerId":"no-such-peer","nowMs":100,"permissions":{"view":true,"input":true}}"#
        )
        .is_err());
        assert!(dispatch(
            &b,
            &format!(
                r#"{{"method":"remote.respond","peerId":"{id_a}","accept":true,"nowMs":100}}"#
            )
        )
        .is_err());

        // A 申请协助(Qt 形状),信号排队待 rendezvous 路由。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.request","peerId":"{id_b}","nowMs":1000,"permissions":{{"view":true,"input":true,"clipboard":true,"file":true}}}}"#
            ),
        );
        assert_eq!(out.get("state").and_then(|s| s.as_str()), Some("requesting"));
        assert_eq!(
            out.get("signals").and_then(|s| s.as_array()).map(|s| s.len()),
            Some(1)
        );
        // B 收到申请:module=remote 的 remoteRequested(授权弹窗)。
        let events = deliver(&a, &b, &out, 1100);
        assert!(has_type(&events, "remoteRequested"), "events: {events:?}");
        let requested = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("remoteRequested"))
            .unwrap();
        assert_eq!(
            requested.get("module").and_then(|m| m.as_str()),
            Some("remote")
        );
        assert_eq!(
            requested.get("peerId").and_then(|p| p.as_str()),
            Some(id_a.as_str())
        );
        assert_eq!(
            requested
                .get("safetyCode")
                .and_then(|s| s.as_str())
                .map(|s| s.len()),
            Some(6)
        );
        // B 尚未授权时自己 sendInput 同样被丢弃(无主控会话)。
        assert!(dispatch(
            &b,
            &format!(
                r#"{{"method":"remote.sendInput","peerId":"{id_a}","nowMs":1150,"event":{{"kind":"keyDown","key":65,"text":"a","modifiers":0}}}}"#
            )
        )
        .is_err());

        // B 接受(input 开,剪贴板/文件关),A 收到 remoteAccepted。
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.respond","peerId":"{id_a}","accept":true,"nowMs":1200,"permissions":{{"view":true,"input":true,"clipboard":false,"file":false}}}}"#
            ),
        );
        assert_eq!(out.get("state").and_then(|s| s.as_str()), Some("active"));
        let events = deliver(&b, &a, &out, 1300);
        assert!(has_type(&events, "remoteAccepted"), "events: {events:?}");
        let state = call(&a, r#"{"method":"remote.state"}"#);
        assert_eq!(
            state
                .get("remote")
                .and_then(|r| r.get("state"))
                .and_then(|s| s.as_str()),
            Some("active")
        );

        // A 键鼠:指针按下(Qt button=1 左键,归一化坐标)+
        // 按键(Qt key=65 'A',Shift 修饰位)→ B remoteInput 事件。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.sendInput","peerId":"{id_b}","nowMs":2000,"event":{{"kind":"pointerDown","x":0.5,"y":0.25,"button":1}}}}"#
            ),
        );
        assert_eq!(out.get("sent").and_then(|s| s.as_i64()), Some(1));
        let events = deliver(&a, &b, &out, 2100);
        let input = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("remoteInput"))
            .unwrap_or_else(|| panic!("no remoteInput in {events:?}"));
        let ev = input.get("event").unwrap();
        assert_eq!(ev.get("kind").and_then(|k| k.as_str()), Some("mouse_button"));
        assert_eq!(ev.get("xMicro").and_then(|x| x.as_i64()), Some(500_000));
        assert_eq!(ev.get("yMicro").and_then(|y| y.as_i64()), Some(250_000));

        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.sendInput","peerId":"{id_b}","nowMs":2200,"event":{{"kind":"keyDown","key":65,"text":"A","modifiers":33554432}}}}"#
            ),
        );
        let events = deliver(&a, &b, &out, 2300);
        let input = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("remoteInput"))
            .unwrap_or_else(|| panic!("no remoteInput in {events:?}"));
        let ev = input.get("event").unwrap();
        assert_eq!(ev.get("kind").and_then(|k| k.as_str()), Some("key"));
        assert_eq!(
            ev.get("code").and_then(|c| c.as_i64()),
            Some(((0x07 << 16) | 0x04) as i64)
        );
        assert_eq!(ev.get("modifiers").and_then(|m| m.as_i64()), Some(1));

        // 伪造 session 的输入直达 B:门控丢弃。
        let forged = remote_signal_payload(&RemoteMessage::Input(remote::InputEventMsg {
            session_id: 999_999,
            seq: 99,
            event: InputEvent::MouseButton {
                display_id: 0,
                x: 0,
                y: 0,
                button: MouseButton::Left,
                pressed: true,
                click_count: 1,
            },
        }))
        .unwrap();
        let req = obj(vec![
            ("method", sv("remote.handleSignal")),
            ("from", sv(&id_a)),
            ("payload", forged),
            ("nowMs", iv(2400)),
        ])
        .to_json();
        let out = call(&b, &req);
        assert!(has_type(&events_of(&out), "remoteInputDropped"));

        // A 断开,B 收到 remoteEnded;断开后 A sendInput 报错。
        let out = call(
            &a,
            &format!(r#"{{"method":"remote.end","peerId":"{id_b}","nowMs":3000}}"#),
        );
        assert_eq!(out.get("ended"), Some(&Value::Bool(true)));
        let events = deliver(&a, &b, &out, 3100);
        assert!(has_type(&events, "remoteEnded"), "events: {events:?}");
        let state = call(&b, r#"{"method":"remote.state"}"#);
        assert_eq!(
            state
                .get("remote")
                .and_then(|r| r.get("state"))
                .and_then(|s| s.as_str()),
            Some("idle")
        );
        assert!(dispatch(
            &a,
            &format!(
                r#"{{"method":"remote.sendInput","peerId":"{id_b}","nowMs":3200,"event":{{"kind":"pointerDown","x":0.5,"y":0.5,"button":1}}}}"#
            )
        )
        .is_err());
    }

    #[test]
    fn remote_reject_and_view_only() {
        let a = temp_engine("c", "Carol");
        let b = temp_engine("d", "Dave");
        pair_up(&a, &b);
        let (id_a, id_b) = (
            a.identity.device_id.clone(),
            b.identity.device_id.clone(),
        );

        // 拒绝路径:A 申请,B 拒绝,A 收到 remoteRejected 回 idle。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.request","peerId":"{id_b}","nowMs":1000,"permissions":{{"view":true,"input":true,"clipboard":false,"file":false}}}}"#
            ),
        );
        let events = deliver(&a, &b, &out, 1100);
        assert!(has_type(&events, "remoteRequested"));
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.respond","peerId":"{id_a}","accept":false,"nowMs":1200,"permissions":{{"view":true,"input":true,"clipboard":false,"file":false}}}}"#
            ),
        );
        let events = deliver(&b, &a, &out, 1300);
        assert!(has_type(&events, "remoteRejected"), "events: {events:?}");
        let state = call(&a, r#"{"method":"remote.state"}"#);
        assert_eq!(
            state
                .get("remote")
                .and_then(|r| r.get("state"))
                .and_then(|s| s.as_str()),
            Some("idle")
        );

        // ViewOnly:input=false 申请+接受,sendInput 被状态机拒绝。
        // (拒绝冷却 30s,时间跳过。)
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.request","peerId":"{id_b}","nowMs":100000,"permissions":{{"view":true,"input":false,"clipboard":false,"file":false}}}}"#
            ),
        );
        let events = deliver(&a, &b, &out, 100_100);
        assert!(has_type(&events, "remoteRequested"), "events: {events:?}");
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.respond","peerId":"{id_a}","accept":true,"nowMs":100200,"permissions":{{"view":true,"input":false,"clipboard":false,"file":false}}}}"#
            ),
        );
        let events = deliver(&b, &a, &out, 100_300);
        assert!(has_type(&events, "remoteAccepted"), "events: {events:?}");
        assert!(dispatch(
            &a,
            &format!(
                r#"{{"method":"remote.sendInput","peerId":"{id_b}","nowMs":100400,"event":{{"kind":"pointerDown","x":0.5,"y":0.5,"button":1}}}}"#
            )
        )
        .is_err());
        // 标注在 ViewOnly 下放行(看屏指导)。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.sendInput","peerId":"{id_b}","nowMs":100500,"event":{{"kind":"annotation","x":0.5,"y":0.5}}}}"#
            ),
        );
        assert_eq!(out.get("sent").and_then(|s| s.as_i64()), Some(1));
        let events = deliver(&a, &b, &out, 100_600);
        assert!(has_type(&events, "remoteInput"), "events: {events:?}");
    }
}
