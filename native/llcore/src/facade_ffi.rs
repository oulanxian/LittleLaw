//! C ABI 增补(阶段 5):门面引擎句柄 + JSON 方法分发。
//!
//! 单一 `llcore_engine` 句柄聚合 store + sync + discovery + pairing +
//! transfer + rendezvous + remote(远控信令/授权状态机 +
//! 画面媒体帧进出)+ call(通话信令/媒体开关/帧信封)+
//! backup(备份导出/校验/恢复),供各平台
//! 壳只绑一对 create/close/call:
//! - 构造入参为 JSON(见 [`llcore_engine_create`]):`dataDir` /
//!   `deviceId` / `identity` 材料按各模块需要取用,身份缺省从
//!   `dataDir` 加载或创建,store 缺省 `<dataDir>/littlelaw.db`;
//! - 方法名以模块前缀区分:`discovery.` / `pairing.` / `transfer.` /
//!   `rendezvous.` / `remote.` / `call.` / `backup.` /
//!   `sync.` / `store.` / `engine.`。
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

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::{mpsc, Arc, Mutex};

use crate::crypto::{BackupCodec, FileVault};
use crate::discovery::{self, DatagramOutcome, DiscoveryTracker, RejectReason};
use crate::error::{
    clear_last_error, set_last_error, Error, Result, LLCORE_ERR_ARG, LLCORE_ERR_BUFFER,
    LLCORE_OK,
};
use crate::identity::{
    der_of_cert_pem, fingerprint_of_cert_pem, key_pem_parse, public_point65_of_cert_der, Identity,
};
use crate::json::{self, Value};
use crate::oob::{self, LanOobPayload, OobBlob};
use crate::pairing::{self, PairingManager};
use crate::proto::{
    CallAnswer, CallCandidate, CallEnd, CallOffer, Envelope, FileData, FileDataAck,
    FileFetchRequest, Payload,
};
mod trusted;
use crate::remote::{
    self, Capability, ControllerConfig, ControllerEvent, DisplayInfo, HostConfig, HostEvent,
    InputEvent, Modifiers, MouseButton, Permissions, RemoteController, RemoteHost, RemoteMessage,
    RequestOptions, SessionInfo,
};
use crate::remote_media::{NegotiatedCodec, QosSample, VideoCodec};
use crate::remote_webrtc::{RemoteWebRtcSignal, WebRtcPhase};
use crate::remote_pipeline::{
    BackpressureConfig, CapturedFrame, DataChannel, DataChannelConfig, EncodedFrame,
    FrameSendOutcome, MediaReceiver, MediaSender, PassthroughEncoder, PayloadKind, PixelFormat,
    ReceiveOutcome, ReceivedFrame, VideoEncoder,
};
use crate::remote_public::{
    self, AuditEvent, DeviceId, PublicController, PublicEvent, PublicHost, PublicOutcome,
};
use crate::rendezvous::{self, IceCandidate, RendezvousClient, RendezvousConfig};
use crate::store::{now_ms, Peer, Store};
use crate::store_ffi::{group_to_json, message_to_json, peer_to_json};
use crate::sync::{Outgoing, SyncEngine};
use crate::transfer::{
    MemorySink, MemorySinkState, MemorySource, PartFileSink, PathSource, ReceiveRequest,
    TransferConfig, TransferEvent, TransferFailReason, TransferManager, TransferOutcome,
    TransferProgress,
};
use crate::util::{base64_decode, base64_encode};
use crate::webrtc_bridge::{
    self, Action as BridgeAction, CallState, Event as BridgeEvent, IceState,
    Outgoing as BridgeOutgoing, Purpose, SdpKind, WebRtcBridge,
};

fn guard<F: FnOnce() -> c_int>(f: F) -> c_int {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(_) => {
            set_last_error("internal panic in llcore facade (caught at FFI boundary)");
            LLCORE_ERR_ARG
        }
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
    encrypt_files_at_rest: bool,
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
    call: Mutex<CallFacade>,
    /// store 实际路径(备份导出/恢复要求默认路径)。
    store_path: String,
    /// 启动期应用待恢复备份的结果(engine.info/backup.state)。
    restore_status: Mutex<Option<RestoreStatus>>,
    /// 立即恢复后毒化:身份/DB 连接与磁盘已不一致,除
    /// engine.info/backup.state 外拒绝一切调用,壳须重启。
    restart_required: Mutex<bool>,
    /// transfer 内存接收汇的回读句柄(fileId → 状态),供
    /// transfer.memoryData 取回字节;purge/forget 时移除。
    memory_sinks: Mutex<HashMap<String, Arc<Mutex<MemorySinkState>>>>,
    vault_enabled: Mutex<bool>,
    /// 启动自检的旧 .llenc 自动迁移报告(engine.info 上报;
    /// 显式开保险库或无 dataDir 时 None)。
    vault_migration: Mutex<Option<crate::vault_migrate::VaultMigrationReport>>,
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
/// - `useVault`:transfer 完成落盘是否 FileVault 加密,缺省关
///   (明文原格式原名落盘),显式 true 才加密且须有 dataDir;
///   transport 模式对应 transport.encryptFilesAtRest,同样
///   缺省关。未显式开启保险库时,启动自动把旧 .llenc
///   解密迁移为明文原名并更新 store(结果见 engine.info
///   的 vaultMigration 与 vaultAutoMigrated 事件),重开
///   app 文件/图片可直接预览;手动迁移/单文件导出仍可经
///   transfer.vaultMigrate / transfer.vaultDecryptExport。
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
                clear_last_error();
                LLCORE_OK
            }
            Err(e) => {
                // -3 等粗码之外把明细(操作/路径/OS 错误号)留给
                // 壳经 llcore_last_error_message 取回展示。
                set_last_error(e.to_string());
                e.code()
            }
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
                    Err(e) => {
                        set_last_error(e.to_string());
                        return e.code();
                    }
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
        clear_last_error();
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
        std::fs::create_dir_all(dir).map_err(|e| {
            Error::io_ctx(format!("create data dir {}", dir.display()), e)
        })?;
    }
    // 待恢复备份在加载身份/打开 DB 之前原子应用
    // (backup.restore onRestart 语义);失败已回滚旧数据,
    // 结果留 restore_status 供 engine.info 上报。
    let restore_status = data_dir.as_deref().and_then(apply_pending_restore);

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
        // 默认明文落盘(原格式原名):保险库仅显式
        // useVault=true / transport.encryptFilesAtRest=true
        // 才加密,不再因有 dataDir 自动开启。
        _ => false,
    };
    if use_vault {
        let dir = data_dir
            .as_deref()
            .ok_or(Error::Arg("useVault needs dataDir"))?;
        transfer.set_vault(Some(Arc::new(FileVault::open(dir)?)));
    }

    // 启动自检:未显式开启保险库(transport 模式以
    // encryptFilesAtRest 为准,sans-IO 以 useVault 为准)时,
    // 自动迁移旧 .llenc 为明文并更新 store,重开 app 即可
    // 预览。transport 真节点启动时还会再跑一遍(已迁移则
    // scanned=0,失败项顺带重试一次)。
    let effective_vault = if transport_enabled(&cfg) {
        t_bool(transport_obj(&cfg), "encryptFilesAtRest", false)
    } else {
        use_vault
    };
    let vault_migration = if effective_vault {
        None
    } else if let Some(dir) = data_dir.as_deref() {
        let report = crate::vault_migrate::migrate_legacy_vault_files(&store, dir, true);
        if report.has_work() {
            eprintln!("llcore facade: {}", report.summary_line());
            for failure in &report.failed {
                eprintln!(
                    "llcore facade: vault auto-migrate failed {}: {}",
                    failure.path, failure.message
                );
            }
        }
        Some(report)
    } else {
        None
    };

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
        call: Mutex::new(CallFacade::new(&identity.device_id)),
        identity,
        data_dir,
        grpc_port: Mutex::new(grpc_port),
        store,
        discovery: Mutex::new(discovery),
        pairing: Mutex::new(pairing),
        transfer: Mutex::new(transfer),
        rendezvous: Mutex::new(rendezvous),
        remote: Mutex::new(remote),
        store_path,
        restore_status: Mutex::new(restore_status),
        restart_required: Mutex::new(false),
        memory_sinks: Mutex::new(HashMap::new()),
        vault_enabled: Mutex::new(use_vault),
        vault_migration: Mutex::new(vault_migration),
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
    if *lock(&engine.restart_required) && !matches!(method.as_str(), "engine.info" | "backup.state")
    {
        return Err(Error::Arg(
            "restart required after backup restore; engine state no longer matches disk",
        ));
    }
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
        "webrtc" => dispatch_webrtc(engine, name, &v),
        "remote" => dispatch_remote(engine, name, &v),
        "call" => dispatch_call(engine, name, &v),
        "backup" => dispatch_backup(engine, name, &v),
        // 转发既有分发:剥前缀后方法名/字段/结果与独立句柄一致。
        "sync" if name == "forwardMessage" => forward_message(engine, &v),
        "sync" => crate::sync_ffi::dispatch(&engine.sync, &rewritten(&v, name)),
        "store" if matches!(name, "allPeers" | "getPeer") => {
            Ok(peers_with_route(engine, name, &v))
        }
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
    let encrypt_files_at_rest = config.encrypt_files_at_rest;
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
        encrypt_files_at_rest,
    }))
}

fn vault_migration_json(report: &crate::vault_migrate::VaultMigrationReport) -> Value {
    obj(vec![
        ("scanned", iv(report.scanned as i64)),
        ("migratedCount", iv(report.migrated_count() as i64)),
        ("failedCount", iv(report.failed_count() as i64)),
        ("skipped", iv(report.skipped as i64)),
        (
            "migrated",
            Value::Array(
                report
                    .migrated
                    .iter()
                    .map(|m| {
                        obj(vec![
                            (
                                "msgId",
                                sv(m.msg_ids.first().map(|s| s.as_str()).unwrap_or("")),
                            ),
                            ("msgIds", strs(&m.msg_ids)),
                            ("from", sv(&m.from)),
                            ("to", sv(&m.to)),
                            ("bytes", uv(m.bytes)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "failed",
            Value::Array(
                report
                    .failed
                    .iter()
                    .map(|f| {
                        obj(vec![
                            (
                                "msgId",
                                sv(f.msg_ids.first().map(|s| s.as_str()).unwrap_or("")),
                            ),
                            ("msgIds", strs(&f.msg_ids)),
                            ("path", sv(&f.path)),
                            ("message", sv(&f.message)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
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
        E::VaultAutoMigrated(report) => tagged(
            "transfer",
            obj(vec![
                ("type", sv("vaultAutoMigrated")),
                ("vaultMigration", vault_migration_json(report)),
            ]),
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
            crate::engine::EngineEvent::Rendezvous(rendezvous::Event::Signal { from, payload })
            | crate::engine::EngineEvent::PublicRendezvous(rendezvous::Event::Signal {
                from,
                payload,
            }) => Some((from, payload)),
            _ => None,
        };
        // 入站通话信令(sync 信封 Call*)拦截喂通话桥,
        // 转 module=call 事件,不再以 sync.call*Received
        // 重复上报(与 remote signal 拦截同口径)。
        let call_envelope = match event {
            crate::engine::EngineEvent::Sync(crate::sync::Event::CallOfferReceived {
                peer_id,
                offer,
            }) => Some((
                peer_id.clone(),
                Envelope {
                    id: String::new(),
                    payload: Some(Payload::CallOffer(offer.clone())),
                    present: 0,
                    unknown: Vec::new(),
                },
            )),
            crate::engine::EngineEvent::Sync(crate::sync::Event::CallAnswerReceived {
                peer_id,
                answer,
            }) => Some((
                peer_id.clone(),
                Envelope {
                    id: String::new(),
                    payload: Some(Payload::CallAnswer(answer.clone())),
                    present: 0,
                    unknown: Vec::new(),
                },
            )),
            crate::engine::EngineEvent::Sync(crate::sync::Event::CallCandidateReceived {
                peer_id,
                candidate,
            }) => Some((
                peer_id.clone(),
                Envelope {
                    id: String::new(),
                    payload: Some(Payload::CallCandidate(candidate.clone())),
                    present: 0,
                    unknown: Vec::new(),
                },
            )),
            crate::engine::EngineEvent::Sync(crate::sync::Event::CallEndReceived {
                peer_id,
                end,
            }) => Some((
                peer_id.clone(),
                Envelope {
                    id: String::new(),
                    payload: Some(Payload::CallEnd(end.clone())),
                    present: 0,
                    unknown: Vec::new(),
                },
            )),
            _ => None,
        };
        if let Some((from, envelope)) = call_envelope {
            out.extend(handle_call_envelope(engine, &from, &envelope, now_ms()));
            continue;
        }
        // 直连信令(Envelope DirectSignal,载荷与中转 signal
        // 同形状):kind=remote 喂远控状态机(无中转时局域网
        // 直连也能收到 remote.request),kind=call 喂通话桥。
        if let crate::engine::EngineEvent::Sync(crate::sync::Event::DirectSignalReceived {
            peer_id,
            data,
        }) = event
        {
            if let Ok(payload) = std::str::from_utf8(data)
                .map_err(|_| ())
                .and_then(|text| json::parse(text).map_err(|_| ()))
            {
                out.extend(route_signal_payload(engine, peer_id, &payload));
                continue;
            }
            out.push(remote_event(vec![
                ("type", sv("remoteMessageDropped")),
                ("peerId", sv(peer_id)),
                ("message", sv("bad direct signal payload")),
            ]));
            continue;
        }
        if let Some((from, payload)) = signal {
            let routed = route_signal_payload(engine, from, payload);
            if !routed.is_empty() {
                out.extend(routed);
                continue;
            }
        }
        out.push(live_event_json(event));
    }
    out
}

fn live_info_json(engine: &Engine, live: &LiveNode) -> Value {
    let node = &live.node;
    // facade 与真节点启动各跑一次迁移,取有实际工作的一份上报。
    let vault_migration = lock(&engine.vault_migration)
        .clone()
        .filter(|r| r.has_work())
        .or_else(|| node.vault_migration_report().filter(|r| r.has_work()));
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
        // transport 落盘加密以 encryptFilesAtRest 为准
        // (缺省关=明文原名),不读门面 useVault。
        ("vaultEnabled", bv(live.encrypt_files_at_rest)),
        ("encryptFilesAtRest", bv(live.encrypt_files_at_rest)),
        (
            "vaultMigration",
            vault_migration
                .as_ref()
                .map(vault_migration_json)
                .unwrap_or(Value::Null),
        ),
        (
            "restore",
            lock(&engine.restore_status)
                .as_ref()
                .map(restore_status_json)
                .unwrap_or(Value::Null),
        ),
        ("transportRunning", bv(true)),
        ("discoveryPort", iv(live.discovery_port as i64)),
        ("discoveryEnabled", bv(live.discovery_enabled)),
        ("rendezvousConnected", bv(node.rendezvous_connected())),
        ("onlinePeerIds", strs(&online)),
    ])
}

/// peer 连接模式 route 与中文标签(壳直接展示 routeLabel):
/// lan=局域网直连,p2p=P2P直连,relay=中继,
/// offline=离线排队(无链路,消息落库待投)。
fn route_label(route: &str) -> &'static str {
    match route {
        "lan" => "局域网直连",
        "p2p" => "P2P直连",
        "relay" => "中继",
        _ => "离线排队",
    }
}

fn peer_route(engine: &Engine, peer_id: &str) -> &'static str {
    match &engine.live {
        Some(live) => live.node.peer_route(peer_id),
        // sans-IO:壳经 sync linkUp/setRendezvousConnected
        // 告知链路状态,direct 按局域网口径标注。
        None => match engine.sync.link_kind(peer_id) {
            "direct" => "lan",
            "mailbox" => "relay",
            _ => "offline",
        },
    }
}

fn peer_json_with_route(engine: &Engine, peer: &Peer) -> Value {
    let route = peer_route(engine, &peer.device_id);
    let mut value = peer_to_json(peer);
    if let Value::Object(pairs) = &mut value {
        pairs.push(("route".to_string(), sv(route)));
        pairs.push(("routeLabel".to_string(), sv(route_label(route))));
        pairs.push((
            "online".to_string(),
            bv(matches!(route, "lan" | "p2p")),
        ));
    }
    value
}

/// store.allPeers(裸数组)/store.getPeer(裸对象或 null)
/// 保持既有形状,每条 peer 注入 route/routeLabel/online。
fn peers_with_route(engine: &Engine, name: &str, v: &Value) -> Value {
    let store = engine_store(engine);
    if name == "allPeers" {
        let peers = store.all_peers().unwrap_or_default();
        Value::Array(
            peers
                .iter()
                .map(|p| peer_json_with_route(engine, p))
                .collect(),
        )
    } else {
        match opt_str(v, "deviceId")
            .and_then(|id| store.get_peer(id).ok().flatten())
        {
            Some(peer) => peer_json_with_route(engine, &peer),
            None => Value::Null,
        }
    }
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
            events.extend(call_tick(engine, now_of(v)));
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
        // ICE 服务器集:真节点 rendezvous 缓存同步取
        // (hello_ok 预取/tick 刷新),不新鲜时真节点顺带
        // 发刷新帧;无中转配置回空 + reason。
        ("webrtc", "iceServers") => {
            let status = node.ice_servers(now_of(v), opt_bool(v, "forceRefresh"));
            let mut fields = ice_servers_fields(
                &status.servers,
                status.ttl_secs,
                status.expires_at_unix,
                &status.reason,
                status.pending,
                status.rendezvous_connected,
            );
            fields.push((
                "rendezvousConfigured",
                bv(status.rendezvous_configured),
            ));
            fields.push(("frames", Value::Array(Vec::new())));
            Ok(empty_outcome(fields))
        }
        // 远控:本地双状态机 + 事件;出站信令经真节点
        // send_signal 真路由(未连中转排队,transportRouted
        // 如实标注,见 remote_outcome)。
        ("remote", _) => dispatch_remote(engine, name, v),
        // 通话:本地桥状态机 + 信令经真节点活链路直投;
        // 入站 Call* 在 drain_live_events 拦截喂桥。
        ("call", _) => dispatch_call(engine, name, v),
        // 备份:export/inspect/onRestart 恢复可用;
        // immediate 在 dispatch_backup 内拒绝(live)。
        ("backup", _) => dispatch_backup(engine, name, v),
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
        // 扫码/引导码配对(OOB):与 sans-IO 同名同形,但走
        // 真节点 pairing 状态——此前 transport 模式未路由,
        // 壳在真节点下调用一律 "method not available",
        // 扫码配对在原生壳里根本走不通(本批补齐)。
        // beginRemoteOffer 发令牌,壳组装 offer 引导包展示;
        // acceptRemoteOffer 入账后壳组装 answer,经
        // rendezvous.sendPairAnswer / pairing.deliverAnswerAt
        // 回传;邀请方收到 answerDelivered 事件后再
        // acceptRemoteAnswer 入账(令牌回显校验在内核)。
        ("pairing", "beginRemoteOffer") => Ok(empty_outcome(vec![(
            "offerToken",
            sv(&node.begin_remote_offer()?),
        )])),
        // 局域网二维码(LLT1.):make 生成一次性 tap 码
        // (addresses 可选,壳枚举优先;缺省内核枚举本机
        // IPv4 + 实际端口,缺省 47520);accept 扫码后直连
        // 对方 gRPC PairWithTap,不经中转(同步:并行探测
        // 1.2s + 串行配对,壳在后台队列调用)。
        ("pairing", "localAddresses") => Ok(empty_outcome(vec![
            (
                "addresses",
                Value::Array(node.local_lan_addresses().iter().map(|a| sv(a)).collect()),
            ),
            ("grpcPort", iv(node.grpc_port() as i64)),
        ])),
        ("pairing", "makeLanPairCode") => {
            let made = node.make_lan_pair_code(opt_addresses(v).as_deref())?;
            Ok(lan_pair_code_outcome(
                &made.code,
                &made.addresses,
                made.expires_at_ms,
            ))
        }
        ("pairing", "revokeLanPairCode") => {
            node.revoke_lan_pair_code();
            Ok(empty_outcome(vec![]))
        }
        ("pairing", "acceptLanPairCode") => {
            let result = node.accept_lan_pair_code(req_str(v, "code")?)?;
            Ok(empty_outcome(vec![
                ("kind", sv("lan")),
                ("accepted", bv(result.accepted)),
                ("message", sv(&result.message)),
                (
                    "peerId",
                    opt_sv(&result.peer_info.as_ref().map(|p| p.device_id.clone())),
                ),
                ("peerInfo", opt_pairing_info_json(&result.peer_info)),
            ]))
        }
        ("pairing", "classifyPairCode") => Ok(empty_outcome(vec![(
            "kind",
            sv(oob::classify_pair_code(req_str(v, "code")?)
                .map(|k| k.as_str())
                .unwrap_or("unknown")),
        )])),
        ("pairing", "cancelRemoteOffer") => {
            node.cancel_remote_offer();
            Ok(empty_outcome(vec![]))
        }
        ("pairing", "pendingRemoteOfferToken") => Ok(empty_outcome(vec![(
            "offerToken",
            opt_sv(&node.pairing().pending_remote_offer_token()),
        )])),
        ("pairing", "pendingDeliveryToken") => Ok(empty_outcome(vec![(
            "offerToken",
            opt_sv(&node.pairing().pending_delivery_token()),
        )])),
        ("pairing", "acceptRemoteOffer") | ("pairing", "acceptRemoteAnswer") => {
            let blob = oob_blob_of(v, now_of(v))?;
            let peer = if name == "acceptRemoteOffer" {
                node.accept_remote_offer(&blob)?
            } else {
                node.accept_remote_answer(&blob)?
            };
            Ok(empty_outcome(vec![("peer", peer_to_json(&peer))]))
        }
        // 应答经中转推回邀请方(同步:只写 WS 帧,快)。
        ("rendezvous", "sendPairAnswer") => {
            node.send_pair_answer(req_str(v, "to")?, req_str(v, "blob")?)?;
            Ok(empty_outcome(vec![("ok", bv(true))]))
        }
        // 应答直连回传邀请方 gRPC(连接 pin 其指纹)。
        // 拨号最长 10s,异步线程执行,完成经
        // answerDeliveryResult 事件回报,壳不被堵。
        ("pairing", "deliverAnswerAt") => {
            let host = req_str(v, "host")?.to_string();
            let port = v
                .get("port")
                .and_then(|x| x.as_i64())
                .unwrap_or(crate::engine::DEFAULT_GRPC_PORT as i64) as i32;
            let answer_blob = req_str(v, "answerBlob")?.to_string();
            let fingerprint = req_str(v, "expectedFingerprint")?.to_string();
            let live2 = live.clone();
            std::thread::spawn(move || {
                let result = live2
                    .node
                    .deliver_answer_to(&host, port, &answer_blob, &fingerprint);
                lock(&live2.synthetic).push(obj(vec![
                    ("module", sv("pairing")),
                    ("type", sv("answerDeliveryResult")),
                    ("host", sv(&host)),
                    ("ok", bv(result.is_ok())),
                    (
                        "message",
                        sv(&result
                            .map(|_| String::new())
                            .unwrap_or_else(|e| format!("{e:?}"))),
                    ),
                ]));
            });
            Ok(empty_outcome(vec![("status", sv("started"))]))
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
        // 旧保险库文件解密导出/一键迁移(明文原名)。
        ("transfer", "vaultDecryptExport") | ("transfer", "vaultMigrate") => {
            dispatch_transfer(engine, name, v)
        }
        // 消息/文件转发到其他会话。
        ("sync", "forwardMessage") => forward_message(engine, v),
        // store 直读真节点 store(与门面 store 同库,但以真
        // 节点连接为准,避免双连接读到未提交快照差异)。
        // peer 列表/详情额外注入 route/routeLabel(实际链路)。
        ("store", "allPeers") | ("store", "getPeer") => Ok(peers_with_route(engine, name, v)),
        ("store", "upsertPeer" | "removePeer") => {
            let result = crate::store_ffi::dispatch(&node.store(), &rewritten(v, name))?;
            node.refresh_rendezvous_peers();
            Ok(result)
        }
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
            (
                "vaultMigration",
                lock(&engine.vault_migration)
                    .as_ref()
                    .filter(|r| r.has_work())
                    .map(vault_migration_json)
                    .unwrap_or(Value::Null),
            ),
            (
                "restore",
                lock(&engine.restore_status)
                    .as_ref()
                    .map(restore_status_json)
                    .unwrap_or(Value::Null),
            ),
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
            events.extend(call_tick(engine, now));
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
            let mut addresses = str_array(v, "addresses").unwrap_or_default();
            let mut masks = HashMap::new();
            if let Some(Value::Object(pairs)) = v.get("masks") {
                for (k, val) in pairs {
                    if let Some(mask) = val.as_str() {
                        masks.insert(k.clone(), mask.to_string());
                    }
                }
            }
            // 壳未提供网卡信息时内核枚举兜底(全部网卡+真实
            // 掩码;Windows 多网卡时只靠默认路由会扫错网段)。
            if addresses.is_empty() {
                for iface in crate::discovery_net::local_ipv4_interfaces() {
                    addresses.push(iface.addr.to_string());
                    if let Some(mask) = iface.mask {
                        masks.insert(iface.addr.to_string(), mask.to_string());
                    }
                }
            }
            let addr_refs: Vec<&str> = addresses.iter().map(|s| s.as_str()).collect();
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

/// 局域网配对码 outcome(makeLanPairCode 两模式共用形状)。
fn lan_pair_code_outcome(code: &str, addresses: &[String], expires_at_ms: i64) -> Value {
    empty_outcome(vec![
        ("kind", sv("lan")),
        ("code", sv(code)),
        (
            "addresses",
            Value::Array(addresses.iter().map(|a| sv(a)).collect()),
        ),
        ("expiresAtMs", iv(expires_at_ms)),
        ("ttlSec", iv(pairing::TAP_TOKEN_TTL_MS / 1000)),
    ])
}

/// 请求里可选 addresses[];缺省/空数组返回 None(内核枚举)。
fn opt_addresses(v: &Value) -> Option<Vec<String>> {
    let list = str_array(v, "addresses").ok()?;
    if list.is_empty() {
        None
    } else {
        Some(list)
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
        // 局域网二维码 sans-IO:生成/撤销/分类可做(令牌
        // 窗口在本状态机);accept 需真拨号,明确报错不假装。
        "localAddresses" => {
            let port = *lock(&engine.grpc_port);
            let port = if port > 0 {
                port
            } else {
                crate::engine::DEFAULT_GRPC_PORT as i32
            };
            let mut addresses: Vec<String> = Vec::new();
            for ip in crate::engine::local_ipv4_addresses() {
                if ip.starts_with("169.254.") {
                    continue;
                }
                let text = format!("{ip}:{port}");
                if !addresses.contains(&text) {
                    addresses.push(text);
                }
            }
            Ok(empty_outcome(vec![
                (
                    "addresses",
                    Value::Array(addresses.iter().map(|a| sv(a)).collect()),
                ),
                ("grpcPort", iv(port as i64)),
            ]))
        }
        "makeLanPairCode" => {
            let port = *lock(&engine.grpc_port);
            let port = if port > 0 {
                port as u16
            } else {
                crate::engine::DEFAULT_GRPC_PORT
            };
            let mut candidates: Vec<String> = Vec::new();
            match opt_addresses(v) {
                Some(list) => {
                    for entry in &list {
                        let entry = entry.trim();
                        if entry.is_empty() {
                            continue;
                        }
                        if let Some((host, p)) = oob::parse_lan_address(entry) {
                            let text = format!("{host}:{p}");
                            if !candidates.contains(&text) {
                                candidates.push(text);
                            }
                        } else if !entry.contains(':') {
                            let text = format!("{entry}:{port}");
                            if !candidates.contains(&text) {
                                candidates.push(text);
                            }
                        }
                    }
                }
                None => {
                    for ip in crate::engine::local_ipv4_addresses() {
                        if !ip.starts_with("169.254.") {
                            let text = format!("{ip}:{port}");
                            if !candidates.contains(&text) {
                                candidates.push(text);
                            }
                        }
                    }
                }
            }
            candidates.truncate(16);
            if candidates.is_empty() {
                return Err(Error::Io(
                    "未找到本机局域网 IP,无法生成局域网二维码;                     请确认已连接 Wi-Fi/局域网,或改用远程二维码"
                        .into(),
                ));
            }
            let tap_token = lock(&engine.pairing).generate_tap_token(now)?;
            let payload = LanOobPayload {
                tap_token,
                addresses: candidates.clone(),
                device_id: engine.identity.device_id.clone(),
                device_name: engine.identity.device_name.clone(),
                fingerprint: engine.identity.fingerprint.clone(),
                created_at_ms: now,
            };
            Ok(lan_pair_code_outcome(
                &payload.encode(),
                &candidates,
                now + pairing::TAP_TOKEN_TTL_MS,
            ))
        }
        "revokeLanPairCode" => {
            lock(&engine.pairing).revoke_tap_token();
            Ok(empty_outcome(vec![]))
        }
        "acceptLanPairCode" => Err(Error::Arg(
            "acceptLanPairCode 需要 transport 模式直连对方 gRPC,             sans-IO 模式请用 pairing.beginTapPair 自备传输",
        )),
        "classifyPairCode" => Ok(empty_outcome(vec![(
            "kind",
            sv(oob::classify_pair_code(req_str(v, "code")?)
                .map(|k| k.as_str())
                .unwrap_or("unknown")),
        )])),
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

/// 旧保险库文件(.llenc)解密导出/迁移共用:打开 dataDir
/// 已有保险库(vault.key 缺失直接报错,绝不新建密钥——
/// 新密钥解不开旧文件,只会污染数据目录)。
fn open_vault(engine: &Engine) -> Result<FileVault> {
    let dir = engine
        .data_dir
        .as_deref()
        .ok_or(Error::Arg("vault operation needs dataDir"))?;
    crate::vault_migrate::open_existing_vault(dir)
}

/// .llenc 路径 → 明文原名路径(去后缀);目标已存在时
/// 加序号后缀不覆盖。
fn vault_plain_target(enc_path: &Path) -> PathBuf {
    crate::vault_migrate::vault_plain_target(enc_path)
}

/// transfer.vaultDecryptExport{path,outPath?}:单个旧加密
/// 文件流式解密导出为明文(缺省去 .llenc 原名)。
fn vault_decrypt_export(engine: &Engine, v: &Value) -> Result<Value> {
    let path = PathBuf::from(req_str(v, "path")?);
    if !path.exists() {
        return Err(Error::Arg("vault file not found"));
    }
    let out_path = match opt_str(v, "outPath").filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => vault_plain_target(&path),
    };
    open_vault(engine)?.decrypt_file(&path, &out_path)?;
    let bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    Ok(empty_outcome(vec![
        ("ok", bv(true)),
        ("path", sv(&out_path.to_string_lossy())),
        ("bytes", uv(bytes)),
    ]))
}

/// transfer.vaultMigrate{deleteEncrypted?}:一键把 store 中
/// 全部 .llenc 落盘文件(及 inbox 孤儿密文)解密迁移为
/// 明文原名并更新消息 filePath;deleteEncrypted=true 时
/// 迁移成功后删密文(缺省保留,壳确认后再删)。与启动
/// 自动迁移共用 vault_migrate 模块;逐文件流式解密,
/// 失败逐条报告不中断其余文件。
fn vault_migrate(engine: &Engine, v: &Value) -> Result<Value> {
    let delete_encrypted = opt_bool(v, "deleteEncrypted");
    let dir = engine
        .data_dir
        .as_deref()
        .ok_or(Error::Arg("vault operation needs dataDir"))?;
    let store = engine_store(engine);
    let report =
        crate::vault_migrate::migrate_legacy_vault_files(&store, dir, delete_encrypted);
    let migrated: Vec<Value> = report
        .migrated
        .iter()
        .map(|m| {
            obj(vec![
                ("msgId", sv(m.msg_ids.first().map(|s| s.as_str()).unwrap_or(""))),
                ("msgIds", strs(&m.msg_ids)),
                ("from", sv(&m.from)),
                ("to", sv(&m.to)),
            ])
        })
        .collect();
    let failed: Vec<Value> = report
        .failed
        .iter()
        .map(|f| {
            obj(vec![
                ("msgId", sv(f.msg_ids.first().map(|s| s.as_str()).unwrap_or(""))),
                ("msgIds", strs(&f.msg_ids)),
                ("path", sv(&f.path)),
                ("message", sv(&f.message)),
            ])
        })
        .collect();
    Ok(empty_outcome(vec![
        ("ok", bv(true)),
        ("migratedCount", iv(migrated.len() as i64)),
        ("failedCount", iv(failed.len() as i64)),
        ("migrated", Value::Array(migrated)),
        ("failed", Value::Array(failed)),
    ]))
}

/// sync.forwardMessage{msgId,peerId?|groupId?}:把已有
/// 消息转发到其他会话。文本保留 entities/阅后即焚;文件
/// 以本地明文副本重新发送(旧 .llenc 先解密到缓存),
/// 保留 kind/caption/entities/spoiler/duration。目标
/// 会话生成新 msgId/fileId(不复用原 ID 防串话)。
fn forward_message(engine: &Engine, v: &Value) -> Result<Value> {
    let msg_id = req_str(v, "msgId")?;
    let peer_id = opt_str(v, "peerId").filter(|s| !s.is_empty());
    let group_id = opt_str(v, "groupId").filter(|s| !s.is_empty());
    if peer_id.is_none() && group_id.is_none() {
        return Err(Error::Arg("forwardMessage needs peerId or groupId"));
    }
    let store = engine_store(engine);
    let msg = store
        .get_message(msg_id)?
        .ok_or(Error::Arg("message not found"))?;
    if msg.kind == crate::store::Message::KIND_SYSTEM {
        return Err(Error::Arg("system message cannot be forwarded"));
    }
    let live = engine.live.as_ref();
    if crate::store::Message::has_file_payload(msg.kind) {
        let file_path = msg
            .file_path
            .clone()
            .ok_or(Error::Arg("file not downloaded yet"))?;
        let path = PathBuf::from(&file_path);
        if !path.exists() {
            return Err(Error::Arg("file missing on disk"));
        }
        // 旧保险库文件:解密到 dataDir/vault-cache 明文副本
        // 再转发,不把 .llenc 当原文件发出。
        let plain_path = if file_path.ends_with(crate::transfer::VAULT_ENC_EXT) {
            let dir = engine
                .data_dir
                .as_deref()
                .ok_or(Error::Arg("vault forward needs dataDir"))?;
            let cache_dir = dir.join("vault-cache");
            std::fs::create_dir_all(&cache_dir)?;
            let base = msg
                .file_name
                .clone()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "forwarded-file".to_string());
            let out = cache_dir.join(base);
            open_vault(engine)?.decrypt_file(&path, &out)?;
            out
        } else {
            path
        };
        let options = crate::engine::SendFileOptions {
            kind: Some(msg.kind),
            duration_ms: msg.duration_ms,
            caption: msg.text.clone(),
            entities: msg.entities.clone(),
            album_id: String::new(),
            spoiler: msg.spoiler,
            expire_after_sec: msg.expire_after_sec as i32,
        };
        let sent = match (live, peer_id, group_id) {
            (Some(live), Some(peer), _) => live.node.send_file(peer, &plain_path, &options)?,
            (Some(live), None, Some(group)) => {
                live.node.send_group_file(group, &plain_path, &options)?
            }
            (None, _, _) => {
                return Err(Error::Arg(
                    "file forward needs transport mode (live node owns delivery)",
                ))
            }
            _ => unreachable!(),
        };
        return Ok(empty_outcome(vec![
            ("ok", bv(true)),
            ("message", message_to_json(&sent)),
            ("forwardedFromMsgId", sv(msg_id)),
        ]));
    }
    // 文本转发。
    if msg.text.is_empty() {
        return Err(Error::Arg("message has no text to forward"));
    }
    let sent = match (live, peer_id, group_id) {
        (Some(live), Some(peer), _) => live.node.send_text_with(
            peer,
            &msg.text,
            &msg.entities,
            msg.expire_after_sec as i32,
        )?,
        (Some(live), None, Some(group)) => live.node.send_group_text(group, &msg.text)?,
        (None, Some(peer), _) => {
            let out = engine.sync.send_text(
                peer,
                &msg.text,
                &msg.entities,
                msg.expire_after_sec as i32,
                &crate::sync::SendOptions::default(),
            )?;
            return Ok(outcome(
                outgoing_json(&out.outgoing),
                Value::Array(
                    out.events
                        .iter()
                        .map(|e| tagged("sync", crate::sync_ffi::event_to_json(e)))
                        .collect(),
                ),
                vec![
                    ("ok", bv(true)),
                    (
                        "message",
                        out.message
                            .as_ref()
                            .map(message_to_json)
                            .unwrap_or(Value::Null),
                    ),
                    ("forwardedFromMsgId", sv(msg_id)),
                ],
            ));
        }
        (None, None, Some(group)) => {
            let out = engine.sync.send_group_text(
                group,
                &msg.text,
                &msg.entities,
                msg.expire_after_sec as i32,
                &crate::sync::SendOptions::default(),
            )?;
            return Ok(outcome(
                outgoing_json(&out.outgoing),
                Value::Array(
                    out.events
                        .iter()
                        .map(|e| tagged("sync", crate::sync_ffi::event_to_json(e)))
                        .collect(),
                ),
                vec![
                    ("ok", bv(true)),
                    (
                        "message",
                        out.message
                            .as_ref()
                            .map(message_to_json)
                            .unwrap_or(Value::Null),
                    ),
                    ("forwardedFromMsgId", sv(msg_id)),
                ],
            ));
        }
        _ => unreachable!(),
    };
    Ok(empty_outcome(vec![
        ("ok", bv(true)),
        ("message", message_to_json(&sent)),
        ("forwardedFromMsgId", sv(msg_id)),
    ]))
}

fn dispatch_transfer(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    let now = now_of(v);
    match name {
        "vaultDecryptExport" => vault_decrypt_export(engine, v),
        "vaultMigrate" => vault_migrate(engine, v),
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
            let mut migration = Value::Null;
            if enabled {
                let dir = engine
                    .data_dir
                    .as_deref()
                    .ok_or(Error::Arg("useVault needs dataDir"))?;
                lock(&engine.transfer).set_vault(Some(Arc::new(FileVault::open(dir)?)));
            } else {
                lock(&engine.transfer).set_vault(None);
                // 运行时关保险库同样立即迁移旧 .llenc 为明文,
                // 不必等下次启动才可预览。
                if let Some(dir) = engine.data_dir.as_deref() {
                    let store = engine_store(engine);
                    let report = crate::vault_migrate::migrate_legacy_vault_files(
                        &store, dir, true,
                    );
                    if report.has_work() {
                        eprintln!("llcore facade: {}", report.summary_line());
                        migration = vault_migration_json(&report);
                        *lock(&engine.vault_migration) = Some(report);
                    }
                }
            }
            *lock(&engine.vault_enabled) = enabled;
            Ok(empty_outcome(vec![
                ("vaultEnabled", bv(enabled)),
                ("vaultMigration", migration),
            ]))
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
// 媒体帧经 remote.sendMediaFrame 注入后自动跨设备投递:
// 分片以 {kind:"remote_media",frameBase64} 走 DirectSignal
// (直连)/rendezvous signal(中转),对端 route 入媒体
// 接收端(frameLatest 拉取);壳有 DataChannel/RTP 时
// mediaFrames 仍回壳,二选一防重复。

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
    trusted: Option<trusted::Grant>,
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
    /// 远控画面媒体收发端(remote_pipeline;授权会话与
    /// 信令状态机同步,见 sync_media_sessions)。
    media_sender: Option<MediaSender>,
    media_receiver: Option<MediaReceiver>,
    media_codec: Option<VideoCodec>,
    /// 静图 codec(mediaConfigure codec=jpeg/png 时 Some,
    /// 与 media_codec 互斥;收发端 still_image 门控)。
    media_still: Option<PayloadKind>,
    media_allow_raw: bool,
    media_encode_hw: bool,
    media_decode_hw: bool,
    media_width: u32,
    media_height: u32,
    media_max_fps: u32,
    media_host_session_id: Option<u64>,
    media_ctrl_session_id: Option<u64>,
    media_in_queue: VecDeque<ReceivedFrame>,
    /// WebRTC 真媒体轨协商阶段(remote_webrtc 载体;与
    /// webrtc_session_id 绑定的会话结束即失效,见
    /// webrtc_state_json 的有效阶段推导)。
    webrtc_phase: WebRtcPhase,
    webrtc_session_id: Option<u64>,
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
            trusted: None,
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
            media_sender: None,
            media_receiver: None,
            media_codec: Some(VideoCodec::Vp8),
            media_still: None,
            media_allow_raw: false,
            media_encode_hw: false,
            media_decode_hw: false,
            media_width: 1920,
            media_height: 1080,
            media_max_fps: 30,
            media_host_session_id: None,
            media_ctrl_session_id: None,
            media_in_queue: VecDeque::new(),
            webrtc_phase: WebRtcPhase::Idle,
            webrtc_session_id: None,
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
            // 离线期间用户撤回/超时：重连不能先弹旧申请再发取消。
            if let RemoteMessage::End(end) = msg {
                self.outbox.retain(|(to, payload, channel)| {
                    if *channel != SignalChannel::Paired || to != to_peer_id || !is_remote_signal(payload) {
                        return true;
                    }
                    let queued = payload.get("messageBase64").and_then(Value::as_str)
                        .and_then(|s| base64_decode(s).ok())
                        .and_then(|bytes| RemoteMessage::decode(&bytes).ok());
                    match queued {
                        Some(RemoteMessage::Request(_)) => false,
                        Some(RemoteMessage::Input(input)) => input.session_id != end.session_id,
                        Some(RemoteMessage::KeepAlive(ping)) => ping.session_id != end.session_id,
                        _ => true,
                    }
                });
            }
            match remote_signal_payload(msg) {
                Ok(payload) => {
                    self.outbox.push((
                        to_peer_id.to_string(),
                        payload.clone(),
                        SignalChannel::Paired,
                    ));
                    self.report_signals.push((to_peer_id.to_string(), payload));
                }
                Err(_) => {}
            }
        }
    }

    /// WebRTC SDP/ICE 信令入队:与 kind=remote 同一条已
    /// 认证通道(Paired:中转令牌密封/直连 DirectSignal),
    /// 旧版对端未知 kind 忽略、JPEG 帧不受影响。
    fn queue_webrtc(&mut self, to_peer_id: &str, signal: &RemoteWebRtcSignal) -> Result<()> {
        let payload = signal.to_payload()?;
        self.outbox.push((
            to_peer_id.to_string(),
            payload.clone(),
            SignalChannel::Paired,
        ));
        self.report_signals.push((to_peer_id.to_string(), payload));
        self.webrtc_phase.advance(signal);
        self.webrtc_session_id = Some(signal.session_id());
        Ok(())
    }

    /// 公网信令入队:被控回应走别名通道,主控拨号/输入
    /// 走主连接通道(由调用方按方向选)。
    fn queue_public(&mut self, outcome: &PublicOutcome, channel: SignalChannel) {
        for sig in &outcome.send {
            self.outbox
                .push((sig.to.clone(), sig.payload.clone(), channel));
            self.report_signals
                .push((sig.to.clone(), sig.payload.clone()));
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
                    "clipboardToController" => perms = perms | Permissions::CLIPBOARD_TO_CONTROLLER,
                    "file" | "fileDrop" => perms = perms | Permissions::FILE_DROP,
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (input, perms)
}

fn permissions_json(p: Permissions, capability: Capability) -> Value {
    obj(vec![
        ("input", bv(capability.allows_input())),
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
        ("permissions", permissions_json(info.permissions, info.capability)),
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

fn is_call_signal(payload: &Value) -> bool {
    payload.get("kind").and_then(|k| k.as_str()) == Some("call")
}

/// signal 载荷统一路由(中转 signal 与直连 DirectSignal
/// 共用):kind=remote→远控状态机,kind=call→通话桥
/// (envelopeBase64 为 Call* 信封,无直连时经中转响铃),
/// kind=remote_media→远控媒体接收端(分片入队,
/// remoteMediaFrame 事件 + frameLatest 拉取),
/// kind=call_media→通话媒体解封(callMediaFrame 事件),
/// kind=remote_public→公网远控。未识别返回空,调用方
/// 按原始事件上报。
fn route_signal_payload(engine: &Engine, from: &str, payload: &Value) -> Vec<Value> {
    if is_remote_signal(payload) {
        return handle_remote_signal(engine, from, payload, now_ms());
    }
    if is_call_signal(payload) {
        let envelope = payload
            .get("envelopeBase64")
            .and_then(|x| x.as_str())
            .and_then(|b64| base64_decode(b64).ok())
            .and_then(|bytes| Envelope::decode(&bytes).ok());
        return match envelope {
            Some(envelope) => handle_call_envelope(engine, from, &envelope, now_ms()),
            None => vec![obj(vec![
                ("module", sv("call")),
                ("type", sv("callSignalDropped")),
                ("peerId", sv(from)),
                ("message", sv("bad call signal envelope")),
            ])],
        };
    }
    if payload.get("kind").and_then(|k| k.as_str()) == Some("remote_media") {
        let frame = payload
            .get("frameBase64")
            .and_then(|x| x.as_str())
            .and_then(|b64| base64_decode(b64).ok());
        let Some(frame) = frame else {
            return vec![remote_event(vec![
                ("type", sv("remoteMediaDropped")),
                ("peerId", sv(from)),
                ("message", sv("bad remote_media frameBase64")),
            ])];
        };
        let mut remote = lock(&engine.remote);
        // 只收当前主控会话对端的画面帧(session_id 门控
        // 在 pipeline 内再验一层)。
        if let Some(expected) = remote.controller_peer_id.as_deref() {
            if expected != from {
                return vec![remote_event(vec![
                    ("type", sv("remoteMediaDropped")),
                    ("peerId", sv(from)),
                    ("message", sv("remote_media from non-session peer")),
                ])];
            }
        }
        return match receive_remote_media_frame(&mut remote, &frame, now_ms()) {
            Ok((_, _, events)) => events,
            Err(e) => vec![remote_event(vec![
                ("type", sv("remoteMediaDropped")),
                ("peerId", sv(from)),
                ("message", sv(&format!("{e}"))),
            ])],
        };
    }
    if payload.get("kind").and_then(|k| k.as_str()) == Some("call_media") {
        let frame = payload
            .get("frameBase64")
            .and_then(|x| x.as_str())
            .and_then(|b64| base64_decode(b64).ok());
        let Some(frame) = frame else {
            return vec![obj(vec![
                ("module", sv("call")),
                ("type", sv("callMediaDropped")),
                ("peerId", sv(from)),
                ("message", sv("bad call_media frameBase64")),
            ])];
        };
        let mut call = lock(&engine.call);
        if let Some(expected) = call.peer_id.as_deref() {
            if expected != from {
                return vec![obj(vec![
                    ("module", sv("call")),
                    ("type", sv("callMediaDropped")),
                    ("peerId", sv(from)),
                    ("message", sv("call_media from non-call peer")),
                ])];
            }
        }
        return match receive_call_media_frame(&mut call, &frame, now_ms()) {
            Ok((_, _, events)) => events,
            Err(e) => vec![obj(vec![
                ("module", sv("call")),
                ("type", sv("callMediaDropped")),
                ("peerId", sv(from)),
                ("message", sv(&format!("{e}"))),
            ])],
        };
    }
    if payload.get("kind").and_then(|k| k.as_str())
        == Some(crate::remote_webrtc::SIGNAL_KIND)
    {
        return handle_remote_webrtc_signal(engine, from, payload);
    }
    if remote_public::is_public_signal(payload) {
        return handle_public_signal(engine, from, payload, now_ms());
    }
    Vec::new()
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
        pairs.push(("x", Value::Num(format!("{:.6}", remote::micro_to_norm(x)))));
        pairs.push(("y", Value::Num(format!("{:.6}", remote::micro_to_norm(y)))));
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

fn host_event_json(engine: &Engine, remote: &RemoteFacade, event: &HostEvent) -> Value {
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
            ("requestKey", sv(&p.request.request_id.to_string())),
            (
                "requestedCapability",
                sv(capability_str(p.request.requested_capability)),
            ),
            (
                "requestedPermissions",
                permissions_json(p.request.requested_permissions, p.request.requested_capability),
            ),
            ("capability", sv(capability_str(p.granted_capability))),
            ("permissions", permissions_json(p.granted_permissions, p.granted_capability)),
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
            ("peerId", peer_id(&info.peer_fingerprint)),
            (
                "session",
                session_json(info, remote.host_peer_id.as_deref()),
            ),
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

/// 媒体帧信令载荷:remote_media 的 frameBase64 为 LLRM
/// 分片字节,call_media 为 LLCM 整帧字节;与 kind=remote/
/// call 同走 DirectSignal(直连)/rendezvous signal(中转
/// 令牌密封)双通道。分片上限 64KiB,base64 后远低于
/// 中转 256KiB data 配额,逐分片一条 signal 不超限。
fn media_signal_payload(kind: &str, frame: &[u8]) -> Value {
    obj(vec![
        ("kind", sv(kind)),
        ("v", iv(1)),
        ("frameBase64", sv(&base64_encode(frame))),
    ])
}

/// transport 模式媒体 signal 真投递:活直连优先
/// (DirectSignal),无直连走中转 send_signal 同载荷,
/// 只投一条通道防重复帧。返回 "direct"|"relay"|
/// "undelivered";sans-IO 返回 None,由调用方入队/
/// 交壳(signals[]/frames[]),标注 transport="queued"。
/// 媒体是实时流:投不出去直接丢,不排队等重连补发
/// 过期帧(下帧自然覆盖)。
fn deliver_media_signal_live(engine: &Engine, to: &str, payload: &Value) -> Option<&'static str> {
    let live = engine.live.as_ref()?;
    if live.node.send_direct_signal(to, payload) {
        Some("direct")
    } else if live.node.send_signal(to, payload).is_ok() {
        Some("relay")
    } else {
        Some("undelivered")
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
            // 已配对信令双通道:活直连链路优先(无中转/中转
            // 未连时局域网内也能到达),失败再走中转 signal;
            // 只投一条通道,避免对端收到重复 request。
            (Some(live), SignalChannel::Paired) => {
                live.node.send_direct_signal(&to, &payload)
                    || live.node.send_signal(&to, &payload).is_ok()
            }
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
        // 先向旧申请人回超时，避免 on_request 把旧 Reject 发给新设备。
        if let RemoteMessage::Request(req) = &msg {
            let expired = remote.host.expire_pending(now);
            if let Some(peer) = remote.host_peer_id.clone() {
                remote.queue_messages(&peer, &expired.send);
            }
            for e in &expired.events {
                events.push(host_event_json(engine, &remote, e));
                remote.host_peer_id = None;
            }
            // 三端只有一个远控窗口。主控侧请求期间也不能切换为被控。
            if !remote.controller.is_idle() {
                let busy = remote.host.reject_outcome(now, req, remote::RejectReason::Busy, "busy");
                remote.queue_messages(from_peer_id, &busy.send);
                return events;
            }
        }
        let scope = remote.trusted.as_ref()
            .filter(|_| matches!(&msg, RemoteMessage::Request(req)
                if req.mode == remote::RequestMode::Unattended))
            .filter(|grant| grant.valid(engine, from_peer_id))
            .map(|grant| grant.scope(remote.platform_capability));
        let out = match scope {
            Some((cap, perms, verifier)) => remote.host.on_trusted_message(
                &auth_fp, msg, now, cap, perms, verifier),
            None => remote.host.on_message(&auth_fp, msg, now),
        };
        for e in &out.events {
            // 仅状态机确认进入待授权或已连接时绑定；Busy 等拒绝不改当前对象。
            if matches!(e, HostEvent::RequestReceived(_) | HostEvent::SessionStarted(_)) {
                remote.host_peer_id = Some(from_peer_id.to_string());
            }
            events.push(host_event_json(engine, &remote, e));
            if matches!(e, HostEvent::SessionEnded { .. } | HostEvent::RequestCancelled { .. }) {
                remote.host_peer_id = None;
            }
        }
        remote.queue_messages(from_peer_id, &out.send);
    } else {
        let waiting = remote.controller.is_waiting();
        let out = remote.controller.on_message(&auth_fp, msg, now);
        // 手动投递成功后回执已到，撤掉同一对端尚在重试的申请。
        if waiting && !remote.controller.is_waiting() {
            remote.outbox.retain(|(to, payload, channel)| {
                if *channel != SignalChannel::Paired || to != from_peer_id || !is_remote_signal(payload) {
                    return true;
                }
                !matches!(payload.get("messageBase64").and_then(Value::as_str)
                    .and_then(|s| base64_decode(s).ok())
                    .and_then(|bytes| RemoteMessage::decode(&bytes).ok()),
                    Some(RemoteMessage::Request(_)))
            });
        }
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


/// 当前活动远控会话(角色, 对端 deviceId, session_id)。
/// WebRTC 信令只允许在已授权会话内交换,无会话一律拒绝/
/// 丢弃,SDP 里的 host candidate 不向未授权对端泄漏。
fn active_remote_session(remote: &RemoteFacade) -> Option<(&'static str, String, u64)> {
    if let (Some(info), Some(peer)) = (remote.host.session_info(), &remote.host_peer_id) {
        return Some(("host", peer.clone(), info.session_id));
    }
    if let (Some(info), Some(peer)) = (
        remote.controller.session_info(),
        &remote.controller_peer_id,
    ) {
        return Some(("controller", peer.clone(), info.session_id));
    }
    None
}

/// WebRTC 协商状态 JSON(remote.state.webrtc)。存储阶段与
/// 当前活动会话不绑定(会话已结束/已换)时报 idle,不把
/// 上一会话的阶段带进新会话。
fn webrtc_state_json(remote: &RemoteFacade) -> Value {
    let active = active_remote_session(remote);
    let (phase, session_id) = match &active {
        Some((_, _, sid)) if remote.webrtc_session_id == Some(*sid) => {
            (remote.webrtc_phase, Some(*sid))
        }
        _ => (WebRtcPhase::Idle, None),
    };
    obj(vec![
        ("phase", sv(phase.as_str())),
        (
            "role",
            active
                .as_ref()
                .map(|(role, _, _)| sv(role))
                .unwrap_or(Value::Null),
        ),
        (
            "sessionId",
            session_id
                .map(|sid| sv(&sid.to_string()))
                .unwrap_or(Value::Null),
        ),
        // 方向口径:被控发 offer(持有屏幕轨),主控 answer。
        ("offerer", sv("host")),
    ])
}

/// 入站 remote_webrtc signal:已配对 + 活动会话对端 +
/// session_id 三重门控,方向复核(主控只收 offer、被控只
/// 收 answer,ICE/bye 双向),通过后以 remoteWebRtc* 事件
/// 交壳喂 PeerConnection。任何不符丢弃并上报,不影响
/// 会话与 JPEG 帧通道。
fn handle_remote_webrtc_signal(
    engine: &Engine,
    from_peer_id: &str,
    payload: &Value,
) -> Vec<Value> {
    let dropped = |message: String| {
        vec![remote_event(vec![
            ("type", sv("remoteWebRtcDropped")),
            ("peerId", sv(from_peer_id)),
            ("message", sv(&message)),
        ])]
    };
    let signal = match RemoteWebRtcSignal::from_payload(payload) {
        Ok(signal) => signal,
        Err(e) => return dropped(format!("bad remote_webrtc signal: {e}")),
    };
    if resolve_peer(engine, from_peer_id).is_err() {
        return dropped("remote_webrtc signal from unpaired peer".into());
    }
    let mut remote = lock(&engine.remote);
    let Some((role, peer_id, session_id)) = active_remote_session(&remote) else {
        return dropped("remote_webrtc signal without active session".into());
    };
    if peer_id != from_peer_id || session_id != signal.session_id() {
        return dropped("remote_webrtc signal session mismatch".into());
    }
    let direction_ok = match &signal {
        RemoteWebRtcSignal::Offer { .. } => role == "controller",
        RemoteWebRtcSignal::Answer { .. } => role == "host",
        _ => true,
    };
    if !direction_ok {
        return dropped(format!(
            "remote_webrtc {} from wrong role (host offers, controller answers)",
            signal.type_name()
        ));
    }
    remote.webrtc_phase.advance(&signal);
    remote.webrtc_session_id = Some(session_id);
    let mut pairs = vec![
        (
            "type",
            sv(match &signal {
                RemoteWebRtcSignal::Offer { .. } => "remoteWebRtcOffer",
                RemoteWebRtcSignal::Answer { .. } => "remoteWebRtcAnswer",
                RemoteWebRtcSignal::Ice { .. } => "remoteWebRtcIce",
                RemoteWebRtcSignal::IceComplete { .. } => "remoteWebRtcIceComplete",
                RemoteWebRtcSignal::Bye { .. } => "remoteWebRtcBye",
            }),
        ),
        ("peerId", sv(from_peer_id)),
        ("sessionId", sv(&session_id.to_string())),
        ("webrtcPhase", sv(remote.webrtc_phase.as_str())),
    ];
    match &signal {
        RemoteWebRtcSignal::Offer { sdp, .. } | RemoteWebRtcSignal::Answer { sdp, .. } => {
            pairs.push(("sdp", sv(sdp)));
        }
        RemoteWebRtcSignal::Ice {
            candidate,
            sdp_mid,
            sdp_mline_index,
            ..
        } => {
            pairs.push(("candidate", sv(candidate)));
            pairs.push((
                "sdpMid",
                sdp_mid.as_deref().map(sv).unwrap_or(Value::Null),
            ));
            pairs.push((
                "sdpMLineIndex",
                sdp_mline_index
                    .map(|i| iv(i as i64))
                    .unwrap_or(Value::Null),
            ));
        }
        RemoteWebRtcSignal::Bye { reason, .. } => {
            pairs.push((
                "reason",
                reason.as_deref().map(sv).unwrap_or(Value::Null),
            ));
        }
        RemoteWebRtcSignal::IceComplete { .. } => {}
    }
    vec![remote_event(pairs)]
}

/// 公网事件 JSON(module=remote,public=true 与已配对
/// 事件区分;type 以 public 前缀或复用 remote* 终态)。
fn public_event_json(engine: &Engine, remote: &RemoteFacade, event: &PublicEvent) -> Value {
    let target_wire = remote.public_controller.as_ref().map(|c| c.target().wire());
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
                permissions_json(pending.request.requested_permissions, pending.request.requested_capability),
            ),
            ("capability", sv(capability_str(pending.granted_capability))),
            ("permissions", permissions_json(pending.granted_permissions, pending.granted_capability)),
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
fn handle_public_signal(engine: &Engine, from: &str, payload: &Value, now: i64) -> Vec<Value> {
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
                    ("requestKey", sv(&p.request.request_id.to_string())),
                    ("peerName", sv(&p.request.controller_name)),
                    ("peerFingerprint", sv(&p.request.controller_fingerprint)),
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
    let revoked = remote.host.session_info().is_some_and(|s| s.unattended)
        && !remote.trusted.as_ref().is_some_and(|grant| {
            remote.host_peer_id.as_deref().is_some_and(|peer| grant.valid(engine, peer))
        });
    let host_out = if revoked {
        remote.trusted = None;
        remote.host.end_session(now)
    } else {
        remote.host.tick(now)
    };
    if let Some(peer_id) = remote.host_peer_id.clone() {
        remote.queue_messages(&peer_id, &host_out.send);
    }
    for e in &host_out.events {
        events.push(host_event_json(engine, &remote, e));
        if matches!(e, HostEvent::SessionEnded { .. } | HostEvent::RequestExpired { .. }) {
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
            ControllerEvent::SessionEnded { .. } | ControllerEvent::RequestTimedOut { .. }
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
        0x30 => 0x27,                              // 0
        0x0100_0000 => 0x29,                       // Escape
        0x0100_0001 => 0x2b,                       // Tab
        0x0100_0003 => 0x2a,                       // Backspace
        0x0100_0004 | 0x0100_0005 => 0x28,         // Return/Enter
        0x0100_0006 => 0x49,                       // Insert
        0x0100_0007 => 0x4c,                       // Delete
        0x0100_0010 => 0x4a,                       // Home
        0x0100_0011 => 0x4d,                       // End
        0x0100_0012 => 0x50,                       // Left
        0x0100_0013 => 0x52,                       // Up
        0x0100_0014 => 0x4f,                       // Right
        0x0100_0015 => 0x51,                       // Down
        0x0100_0016 => 0x4b,                       // PageUp
        0x0100_0017 => 0x4e,                       // PageDown
        0x0100_0020 => 0xe1, // Shift
        0x0100_0021 => 0xe0, // Control
        0x0100_0022 => 0xe3, // Meta
        0x0100_0023 => 0xe2, // Alt
        0x0100_0030..=0x0100_003b => 0x3a + (key - 0x0100_0030) as u32, // F1..F12
        0x20 => 0x2c,                              // Space
        0x2d => 0x2d,                              // -
        0x3d => 0x2e,                              // =
        0x5b => 0x2f,                              // [
        0x5d => 0x30,                              // ]
        0x5c => 0x31,                              // backslash
        0x3b => 0x33,                              // ;
        0x27 => 0x34,                              // '
        0x60 => 0x35,                              // `
        0x2c => 0x36,                              // ,
        0x2e => 0x37,                              // .
        0x2f => 0x38,                              // /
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
        Ok((
            coord_micro(v, "x", "xMicro")?,
            coord_micro(v, "y", "yMicro")?,
        ))
    };
    match kind {
        "pointerMove" | "mouseMove" | "move" => {
            let (x, y) = xy(v)?;
            Ok(InputEvent::MouseMove { display_id, x, y })
        }
        "pointerDown" | "mouseDown" | "buttonDown" | "pointerUp" | "mouseUp" | "buttonUp" => {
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
            let pressed = kind != "keyUp" && !matches!(v.get("pressed"), Some(Value::Bool(false)));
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
            sv(
                if host_session.is_some() || remote.host.pending_request().is_some() {
                    "host"
                } else if ctrl_session.is_some() || remote.controller.is_waiting() {
                    "controller"
                } else {
                    "idle"
                },
            ),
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
                    ("requestKey", sv(&p.request.request_id.to_string())),
                    (
                        "peerId",
                        remote
                            .host_peer_id
                            .as_ref()
                            .map(|id| sv(id))
                            .unwrap_or(Value::Null),
                    ),
                    ("peerName", sv(&p.request.controller_name)),
                    (
                        "peerFingerprint",
                        sv(&p.request.controller_fingerprint),
                    ),
                    ("safetyCode", sv(&p.safety_code)),
                    ("shortFingerprint", sv(&p.short_fingerprint)),
                    ("deadlineMs", iv(p.deadline_ms)),
                    (
                        "requestedCapability",
                        sv(capability_str(p.request.requested_capability)),
                    ),
                    (
                        "requestedPermissions",
                        permissions_json(p.request.requested_permissions, p.request.requested_capability),
                    ),
                    ("reason", sv(&p.request.reason)),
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
        ("media", remote.media_state_json()),
        ("webrtc", webrtc_state_json(remote)),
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
    if matches!(
        name,
        "mediaConfigure"
            | "mediaState"
            | "sendMediaFrame"
            | "sendCapturedFrame"
            | "receiveMediaFrame"
            | "pollMediaFrames"
            | "frameLatest"
            | "frameStop"
            | "requestKeyframe"
            | "sendQosFeedback"
            | "handleMediaControl"
    ) {
        return dispatch_remote_media(engine, name, v);
    }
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
        "trustedAccess" => trusted::configure(engine, v, now),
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
            cfg.allowed_permissions =
                parse_permissions(v.get("allowedPermissions").or_else(|| v.get("permissions"))).1;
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
            if remote.host.pending_request().is_some() || remote.host.session_info().is_some() {
                return Err(Error::Arg("remote host busy"));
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
            let to_peer = remote.host_peer_id.clone()
                .ok_or(Error::Arg("pending request peer unknown"))?;
            if peer_id.as_ref().is_some_and(|id| id != &to_peer)
                || resolve_peer(engine, &to_peer)?.0 != pending.request.controller_fingerprint
            {
                return Err(Error::Arg("remote respond peerId mismatch"));
            }
            // 数字 requestId 在旧 JSON 桥中可能被截断，额外传递十进制字符串。
            if let Some(key) = v.get("requestKey") {
                if key.as_str() != Some(pending.request.request_id.to_string().as_str()) {
                    return Err(Error::Arg("remote request changed"));
                }
            }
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
            let accepted = out.events.iter().any(|e| matches!(e, HostEvent::SessionStarted(_)));
            if !accepted {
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
                vec![("peerId", sv(&to_peer)), ("accepted", bv(accepted))],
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
            } else if remote.host.pending_request().is_some()
                && peer_id.as_ref().map_or(true, |id| remote.host_peer_id.as_ref() == Some(id))
            {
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
            let events = if is_remote_signal(payload) {
                handle_remote_signal(engine, from, payload, now)
            } else if payload.get("kind").and_then(|k| k.as_str())
                == Some(crate::remote_webrtc::SIGNAL_KIND)
            {
                handle_remote_webrtc_signal(engine, from, payload)
            } else {
                return Err(Error::Arg("not a remote signal payload"));
            };
            let mut remote = lock(&engine.remote);
            Ok(remote_outcome(engine, &mut remote, events, Vec::new()))
        }
        // ------------------------------------------------ WebRTC 真媒体轨信令
        // remote.webrtcOffer{sdp}(仅被控)/ webrtcAnswer{sdp}
        // (仅主控)/ webrtcIce{candidate,sdpMid?,sdpMLineIndex?}
        // / webrtcIceComplete / webrtcBye{reason?}:壳的
        // PeerConnection 产出经此回注,内核绑当前活动会话
        // session_id 后走已认证直连/中转通道投递;对端以
        // remoteWebRtc* 事件收到。无活动会话/角色不符报错,
        // 零字节上线。peerId 可选,给了必须等于会话对端。
        "webrtcOffer" | "webrtcAnswer" | "webrtcIce" | "webrtcIceComplete"
        | "webrtcBye" => {
            let mut remote = lock(&engine.remote);
            let (role, peer_id, session_id) = active_remote_session(&remote)
                .ok_or(Error::Arg("no active remote session for webrtc signal"))?;
            if let Some(want) = opt_str(v, "peerId") {
                if want != peer_id {
                    return Err(Error::Arg(
                        "remote webrtc peerId is not the active session peer",
                    ));
                }
            }
            let signal = match name {
                "webrtcOffer" => {
                    if role != "host" {
                        return Err(Error::Arg(
                            "only the host offers (controller answers)",
                        ));
                    }
                    RemoteWebRtcSignal::Offer {
                        session_id,
                        sdp: req_str(v, "sdp")?.to_string(),
                    }
                }
                "webrtcAnswer" => {
                    if role != "controller" {
                        return Err(Error::Arg(
                            "only the controller answers (host offers)",
                        ));
                    }
                    RemoteWebRtcSignal::Answer {
                        session_id,
                        sdp: req_str(v, "sdp")?.to_string(),
                    }
                }
                "webrtcIce" => RemoteWebRtcSignal::Ice {
                    session_id,
                    candidate: req_str(v, "candidate")?.to_string(),
                    sdp_mid: opt_str(v, "sdpMid").map(|m| m.to_string()),
                    sdp_mline_index: match v.get("sdpMLineIndex") {
                        None | Some(Value::Null) => None,
                        Some(x) => Some(
                            x.as_i64()
                                .and_then(|i| u16::try_from(i).ok())
                                .ok_or_else(arg_err)?,
                        ),
                    },
                },
                "webrtcIceComplete" => RemoteWebRtcSignal::IceComplete { session_id },
                _ => RemoteWebRtcSignal::Bye {
                    session_id,
                    reason: opt_str(v, "reason").map(|r| r.to_string()),
                },
            };
            let type_name = signal.type_name();
            remote.queue_webrtc(&peer_id, &signal)?;
            let webrtc = webrtc_state_json(&remote);
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![
                    ("peerId", sv(&peer_id)),
                    ("webrtcSignal", sv(type_name)),
                    ("webrtc", webrtc),
                ],
            ))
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
            let require_click = !matches!(v.get("requireClickConfirm"), Some(Value::Bool(false)));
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
            cfg.allowed_permissions =
                parse_permissions(v.get("allowedPermissions").or_else(|| v.get("permissions"))).1;
            remote.public_host.update_host_config(cfg)?;
            let (code, expires) = remote.public_host.issue_code(now)?;
            let mut extra = vec![
                ("publicId", sv(&remote.public_host.public_id().display())),
                ("publicIdWire", sv(&remote.public_host.public_id().wire())),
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
                    remote.public_alias =
                        Some(RendezvousClient::new(alias, RendezvousConfig::default())?);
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
                let out = remote.public_alias.as_mut().expect("alias present").stop();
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
            let (ctrl, dial_out) =
                PublicController::dial(engine.identity.clone(), target, &code, options, now)?;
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
            let paired_busy =
                remote.host.pending_request().is_some() || remote.host.session_info().is_some();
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
        rendezvous::Event::IceServers(ice) => obj(vec![
            ("type", sv("iceServers")),
            ("iceServers", ice.to_value()),
            ("ttl", iv(ice.ttl_secs)),
            ("expiresAt", iv(ice.expires_at_unix)),
            ("hasTurn", bv(ice.has_turn())),
            ("reason", opt_sv(&ice.reason)),
        ]),
    }
}

/// ICE 服务器集 outcome 字段(webrtc.iceServers 两模式共用形状):
/// iceServers 可直接喂 RTCConfiguration;hasTurn=false 时
/// reason 说明 TURN 为何不可用(空/仅 STUN,不伪造);
/// pending=true 表示刷新已触发/待重连,新集经 iceServers
/// 事件上报,壳可先用当前集建连或等事件再建。
fn ice_servers_fields(
    servers: &[rendezvous::IceServer],
    ttl_secs: i64,
    expires_at_unix: i64,
    reason: &Option<String>,
    pending: bool,
    rendezvous_connected: bool,
) -> Vec<(&'static str, Value)> {
    vec![
        (
            "iceServers",
            Value::Array(servers.iter().map(|s| s.to_value()).collect()),
        ),
        ("ttl", iv(ttl_secs)),
        ("expiresAt", iv(expires_at_unix)),
        (
            "hasTurn",
            bv(servers
                .iter()
                .any(|s| s.is_turn() && s.credential.is_some())),
        ),
        ("reason", opt_sv(reason)),
        ("pending", bv(pending)),
        ("rendezvousConnected", bv(rendezvous_connected)),
    ]
}

/// webrtc.iceServers(sans-IO):读 rendezvous 缓存;不新鲜时
/// 把刷新请求帧放进 outcome.frames,壳写 WS 后等
/// iceServers 事件(或稍后再调本方法)。forceRefresh 跳过
/// 请求最小间隔。无缓存回空 + reason(本模式不知中转 URL,
/// 不派生 STUN)。
fn dispatch_webrtc(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    match name {
        "iceServers" => {
            let now = now_of(v);
            let force = opt_bool(v, "forceRefresh");
            let mut client = lock(&engine.rendezvous);
            let connected = client.is_connected();
            let needs_refresh = client.ice_servers_needs_refresh(now);
            let frames = if needs_refresh || force {
                client.request_ice_servers(now, force).frames
            } else {
                Vec::new()
            };
            let cache = client.ice_servers().cloned();
            drop(client);
            let mut fields = match cache {
                Some(ice) => {
                    let remaining = ice.remaining_secs(now);
                    if ice.has_turn() && remaining <= 0 {
                        let stun_only: Vec<_> =
                            ice.servers.into_iter().filter(|s| !s.is_turn()).collect();
                        ice_servers_fields(
                            &stun_only,
                            0,
                            ice.expires_at_unix,
                            &Some("turn credential expired; refresh pending".to_string()),
                            true,
                            connected,
                        )
                    } else {
                        ice_servers_fields(
                            &ice.servers,
                            remaining.max(0),
                            ice.expires_at_unix,
                            &ice.reason,
                            needs_refresh,
                            connected,
                        )
                    }
                }
                None => ice_servers_fields(
                    &[],
                    0,
                    0,
                    &Some(if connected {
                        "turn credential not yet received from rendezvous".to_string()
                    } else {
                        "rendezvous not connected; turn credential unavailable".to_string()
                    }),
                    true,
                    connected,
                ),
            };
            fields.push(("frames", frames_json(&frames)));
            Ok(empty_outcome(fields))
        }
        _ => Err(Error::Arg("unknown webrtc method")),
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

// ------------------------------------------------------------ call
//
// 通话 facade:call.* 接 webrtc_bridge 通话状态机(与 Dart
// CallManager 同语义:单通话、45s 响铃、30s connecting、
// glare/busy/ICE 重启)。信令走已认证 sync 信封(CallOffer/
// Answer/Candidate/End,线协议零变更,不进离线邮箱):
// transport 模式经真节点活链路直投(Engine::send_call_
// envelope),outcome.transportRouted 如实标注是否投出,
// outgoing[] 只报本次信封壳不得再投递;sans-IO 模式
// outgoing[] 交壳经其 sync 通道投递(transportRouted=
// false),入站经 call.handleEnvelope 喂回。transport 模式
// 入站 Call* 在 pollEvents/tick drain 时拦截喂状态机,转
// module=call 事件,不再以 sync.call*Received 重复上报。
//
// 媒体本体在平台 PeerConnection(llwebrtc LlPeer / 平台
// WebRTC 栈,llcore 不链接 PC):状态机产出 actions[]
// (createPeerConnection/createOffer/createAnswer/
// setRemoteDescription/addIceCandidate/closePeerConnection,
// 带 generation 防迟到回调),壳执行后以 call.localOffer/
// localAnswer/localCandidate/iceState 回报;静音/关摄像头
// 是内核状态 + callMediaChanged 事件,壳据此开关本地轨
// (enabled=false)。无 RTP 轨的壳可用编码帧信封兜底:
// call.sendMediaFrame 把一帧已编码音/视频封成 LLCM 信封
// 并自动以 {kind:"call_media",frameBase64} 投通话对端
// (直连 DirectSignal/中转 signal),对端 route 解封出
// callMediaFrame 事件;call.receiveMediaFrame 为壳自备
// DataChannel 时的等价入口(序号/静音/关摄像头门控
// 在内核)。

/// 通话 facade 状态:桥状态机 + 媒体开关 + 帧序号。
struct CallFacade {
    bridge: WebRtcBridge,
    muted: bool,
    camera_off: bool,
    peer_id: Option<String>,
    call_id: Option<String>,
    video: bool,
    generation: Option<u64>,
    /// 进入 active 的时刻(通话时长 UI 用),ended/idle 清空。
    active_since_ms: Option<i64>,
    last_reason: Option<String>,
    media_seq: [u64; 2],
    media_recv_seq: [u64; 2],
    /// 最近收到媒体帧时刻(callMediaFrame 产出时更新;
    /// 壳据此判"已接通但没声音/画面"与真断流)。
    last_media_at_ms: Option<i64>,
    /// 本通通话累计收到媒体帧数(新通话清零,结束保留)。
    media_frames_received: u64,
    /// 占位响铃 offer 截止(generation, due_ms):壳在宽限
    /// 内回报真实 localOffer 则取消;到期仍无 SDP 时门面
    /// 自发空 SDP offer 让对方响铃(现壳只调 call.request,
    /// 从不回报 SDP,不发占位对方永远不响)。
    ring_offer_due: Option<(u64, i64)>,
    /// 占位接听 answer 截止,同上(call.respond accept)。
    ring_answer_due: Option<(u64, i64)>,
}

/// 占位响铃宽限:给有 PC 的壳留出生成真实 SDP 的时间。
const CALL_RING_GRACE_MS: i64 = 1_200;

impl CallFacade {
    fn new(device_id: &str) -> CallFacade {
        CallFacade {
            bridge: WebRtcBridge::new(device_id),
            muted: false,
            camera_off: false,
            peer_id: None,
            call_id: None,
            video: false,
            generation: None,
            active_since_ms: None,
            last_reason: None,
            media_seq: [0, 0],
            media_recv_seq: [0, 0],
            last_media_at_ms: None,
            media_frames_received: 0,
            ring_offer_due: None,
            ring_answer_due: None,
        }
    }

    fn state_str(&self) -> &'static str {
        match self.bridge.call_state() {
            CallState::Idle => "idle",
            CallState::Outgoing => "outgoing",
            CallState::Incoming => "incoming",
            CallState::Connecting => "connecting",
            CallState::Active => "active",
            CallState::Ended => "ended",
        }
    }

    /// 从状态机产出同步本地快照(peer/callId/generation/
    /// active 时刻/结束原因)。callId 只在 start/入站 offer
    /// 时已知,由调用方在推进前写入 pending_call_id 语义:
    /// 这里从 outgoing 信封与事件推导,推导不到保留旧值。
    fn absorb(&mut self, out: &webrtc_bridge::Outcome, now: i64) {
        for action in &out.actions {
            if let BridgeAction::CreatePeerConnection {
                purpose: Purpose::Call,
                generation,
                peer_id,
            } = action
            {
                self.generation = Some(*generation);
                self.peer_id = Some(peer_id.clone());
            }
        }
        for outgoing in &out.outgoing {
            if let BridgeOutgoing::SyncEnvelope { peer_id, envelope } = outgoing {
                self.peer_id = Some(peer_id.clone());
                match &envelope.payload {
                    Some(Payload::CallOffer(o)) => {
                        self.call_id = Some(o.call_id.clone());
                        self.video = o.video;
                    }
                    Some(Payload::CallAnswer(a)) => self.call_id = Some(a.call_id.clone()),
                    Some(Payload::CallCandidate(c)) => self.call_id = Some(c.call_id.clone()),
                    Some(Payload::CallEnd(e)) => self.call_id = Some(e.call_id.clone()),
                    _ => {}
                }
            }
        }
        for event in &out.events {
            if let BridgeEvent::CallStateChanged {
                state,
                peer_id,
                video,
                reason,
            } = event
            {
                if peer_id.is_some() {
                    self.peer_id = peer_id.clone();
                }
                self.video = *video;
                match state {
                    CallState::Active => {
                        if self.active_since_ms.is_none() {
                            self.active_since_ms = Some(now);
                        }
                    }
                    CallState::Ended => {
                        self.last_reason = reason.clone();
                        self.active_since_ms = None;
                        self.generation = None;
                        self.media_seq = [0, 0];
                        self.media_recv_seq = [0, 0];
                        self.ring_offer_due = None;
                        self.ring_answer_due = None;
                    }
                    CallState::Outgoing | CallState::Incoming => {
                        self.last_reason = None;
                        self.active_since_ms = None;
                        self.last_media_at_ms = None;
                        self.media_frames_received = 0;
                    }
                    _ => {}
                }
            }
        }
        if self.bridge.call_state() == CallState::Idle
            && out.events.iter().any(|e| {
                matches!(
                    e,
                    BridgeEvent::CallStateChanged {
                        state: CallState::Ended,
                        ..
                    }
                )
            })
        {
            // ended 后 peer/callId 保留供 state 查询展示
            // "与 X 通话已结束",下次 start/incoming 覆盖。
        }
    }
}

/// 通话阶段(壳 UI 直接展示):phase 英文枚举 +
/// phaseLabel 中文。ended 后 bridge 回 idle,靠保留的
/// callId+lastReason 区分"已结束"与从未通话。
fn call_phase(call: &CallFacade) -> (&'static str, &'static str) {
    match call.bridge.call_state() {
        CallState::Outgoing => ("calling", "呼叫中"),
        CallState::Incoming => ("ringing", "响铃"),
        CallState::Connecting => ("connecting", "连接中"),
        CallState::Active => ("connected", "已接通"),
        CallState::Ended => ("ended", "已结束"),
        CallState::Idle => {
            if call.call_id.is_some() && call.last_reason.is_some() {
                ("ended", "已结束")
            } else {
                ("idle", "空闲")
            }
        }
    }
}

fn call_state_json(call: &CallFacade) -> Value {
    let (phase, phase_label) = call_phase(call);
    obj(vec![
        ("state", sv(call.state_str())),
        ("phase", sv(phase)),
        ("phaseLabel", sv(phase_label)),
        (
            "lastMediaAtMs",
            call.last_media_at_ms.map(iv).unwrap_or(Value::Null),
        ),
        ("mediaFramesReceived", uv(call.media_frames_received)),
        ("peerId", opt_sv(&call.peer_id)),
        ("callId", opt_sv(&call.call_id)),
        ("video", bv(call.video)),
        ("muted", bv(call.muted)),
        ("cameraOff", bv(call.camera_off)),
        ("generation", call.generation.map(uv).unwrap_or(Value::Null)),
        (
            "activeSinceMs",
            call.active_since_ms.map(iv).unwrap_or(Value::Null),
        ),
        // 壳约定别名(与 activeSinceMs 同值)。
        (
            "startedAtMs",
            call.active_since_ms.map(iv).unwrap_or(Value::Null),
        ),
        ("lastReason", opt_sv(&call.last_reason)),
    ])
}

fn call_event_json(event: &BridgeEvent) -> Option<Value> {
    let pairs = match event {
        BridgeEvent::CallStateChanged {
            state,
            peer_id,
            video,
            reason,
        } => vec![
            ("type", sv("callStateChanged")),
            (
                "state",
                sv(match state {
                    CallState::Idle => "idle",
                    CallState::Outgoing => "outgoing",
                    CallState::Incoming => "incoming",
                    CallState::Connecting => "connecting",
                    CallState::Active => "active",
                    CallState::Ended => "ended",
                }),
            ),
            ("peerId", opt_sv(peer_id)),
            ("video", bv(*video)),
            ("reason", opt_sv(reason)),
        ],
        BridgeEvent::CallGlare {
            peer_id,
            kept_outgoing,
        } => vec![
            ("type", sv("callGlare")),
            ("peerId", sv(peer_id)),
            ("keptOutgoing", bv(*kept_outgoing)),
        ],
        BridgeEvent::CallIceRestarting { peer_id, attempt } => vec![
            ("type", sv("callIceRestarting")),
            ("peerId", sv(peer_id)),
            ("attempt", iv(*attempt as i64)),
        ],
        // 链路类事件不经 call facade 暴露(链路建链不在本批)。
        _ => return None,
    };
    let mut all = vec![("module", sv("call"))];
    all.extend(pairs);
    Some(obj(all))
}

fn bridge_action_json(action: &BridgeAction) -> Value {
    let purpose = |p: Purpose| match p {
        Purpose::Call => "call",
        Purpose::Link => "link",
    };
    match action {
        BridgeAction::CreatePeerConnection {
            peer_id,
            purpose: p,
            generation,
        } => obj(vec![
            ("type", sv("createPeerConnection")),
            ("peerId", sv(peer_id)),
            ("purpose", sv(purpose(*p))),
            ("generation", uv(*generation)),
        ]),
        BridgeAction::ClosePeerConnection {
            peer_id,
            purpose: p,
            generation,
        } => obj(vec![
            ("type", sv("closePeerConnection")),
            ("peerId", sv(peer_id)),
            ("purpose", sv(purpose(*p))),
            ("generation", uv(*generation)),
        ]),
        BridgeAction::CreateDataChannel {
            peer_id,
            generation,
            label,
            ordered,
        } => obj(vec![
            ("type", sv("createDataChannel")),
            ("peerId", sv(peer_id)),
            ("generation", uv(*generation)),
            ("label", sv(label)),
            ("ordered", bv(*ordered)),
        ]),
        BridgeAction::CloseDataChannel {
            peer_id,
            generation,
        } => obj(vec![
            ("type", sv("closeDataChannel")),
            ("peerId", sv(peer_id)),
            ("generation", uv(*generation)),
        ]),
        BridgeAction::SetRemoteDescription {
            peer_id,
            purpose: p,
            generation,
            kind,
            sdp,
        } => obj(vec![
            ("type", sv("setRemoteDescription")),
            ("peerId", sv(peer_id)),
            ("purpose", sv(purpose(*p))),
            ("generation", uv(*generation)),
            (
                "kind",
                sv(match kind {
                    SdpKind::Offer => "offer",
                    SdpKind::Answer => "answer",
                }),
            ),
            ("sdp", sv(sdp)),
        ]),
        BridgeAction::CreateOffer {
            peer_id,
            purpose: p,
            generation,
            ice_restart,
        } => obj(vec![
            ("type", sv("createOffer")),
            ("peerId", sv(peer_id)),
            ("purpose", sv(purpose(*p))),
            ("generation", uv(*generation)),
            ("iceRestart", bv(*ice_restart)),
        ]),
        BridgeAction::CreateAnswer {
            peer_id,
            purpose: p,
            generation,
        } => obj(vec![
            ("type", sv("createAnswer")),
            ("peerId", sv(peer_id)),
            ("purpose", sv(purpose(*p))),
            ("generation", uv(*generation)),
        ]),
        BridgeAction::AddIceCandidate {
            peer_id,
            purpose: p,
            generation,
            candidate,
        } => obj(vec![
            ("type", sv("addIceCandidate")),
            ("peerId", sv(peer_id)),
            ("purpose", sv(purpose(*p))),
            ("generation", uv(*generation)),
            ("candidate", sv(&candidate.candidate)),
            ("sdpMid", sv(&candidate.sdp_mid)),
            ("sdpMLineIndex", iv(candidate.sdp_mline_index)),
        ]),
    }
}

/// 通话 outcome:事件 + actions + outgoing 信封 + 状态快照。
/// transport 模式 outgoing 在此真投递(活链路),delivered
/// 逐条标注;transportRouted=全部投出(无 outgoing 为
/// true)。sans-IO 不投递,transportRouted=false(有
/// outgoing 时)表示壳须自行经 sync 通道投递 outgoing[]。
fn call_outcome(
    engine: &Engine,
    call: &mut CallFacade,
    out: webrtc_bridge::Outcome,
    now: i64,
    extra: Vec<(&str, Value)>,
) -> Value {
    call.absorb(&out, now);
    let mut outgoing = Vec::new();
    let mut signals = Vec::new();
    let mut frames = Vec::new();
    let mut all_delivered = true;
    for item in &out.outgoing {
        match item {
            BridgeOutgoing::SyncEnvelope { peer_id, envelope } => {
                // 双通道:活直连优先,无直连改走中转 signal
                // {kind:"call",envelopeBase64}(对端 drain 拦截
                // 喂桥);只投一条,避免重复响铃/重复 end。
                let delivered = match &engine.live {
                    Some(live) => {
                        live.node.send_call_envelope(peer_id, envelope)
                            || live
                                .node
                                .send_signal(
                                    peer_id,
                                    &obj(vec![
                                        ("kind", sv("call")),
                                        ("v", iv(1)),
                                        (
                                            "envelopeBase64",
                                            sv(&base64_encode(&envelope.encode())),
                                        ),
                                    ]),
                                )
                                .is_ok()
                    }
                    None => false,
                };
                if engine.live.is_some() {
                    if delivered {
                        if call.last_reason.as_deref() == Some("signal_undelivered") {
                            call.last_reason = None;
                        }
                    } else if call.last_reason.is_none() {
                        // 失败原因明确:信令没投出去(无直连且
                        // 中转未连),壳查 call.state 即知。
                        call.last_reason = Some("signal_undelivered".to_string());
                    }
                }
                if !delivered {
                    all_delivered = false;
                }
                outgoing.push(obj(vec![
                    ("peerId", sv(peer_id)),
                    ("envelopeBase64", sv(&base64_encode(&envelope.encode()))),
                    ("mailboxSafe", bv(false)),
                    ("delivered", bv(delivered)),
                ]));
            }
            BridgeOutgoing::RendezvousSignal { peer_id, payload } => {
                all_delivered = false;
                signals.push(obj(vec![("to", sv(peer_id)), ("payload", payload.clone())]));
            }
            BridgeOutgoing::DataChannelFrame {
                peer_id,
                generation,
                frame,
            } => {
                all_delivered = false;
                frames.push(obj(vec![
                    ("peerId", sv(peer_id)),
                    ("generation", uv(*generation)),
                    ("frameBase64", sv(&base64_encode(frame))),
                ]));
            }
        }
    }
    let mut events: Vec<Value> = out.events.iter().filter_map(call_event_json).collect();
    // 壳约定别名事件:incoming->callRequested(来电弹窗)、
    // active->callAccepted、ended->callEnded,与
    // callStateChanged 同批上报,壳任选其一消费。
    for event in &out.events {
        if let BridgeEvent::CallStateChanged {
            state,
            peer_id,
            video,
            reason,
        } = event
        {
            let alias = match state {
                CallState::Incoming => Some("callRequested"),
                CallState::Active => Some("callAccepted"),
                CallState::Ended => Some("callEnded"),
                _ => None,
            };
            if let Some(alias) = alias {
                events.push(obj(vec![
                    ("module", sv("call")),
                    ("type", sv(alias)),
                    ("peerId", opt_sv(peer_id)),
                    ("callId", opt_sv(&call.call_id)),
                    ("video", bv(*video)),
                    ("reason", opt_sv(reason)),
                ]));
            }
        }
    }
    let mut pairs = vec![
        ("ok", bv(true)),
        ("call", call_state_json(call)),
        ("state", sv(call.state_str())),
        (
            "actions",
            Value::Array(out.actions.iter().map(bridge_action_json).collect()),
        ),
        ("transportRouted", bv(all_delivered)),
        ("signals", Value::Array(signals)),
        ("dataChannelFrames", Value::Array(frames)),
    ];
    pairs.extend(extra);
    outcome(Value::Array(outgoing), Value::Array(events), pairs)
}

/// 已配对对端表刷新进桥(LinkAuth/路由依据;通话本身只
/// 认 peerId,刷新保证配对变更后不拿旧令牌)。
fn refresh_call_peers(engine: &Engine, call: &mut CallFacade) {
    if let Ok(peers) = peer_tokens(&engine_store(engine)) {
        for (peer_id, token) in peers {
            call.bridge.set_peer(peer_id, token);
        }
    }
}

/// 入站通话信封推进(transport drain 拦截与 sans-IO
/// call.handleEnvelope 共用):返回 module=call 事件,
/// 回应信封(busy/glare 等)在 transport 模式直接投递,
/// sans-IO 模式经 call_outcome 的 outgoing 交壳——此处
/// 只回事件的路径仅 transport 用,故回应直接投递并在
/// 投递失败时以 callSignalUndelivered 事件如实上报。
fn handle_call_envelope(
    engine: &Engine,
    from_peer_id: &str,
    envelope: &Envelope,
    now: i64,
) -> Vec<Value> {
    let mut call = lock(&engine.call);
    refresh_call_peers(engine, &mut call);
    // 入站 offer 的 callId/video 先记下(state 查询与
    // ended 展示用;absorb 只从 outgoing/事件推导)。
    if let Some(Payload::CallOffer(offer)) = &envelope.payload {
        if call.bridge.call_state() == CallState::Idle {
            call.call_id = Some(offer.call_id.clone());
            call.peer_id = Some(from_peer_id.to_string());
            call.video = offer.video;
        }
    }
    let out = match call.bridge.on_call_envelope(from_peer_id, envelope, now) {
        Ok(out) => out,
        Err(e) => {
            return vec![obj(vec![
                ("module", sv("call")),
                ("type", sv("callSignalDropped")),
                ("peerId", sv(from_peer_id)),
                ("message", sv(&format!("{e}"))),
            ])];
        }
    };
    let outcome = call_outcome(engine, &mut call, out, now, Vec::new());
    let mut events = outcome
        .get("events")
        .and_then(|e| e.as_array())
        .map(|a| a.to_vec())
        .unwrap_or_default();
    // actions 随事件流一并上报:transport drain 只有
    // events 通道,壳靠 callActions 事件执行建 PC/SRD 等。
    if let Some(actions) = outcome.get("actions").and_then(|a| a.as_array()) {
        if !actions.is_empty() {
            events.push(obj(vec![
                ("module", sv("call")),
                ("type", sv("callActions")),
                ("actions", Value::Array(actions.to_vec())),
            ]));
        }
    }
    if engine.live.is_some() && matches!(outcome.get("transportRouted"), Some(Value::Bool(false))) {
        events.push(obj(vec![
            ("module", sv("call")),
            ("type", sv("callSignalUndelivered")),
            ("peerId", sv(from_peer_id)),
            (
                "message",
                sv("call signaling reply could not be delivered (peer link down)"),
            ),
        ]));
    }
    events
}

fn call_tick(engine: &Engine, now: i64) -> Vec<Value> {
    let mut call = lock(&engine.call);
    let mut out = match call.bridge.tick(now) {
        Ok(out) => out,
        Err(_) => return Vec::new(),
    };
    // 占位响铃:宽限到期壳仍未回报真实 SDP,门面自发空
    // SDP offer/answer,对方才响铃/主叫才知已接听;真实
    // SDP 之后经 localOffer/localAnswer 替换重发(桥支持)。
    if let Some((generation, due)) = call.ring_offer_due {
        if now >= due {
            call.ring_offer_due = None;
            if call.bridge.call_state() == CallState::Outgoing {
                if let Ok(ring) = call.bridge.local_call_offer_ready(generation, "", now) {
                    out.extend(ring);
                }
            }
        }
    }
    if let Some((generation, due)) = call.ring_answer_due {
        if now >= due {
            call.ring_answer_due = None;
            if call.bridge.call_state() == CallState::Connecting {
                if let Ok(ring) = call.bridge.local_call_answer_ready(generation, "") {
                    out.extend(ring);
                }
            }
        }
    }
    if out.is_empty() {
        return Vec::new();
    }
    let outcome = call_outcome(engine, &mut call, out, now, Vec::new());
    let mut events = outcome
        .get("events")
        .and_then(|e| e.as_array())
        .map(|a| a.to_vec())
        .unwrap_or_default();
    if let Some(actions) = outcome.get("actions").and_then(|a| a.as_array()) {
        if !actions.is_empty() {
            events.push(obj(vec![
                ("module", sv("call")),
                ("type", sv("callActions")),
                ("actions", Value::Array(actions.to_vec())),
            ]));
        }
    }
    // sans-IO:tick 产出的信封(占位响铃/超时 end 等)经
    // callOutgoing 事件交壳投递,不丢。
    if engine.live.is_none() {
        if let Some(outgoing) = outcome.get("outgoing").and_then(|o| o.as_array()) {
            if !outgoing.is_empty() {
                events.push(obj(vec![
                    ("module", sv("call")),
                    ("type", sv("callOutgoing")),
                    ("outgoing", Value::Array(outgoing.to_vec())),
                ]));
            }
        }
    }
    if engine.live.is_some()
        && matches!(outcome.get("transportRouted"), Some(Value::Bool(false)))
        && outcome
            .get("outgoing")
            .and_then(|o| o.as_array())
            .map(|o| !o.is_empty())
            .unwrap_or(false)
    {
        events.push(obj(vec![
            ("module", sv("call")),
            ("type", sv("callSignalUndelivered")),
            (
                "peerId",
                call.peer_id.as_ref().map(|id| sv(id)).unwrap_or(Value::Null),
            ),
            ("reason", sv("signal_undelivered")),
            (
                "message",
                sv("call signaling could not be delivered (no direct link, rendezvous not connected)"),
            ),
        ]));
    }
    events
}

// ------------------------------------------------ 通话媒体帧信封 LLCM
//
// 无 RTP 轨时的编码帧兜底通道(内核经 call_media 信令
// 自动搬运,壳 DataChannel 搬运为兼容路径):
// magic "LLCM" + ver u8=1 + kind u8(1=audio,2=video) +
// flags u8(bit0=keyframe) + seq u64LE + timestampMs i64LE +
// width u16LE + height u16LE + codecLen u8 + codec UTF-8 +
// payload。生产路径优先平台 PC 的 RTP 轨(壳按 actions
// 建 PC 后媒体不经内核),本信封只做帧进出门控与序号。

const CALL_MEDIA_MAGIC: &[u8; 4] = b"LLCM";

/// 解封一帧 LLCM(call.receiveMediaFrame 与 route
/// kind=call_media 共用):状态/序号门控通过后产
/// callMediaFrame 事件并更新 lastMediaAtMs/
/// mediaFramesReceived。返回 (accepted, droppedReason,
/// events);信封格式坏返回 Err。
fn receive_call_media_frame(
    call: &mut CallFacade,
    frame: &[u8],
    now: i64,
) -> Result<(bool, Option<&'static str>, Vec<Value>)> {
    if frame.len() < 28 || &frame[0..4] != CALL_MEDIA_MAGIC || frame[4] != 1 {
        return Err(Error::Format("bad call media frame envelope"));
    }
    let kind_idx = match frame[5] {
        1 => 0usize,
        2 => 1usize,
        _ => return Err(Error::Format("bad call media kind")),
    };
    let keyframe = frame[6] & 1 == 1;
    let seq = u64::from_le_bytes(frame[7..15].try_into().unwrap());
    let timestamp_ms = i64::from_le_bytes(frame[15..23].try_into().unwrap());
    let width = u16::from_le_bytes(frame[23..25].try_into().unwrap());
    let height = u16::from_le_bytes(frame[25..27].try_into().unwrap());
    let codec_len = frame[27] as usize;
    if frame.len() < 28 + codec_len {
        return Err(Error::Format("call media frame truncated"));
    }
    let codec = String::from_utf8_lossy(&frame[28..28 + codec_len]).into_owned();
    let payload = &frame[28 + codec_len..];
    let state = call.bridge.call_state();
    let dropped = if !matches!(state, CallState::Connecting | CallState::Active) {
        Some("notInCall")
    } else if seq <= call.media_recv_seq[kind_idx] {
        Some("staleSequence")
    } else {
        None
    };
    if let Some(reason) = dropped {
        return Ok((false, Some(reason), Vec::new()));
    }
    call.media_recv_seq[kind_idx] = seq;
    call.last_media_at_ms = Some(now);
    call.media_frames_received += 1;
    let event = obj(vec![
        ("module", sv("call")),
        ("type", sv("callMediaFrame")),
        ("kind", sv(if kind_idx == 0 { "audio" } else { "video" })),
        ("codec", sv(&codec)),
        ("keyframe", bv(keyframe)),
        ("sequence", uv(seq)),
        ("timestampMs", iv(timestamp_ms)),
        ("width", iv(width as i64)),
        ("height", iv(height as i64)),
        ("payloadBase64", sv(&base64_encode(payload))),
        ("peerId", opt_sv(&call.peer_id)),
        ("callId", opt_sv(&call.call_id)),
    ]);
    Ok((true, None, vec![event]))
}

fn dispatch_call(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    let now = now_of(v);
    match name {
        "state" => {
            let call = lock(&engine.call);
            Ok(empty_outcome(vec![
                ("ok", bv(true)),
                ("call", call_state_json(&call)),
                ("state", sv(call.state_str())),
            ]))
        }
        "start" | "request" => {
            let peer_id = req_str(v, "peerId")?.to_string();
            // 未配对不发起(与 remote.request 同口径);失败
            // 原因写入 lastReason,壳查 call.state 明确可见。
            if let Err(e) = resolve_peer(engine, &peer_id) {
                let mut call = lock(&engine.call);
                call.peer_id = Some(peer_id.clone());
                call.last_reason = Some("peer_not_paired".to_string());
                return Err(e);
            }
            let video = opt_bool(v, "video");
            let call_id = opt_str(v, "callId")
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("call-{}-{:08x}", now, rand_of(v)));
            let peer_online = match v.get("peerOnline") {
                Some(Value::Bool(b)) => *b,
                _ => match &engine.live {
                    // 直连或中转任一可达即可发起(信令双通道)。
                    Some(live) => {
                        live.node.is_online(&peer_id) || live.node.rendezvous_connected()
                    }
                    // sans-IO 壳自备传输,默认按在线处理,
                    // 壳可用 peerOnline:false 提前失败。
                    None => true,
                },
            };
            let mut call = lock(&engine.call);
            refresh_call_peers(engine, &mut call);
            let mut out = match call
                .bridge
                .start_call(&peer_id, video, &call_id, peer_online)
            {
                Ok(out) => out,
                Err(e) => {
                    call.peer_id = Some(peer_id.clone());
                    call.call_id = Some(call_id.clone());
                    call.last_reason = Some(
                        if !peer_online {
                            "peer_offline"
                        } else {
                            "call_already_in_progress"
                        }
                        .to_string(),
                    );
                    return Err(e);
                }
            };
            call.call_id = Some(call_id.clone());
            call.peer_id = Some(peer_id.clone());
            call.video = video;
            call.muted = opt_bool(v, "muted");
            call.camera_off = !video || opt_bool(v, "cameraOff");
            // 壳已备 SDP 时立即发 offer;否则宽限后占位响铃
            // (call_tick),宽限内 localOffer 回报则取消占位。
            match opt_str(v, "sdp").filter(|s| !s.is_empty()) {
                Some(sdp) => {
                    if let Some(generation) = out.actions.iter().find_map(|a| match a {
                        BridgeAction::CreatePeerConnection { generation, .. } => {
                            Some(*generation)
                        }
                        _ => None,
                    }) {
                        if let Ok(offer) =
                            call.bridge.local_call_offer_ready(generation, sdp, now)
                        {
                            out.extend(offer);
                        }
                    }
                }
                None => {
                    if let Some(generation) = out.actions.iter().find_map(|a| match a {
                        BridgeAction::CreatePeerConnection { generation, .. } => {
                            Some(*generation)
                        }
                        _ => None,
                    }) {
                        call.ring_offer_due = Some((generation, now + CALL_RING_GRACE_MS));
                    }
                }
            }
            Ok(call_outcome(
                engine,
                &mut call,
                out,
                now,
                vec![("peerId", sv(&peer_id)), ("callId", sv(&call_id))],
            ))
        }
        "accept" | "answer" => {
            let mut call = lock(&engine.call);
            if call.bridge.call_state() != CallState::Incoming {
                call.last_reason = Some("no_incoming_call".to_string());
                return Err(Error::Arg("no incoming call to accept"));
            }
            let mut out = call.bridge.accept_call(now);
            let generation = out.actions.iter().find_map(|a| match a {
                BridgeAction::CreatePeerConnection { generation, .. } => Some(*generation),
                _ => None,
            });
            match opt_str(v, "sdp").filter(|s| !s.is_empty()) {
                Some(sdp) => {
                    if let Some(generation) = generation {
                        if let Ok(answer) =
                            call.bridge.local_call_answer_ready(generation, sdp)
                        {
                            out.extend(answer);
                        }
                    }
                }
                None => {
                    if let Some(generation) = generation {
                        call.ring_answer_due =
                            Some((generation, now + CALL_RING_GRACE_MS));
                    }
                }
            }
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "reject" => {
            let mut call = lock(&engine.call);
            if call.bridge.call_state() != CallState::Incoming {
                return Err(Error::Arg("no incoming call to reject"));
            }
            let out = call.bridge.reject_call()?;
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "respond" => {
            let accept = match v.get("accept") {
                Some(Value::Bool(b)) => *b,
                _ => return Err(arg_err()),
            };
            if accept {
                dispatch_call(engine, "accept", v)
            } else {
                dispatch_call(engine, "reject", v)
            }
        }
        "hangup" | "end" => {
            let mut call = lock(&engine.call);
            let had = call.bridge.call_state() != CallState::Idle;
            let out = call.bridge.hang_up()?;
            Ok(call_outcome(
                engine,
                &mut call,
                out,
                now,
                vec![("ended", bv(had))],
            ))
        }
        "setMuted" | "toggleMute" => {
            let mut call = lock(&engine.call);
            call.muted = if name == "toggleMute" {
                !call.muted
            } else {
                match v.get("muted") {
                    Some(Value::Bool(b)) => *b,
                    _ => return Err(arg_err()),
                }
            };
            let event = obj(vec![
                ("module", sv("call")),
                ("type", sv("callMediaChanged")),
                ("muted", bv(call.muted)),
                ("cameraOff", bv(call.camera_off)),
                ("peerId", opt_sv(&call.peer_id)),
                ("callId", opt_sv(&call.call_id)),
            ]);
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(vec![event]),
                vec![
                    ("ok", bv(true)),
                    ("call", call_state_json(&call)),
                    ("muted", bv(call.muted)),
                    ("cameraOff", bv(call.camera_off)),
                ],
            ))
        }
        "setCameraOff" | "setVideoEnabled" => {
            let mut call = lock(&engine.call);
            call.camera_off = if name == "setVideoEnabled" {
                match v.get("enabled") {
                    Some(Value::Bool(b)) => !*b,
                    _ => return Err(arg_err()),
                }
            } else {
                match v.get("cameraOff") {
                    Some(Value::Bool(b)) => *b,
                    _ => return Err(arg_err()),
                }
            };
            let event = obj(vec![
                ("module", sv("call")),
                ("type", sv("callMediaChanged")),
                ("muted", bv(call.muted)),
                ("cameraOff", bv(call.camera_off)),
                ("peerId", opt_sv(&call.peer_id)),
                ("callId", opt_sv(&call.call_id)),
            ]);
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(vec![event]),
                vec![
                    ("ok", bv(true)),
                    ("call", call_state_json(&call)),
                    ("muted", bv(call.muted)),
                    ("cameraOff", bv(call.camera_off)),
                ],
            ))
        }
        "localOffer" | "localOfferReady" => {
            let generation = req_i64(v, "generation")?.max(0) as u64;
            let sdp = req_str(v, "sdp")?;
            let mut call = lock(&engine.call);
            if !sdp.is_empty() {
                call.ring_offer_due = None;
            }
            let out = call.bridge.local_call_offer_ready(generation, sdp, now)?;
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "localAnswer" | "localAnswerReady" => {
            let generation = req_i64(v, "generation")?.max(0) as u64;
            let sdp = req_str(v, "sdp")?;
            let mut call = lock(&engine.call);
            if !sdp.is_empty() {
                call.ring_answer_due = None;
            }
            let out = call.bridge.local_call_answer_ready(generation, sdp)?;
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "localCandidate" => {
            let generation = req_i64(v, "generation")?.max(0) as u64;
            // candidate 可为字符串或 {candidate,sdpMid,sdpMLineIndex}。
            let (candidate, sdp_mid, sdp_mline_index) = match v.get("candidate") {
                Some(Value::Object(_)) => {
                    let c = v.get("candidate").unwrap();
                    (
                        opt_str(c, "candidate").unwrap_or("").to_string(),
                        opt_str(c, "sdpMid").unwrap_or("").to_string(),
                        opt_i64(c, "sdpMLineIndex", 0),
                    )
                }
                _ => (
                    opt_str(v, "candidate").unwrap_or("").to_string(),
                    opt_str(v, "sdpMid").unwrap_or("").to_string(),
                    opt_i64(v, "sdpMLineIndex", 0),
                ),
            };
            let mut call = lock(&engine.call);
            let out = call.bridge.local_call_candidate(
                generation,
                IceCandidate {
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                },
            )?;
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "iceState" => {
            let generation = req_i64(v, "generation")?.max(0) as u64;
            let state = match req_str(v, "state")? {
                "new" => IceState::New,
                "checking" => IceState::Checking,
                "connected" => IceState::Connected,
                "completed" => IceState::Completed,
                "disconnected" => IceState::Disconnected,
                "failed" => IceState::Failed,
                "closed" => IceState::Closed,
                _ => return Err(Error::Arg("unknown ice state")),
            };
            let mut call = lock(&engine.call);
            let out = call.bridge.on_call_ice_state(generation, state, now)?;
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "fail" => {
            let generation = req_i64(v, "generation")?.max(0) as u64;
            let reason = opt_str(v, "reason").unwrap_or("failed");
            let mut call = lock(&engine.call);
            let out = call.bridge.fail_call(generation, reason);
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "handleEnvelope" => {
            let from = req_str(v, "from")?.to_string();
            // 两种入参:envelopeBase64 原始信封,或结构化
            // {kind:"offer|answer|candidate|end",callId,...}
            // (壳从 sync.call*Received 事件字段直接转发)。
            let envelope = if let Some(b64) = opt_str(v, "envelopeBase64") {
                Envelope::decode(&base64_decode(b64)?)?
            } else {
                let call_id = req_str(v, "callId")?.to_string();
                let payload = match req_str(v, "kind")? {
                    "offer" => Payload::CallOffer(CallOffer {
                        call_id,
                        sdp: opt_str(v, "sdp").unwrap_or("").to_string(),
                        video: opt_bool(v, "video"),
                        present: 0,
                        unknown: Vec::new(),
                    }),
                    "answer" => Payload::CallAnswer(CallAnswer {
                        call_id,
                        sdp: opt_str(v, "sdp").unwrap_or("").to_string(),
                        accepted: !matches!(v.get("accepted"), Some(Value::Bool(false))),
                        present: 0,
                        unknown: Vec::new(),
                    }),
                    "candidate" => Payload::CallCandidate(CallCandidate {
                        call_id,
                        candidate: opt_str(v, "candidate").unwrap_or("").to_string(),
                        sdp_mid: opt_str(v, "sdpMid").unwrap_or("").to_string(),
                        sdp_mline_index: opt_i64(v, "sdpMLineIndex", 0) as i32,
                        present: 0,
                        unknown: Vec::new(),
                    }),
                    "end" => Payload::CallEnd(CallEnd {
                        call_id,
                        reason: opt_str(v, "reason").unwrap_or("hangup").to_string(),
                        present: 0,
                        unknown: Vec::new(),
                    }),
                    _ => return Err(Error::Arg("unknown call signal kind")),
                };
                Envelope {
                    id: String::new(),
                    payload: Some(payload),
                    present: 0,
                    unknown: Vec::new(),
                }
            };
            let mut call = lock(&engine.call);
            refresh_call_peers(engine, &mut call);
            if let Some(Payload::CallOffer(offer)) = &envelope.payload {
                if call.bridge.call_state() == CallState::Idle {
                    call.call_id = Some(offer.call_id.clone());
                    call.peer_id = Some(from.clone());
                    call.video = offer.video;
                }
            }
            let out = call.bridge.on_call_envelope(&from, &envelope, now)?;
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "tick" | "pollEvents" => {
            let mut call = lock(&engine.call);
            let out = call.bridge.tick(now)?;
            Ok(call_outcome(engine, &mut call, out, now, Vec::new()))
        }
        "sendMediaFrame" => {
            let kind_str = opt_str(v, "kind").unwrap_or("audio");
            let kind_idx = match kind_str {
                "audio" => 0usize,
                "video" => 1usize,
                _ => return Err(Error::Arg("call media kind must be audio|video")),
            };
            let payload = req_b64(v, "payloadBase64")?;
            if payload.is_empty() {
                return Err(Error::Arg("call media payload empty"));
            }
            let codec = opt_str(v, "codec")
                .filter(|s| !s.is_empty() && s.len() <= 32)
                .unwrap_or(if kind_idx == 0 { "opus" } else { "vp8" })
                .to_string();
            let mut call = lock(&engine.call);
            let state = call.bridge.call_state();
            let dropped = if !matches!(state, CallState::Connecting | CallState::Active) {
                Some("notInCall")
            } else if kind_idx == 0 && call.muted {
                Some("muted")
            } else if kind_idx == 1 && call.camera_off {
                Some("cameraOff")
            } else {
                None
            };
            if let Some(reason) = dropped {
                return Ok(empty_outcome(vec![
                    ("ok", bv(true)),
                    ("accepted", bv(false)),
                    ("droppedReason", sv(reason)),
                    ("call", call_state_json(&call)),
                ]));
            }
            call.media_seq[kind_idx] += 1;
            let seq = call.media_seq[kind_idx];
            let timestamp_ms = opt_i64(v, "timestampMs", now);
            let width = opt_i64(v, "width", 0).clamp(0, 65535) as u16;
            let height = opt_i64(v, "height", 0).clamp(0, 65535) as u16;
            let keyframe = opt_bool(v, "keyframe");
            let mut frame = Vec::with_capacity(28 + codec.len() + payload.len());
            frame.extend_from_slice(CALL_MEDIA_MAGIC);
            frame.push(1);
            frame.push((kind_idx + 1) as u8);
            frame.push(keyframe as u8);
            frame.extend_from_slice(&seq.to_le_bytes());
            frame.extend_from_slice(&timestamp_ms.to_le_bytes());
            frame.extend_from_slice(&width.to_le_bytes());
            frame.extend_from_slice(&height.to_le_bytes());
            frame.push(codec.len() as u8);
            frame.extend_from_slice(codec.as_bytes());
            frame.extend_from_slice(&payload);
            // LLCM 帧自动跨设备投递(壳无 DataChannel 时
            // 不再只回壳):{kind:"call_media",frameBase64}
            // 投通话对端,transport 直连优先/中转兜底;
            // sans-IO 经 signals[] 交壳路由(queued)。
            // frameBase64 仍回壳兼容 DataChannel 壳
            // (双通道对端靠 sequence 水位去重,二选一)。
            let peer_id = call.peer_id.clone();
            let (delivered, transport, signals) = match peer_id.as_deref() {
                Some(peer) => {
                    let payload = media_signal_payload("call_media", &frame);
                    match deliver_media_signal_live(engine, peer, &payload) {
                        Some("direct") => (true, "direct", Vec::new()),
                        Some("relay") => (true, "relay", Vec::new()),
                        Some(_) => (false, "undelivered", Vec::new()),
                        None => (
                            false,
                            "queued",
                            vec![obj(vec![("to", sv(peer)), ("payload", payload)])],
                        ),
                    }
                }
                None => (false, "undelivered", Vec::new()),
            };
            Ok(empty_outcome(vec![
                ("ok", bv(true)),
                ("accepted", bv(true)),
                ("kind", sv(kind_str)),
                ("codec", sv(&codec)),
                ("sequence", uv(seq)),
                ("keyframe", bv(keyframe)),
                ("frameBase64", sv(&base64_encode(&frame))),
                ("delivered", bv(delivered)),
                ("transport", sv(transport)),
                ("transportRouted", bv(delivered)),
                ("signals", Value::Array(signals)),
                (
                    "peerId",
                    peer_id.as_ref().map(|id| sv(id)).unwrap_or(Value::Null),
                ),
                ("call", call_state_json(&call)),
            ]))
        }
        "receiveMediaFrame" => {
            let frame = req_b64(v, "frameBase64")?;
            let mut call = lock(&engine.call);
            let (accepted, dropped_reason, events) =
                receive_call_media_frame(&mut call, &frame, now)?;
            let mut extra = vec![
                ("ok", bv(true)),
                ("accepted", bv(accepted)),
                ("call", call_state_json(&call)),
            ];
            if let Some(reason) = dropped_reason {
                extra.push(("droppedReason", sv(reason)));
            }
            Ok(outcome(
                Value::Array(Vec::new()),
                Value::Array(events),
                extra,
            ))
        }
        _ => Err(Error::Arg("unknown call method")),
    }
}

// ------------------------------------------------------------ remote 媒体帧
//
// 远控画面媒体帧进出 facade:remote_pipeline 的
// MediaSender(被控)/MediaReceiver(主控)接进 RemoteFacade,
// 与 remote.* 信令状态机共用同一授权会话(session_id 门控
// 在 pipeline 内,未授权/会话不符帧零字节上线/直接丢弃)。
// 传输:发送成功后分片自动经 remote_media 信令跨设备
// 投递(直连 DirectSignal 优先,无直连中转 signal,
// sans-IO 入队交壳),outcome.delivered/transport 如实
// 标注;壳自备 DataChannel/RTP 时 mediaFrames 仍回壳
// 二选一。编解码含静图 jpeg/png(mediaConfigure 选定,
// 每帧自包含恒关键帧,无硬编壳截屏直编即可出画面)。
//   被控:remote.sendMediaFrame(已编码帧注入,平台硬编/
//     libvpx 软编/jpeg 直编产出)或 remote.sendCapturedFrame
//     (原始 BGRA/RGBA/NV12 注入,内核直通封装,仅 raw
//     兜底/联调)-> 分片自动投递 + outcome.mediaFrames;
//     丢帧以 sent=false+droppedReason
//     如实回报(backpressure/fps_gate/waiting_keyframe/
//     codec_mismatch/raw_not_allowed/unauthorized 等),
//     policy{bitrateBps,fps,scaleDivisor,forceKeyframe}
//     供壳调编码器。
//   主控:remote_media 信令自动喂接收端(壳自备通道时
//     remote.receiveMediaFrame{frameBase64} 等价),完整帧
//     出 remoteMediaFrame 事件(payloadBase64 为编码载荷,
//     format=jpeg/png/vp8... 壳按此解码渲染)并入队,
//     remote.frameLatest/pollMediaFrames 拉取式取帧
//     (与事件二选一消费,勿重复渲染)。
//   反向控制:remote.requestKeyframe / sendQosFeedback
//     产出 frameBase64 壳经媒体通道反向发送,被控以
//     remote.handleMediaControl 喂回更新 policy。
// 编解码协商:remote.mediaConfigure{codec,allowRawFallback,
// width,height,maxFps} 设定协商结果(壳先经 llwebrtc
// capability/negotiate_codec 算好再下发;codec 可为
// vp8|vp9|av1|h264|h265|jpeg|png|raw,缺省 vp8 且不放
// 原始帧;双端须配同一 codec)。改配置会重建收发端并
// 要求下一帧关键帧(静图恒关键帧不受影响)。

/// 收集型 DataChannel:MediaSender 分片落进 Vec 交壳搬运,
/// bufferedAmount 由壳上报的通道积压注入(背压判定输入)。
struct CollectChannel {
    config: DataChannelConfig,
    frames: Vec<Vec<u8>>,
    buffered: usize,
}

impl DataChannel for CollectChannel {
    fn config(&self) -> &DataChannelConfig {
        &self.config
    }
    fn is_open(&self) -> bool {
        true
    }
    fn buffered_amount(&self) -> usize {
        self.buffered
    }
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.frames.push(frame.to_vec());
        Ok(())
    }
    fn try_recv(&mut self) -> Option<Vec<u8>> {
        None
    }
}

fn parse_video_codec(s: &str) -> Option<VideoCodec> {
    match s.to_ascii_lowercase().as_str() {
        "vp8" => Some(VideoCodec::Vp8),
        "vp9" => Some(VideoCodec::Vp9),
        "av1" => Some(VideoCodec::Av1),
        "h264" | "avc" => Some(VideoCodec::H264),
        "h265" | "hevc" => Some(VideoCodec::H265),
        _ => None,
    }
}

impl RemoteFacade {
    fn media_negotiated(&self) -> Option<NegotiatedCodec> {
        self.media_codec.map(|codec| NegotiatedCodec {
            codec,
            encode_hw: self.media_encode_hw,
            decode_hw: self.media_decode_hw,
        })
    }

    fn rebuild_media(&mut self) {
        self.media_sender = MediaSender::new(
            self.media_negotiated(),
            self.media_width.max(16),
            self.media_height.max(16),
            self.media_max_fps.max(1),
            BackpressureConfig::default(),
            self.media_allow_raw,
        )
        .ok();
        self.media_receiver = Some(MediaReceiver::new(
            self.media_negotiated(),
            self.media_allow_raw,
        ));
        if let Some(sender) = self.media_sender.as_mut() {
            sender.set_still_image(self.media_still);
        }
        if let Some(receiver) = self.media_receiver.as_mut() {
            receiver.set_still_image(self.media_still);
        }
        self.media_host_session_id = None;
        self.media_ctrl_session_id = None;
        self.media_in_queue.clear();
    }

    /// 把信令状态机的当前会话同步进媒体收发端授权:
    /// 被控会话(已配对 host 或公网 host)-> sender,
    /// 主控会话(已配对 controller 或公网 controller)->
    /// receiver;会话消失即 revoke(停发/拒收)。
    fn sync_media_sessions(&mut self) {
        if self.media_sender.is_none() || self.media_receiver.is_none() {
            self.rebuild_media();
        }
        let host_session = self
            .host
            .session_info()
            .or_else(|| self.public_host.session_info());
        match (&host_session, self.media_host_session_id) {
            (Some(session), Some(id)) if session.session_id == id => {}
            (Some(session), _) => {
                self.media_host_session_id = Some(session.session_id);
                if let Some(sender) = self.media_sender.as_mut() {
                    sender.authorize(session.clone());
                }
            }
            (None, Some(_)) => {
                self.media_host_session_id = None;
                if let Some(sender) = self.media_sender.as_mut() {
                    sender.revoke();
                }
            }
            (None, None) => {}
        }
        let ctrl_session = self.controller.session_info().or_else(|| {
            self.public_controller
                .as_ref()
                .and_then(|c| c.session_info())
        });
        match (&ctrl_session, self.media_ctrl_session_id) {
            (Some(session), Some(id)) if session.session_id == id => {}
            (Some(session), _) => {
                self.media_ctrl_session_id = Some(session.session_id);
                if let Some(receiver) = self.media_receiver.as_mut() {
                    receiver.authorize(session.clone());
                }
                self.media_in_queue.clear();
            }
            (None, Some(_)) => {
                self.media_ctrl_session_id = None;
                if let Some(receiver) = self.media_receiver.as_mut() {
                    receiver.revoke();
                }
                self.media_in_queue.clear();
            }
            (None, None) => {}
        }
    }

    fn media_state_json(&self) -> Value {
        let sender_stats = self.media_sender.as_ref().map(|s| s.stats());
        let receiver_stats = self.media_receiver.as_ref().map(|r| r.stats());
        let policy = self.media_sender.as_ref().map(|s| s.policy());
        obj(vec![
            (
                "codec",
                match (self.media_still, self.media_codec) {
                    (Some(still), _) => sv(still.as_str()),
                    (None, Some(c)) => sv(c.as_str()),
                    (None, None) => Value::Null,
                },
            ),
            ("allowRawFallback", bv(self.media_allow_raw)),
            ("width", iv(self.media_width as i64)),
            ("height", iv(self.media_height as i64)),
            ("maxFps", iv(self.media_max_fps as i64)),
            (
                "hostSessionId",
                self.media_host_session_id.map(uv).unwrap_or(Value::Null),
            ),
            (
                "controllerSessionId",
                self.media_ctrl_session_id.map(uv).unwrap_or(Value::Null),
            ),
            (
                "waitingKeyframe",
                bv(self
                    .media_sender
                    .as_ref()
                    .map(|s| s.waiting_keyframe())
                    .unwrap_or(true)),
            ),
            ("queuedFrames", iv(self.media_in_queue.len() as i64)),
            (
                "policy",
                policy
                    .map(|p| {
                        obj(vec![
                            ("bitrateBps", iv(p.bitrate_bps as i64)),
                            ("fps", iv(p.fps as i64)),
                            ("scaleDivisor", iv(p.scale_divisor as i64)),
                            ("forceKeyframe", bv(p.force_keyframe)),
                        ])
                    })
                    .unwrap_or(Value::Null),
            ),
            (
                "senderStats",
                sender_stats
                    .map(|s| {
                        obj(vec![
                            ("framesSent", uv(s.frames_sent)),
                            ("bytesSent", uv(s.bytes_sent)),
                            ("fragmentsSent", uv(s.fragments_sent)),
                            ("droppedUnauthorized", uv(s.dropped_unauthorized)),
                            ("droppedBackpressure", uv(s.dropped_backpressure)),
                            ("droppedFpsGate", uv(s.dropped_fps_gate)),
                            ("droppedWaitingKeyframe", uv(s.dropped_waiting_keyframe)),
                            ("droppedCodec", uv(s.dropped_codec)),
                            ("feedbackApplied", uv(s.feedback_applied)),
                            ("keyframeRequests", uv(s.keyframe_requests)),
                        ])
                    })
                    .unwrap_or(Value::Null),
            ),
            (
                "receiverStats",
                receiver_stats
                    .map(|s| {
                        obj(vec![
                            ("framesReceived", uv(s.frames_received)),
                            ("droppedUnauthorized", uv(s.dropped_unauthorized)),
                            ("droppedStaleSeq", uv(s.dropped_stale_seq)),
                            ("droppedCodec", uv(s.dropped_codec)),
                        ])
                    })
                    .unwrap_or(Value::Null),
            ),
        ])
    }
}

fn received_frame_json(frame: &ReceivedFrame) -> Value {
    // codec/format 同值:vp8|vp9|av1|h264|h265|jpeg|png|raw,
    // 壳按 format 选解码器(jpeg/png 直接图片解码渲染)。
    let codec = frame.payload_kind.as_str();
    let raw = frame.payload_kind == PayloadKind::RawBgra;
    obj(vec![
        ("sessionId", uv(frame.session_id)),
        ("codec", sv(codec)),
        ("raw", bv(raw)),
        ("keyframe", bv(frame.keyframe)),
        ("displayId", iv(frame.display_id as i64)),
        ("width", iv(frame.width as i64)),
        ("height", iv(frame.height as i64)),
        ("timestampMs", iv(frame.timestamp_ms)),
        ("sequence", uv(frame.sequence)),
        ("payloadBase64", sv(&base64_encode(&frame.payload))),
        // 壳约定别名(remote.frameLatest 形状)。
        ("dataBase64", sv(&base64_encode(&frame.payload))),
        ("format", sv(codec)),
        ("atMs", iv(frame.timestamp_ms)),
    ])
}

/// 喂一分片进远控媒体接收端(remote.receiveMediaFrame
/// 与 route kind=remote_media 共用):完整帧出
/// remoteMediaFrame 事件并入拉取队列(frameLatest/
/// pollMediaFrames)。返回 (accepted, droppedReason,
/// events);pendingFragment 为分片未齐非错误。
fn receive_remote_media_frame(
    remote: &mut RemoteFacade,
    frame: &[u8],
    now: i64,
) -> Result<(bool, Option<&'static str>, Vec<Value>)> {
    remote.sync_media_sessions();
    let receiver = remote
        .media_receiver
        .as_mut()
        .ok_or(Error::Arg("media receiver unavailable"))?;
    let result = receiver.on_message(frame, now)?;
    Ok(match result {
        ReceiveOutcome::Frame(received) => {
            let event = remote_event(vec![
                ("type", sv("remoteMediaFrame")),
                ("frame", received_frame_json(&received)),
            ]);
            remote.media_in_queue.push_back(received);
            // 拉取队列上限:主控不 poll 时丢最旧帧,
            // 不让内存随帧率无界增长(事件已上报)。
            while remote.media_in_queue.len() > 120 {
                remote.media_in_queue.pop_front();
            }
            (true, None, vec![event])
        }
        ReceiveOutcome::PendingFragment => (false, Some("pendingFragment"), Vec::new()),
        ReceiveOutcome::Dropped(reason) => (false, Some(reason.as_str()), Vec::new()),
    })
}

fn dispatch_remote_media(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    let now = now_of(v);
    let mut remote = lock(&engine.remote);
    match name {
        "mediaConfigure" => {
            if let Some(codec) = opt_str(v, "codec") {
                match codec.to_ascii_lowercase().as_str() {
                    "raw" | "none" => {
                        remote.media_codec = None;
                        remote.media_still = None;
                        remote.media_allow_raw = true;
                    }
                    // 静图模式:无硬编/无 DataChannel 时截屏
                    // 直编 jpeg/png,帧经信令自动跨设备投递。
                    "jpeg" | "jpg" => {
                        remote.media_codec = None;
                        remote.media_still = Some(PayloadKind::Jpeg);
                    }
                    "png" => {
                        remote.media_codec = None;
                        remote.media_still = Some(PayloadKind::Png);
                    }
                    _ => {
                        remote.media_still = None;
                        remote.media_codec =
                            Some(parse_video_codec(codec).ok_or(Error::Arg(
                                "unknown media codec (vp8|vp9|av1|h264|h265|jpeg|png|raw)",
                            ))?);
                    }
                }
            }
            if let Some(b) = v.get("allowRawFallback") {
                if let Value::Bool(b) = b {
                    remote.media_allow_raw = *b;
                }
            }
            if let Some(b) = v.get("encodeHw") {
                if let Value::Bool(b) = b {
                    remote.media_encode_hw = *b;
                }
            }
            if let Some(b) = v.get("decodeHw") {
                if let Value::Bool(b) = b {
                    remote.media_decode_hw = *b;
                }
            }
            remote.media_width =
                opt_i64(v, "width", remote.media_width as i64).clamp(16, 65535) as u32;
            remote.media_height =
                opt_i64(v, "height", remote.media_height as i64).clamp(16, 65535) as u32;
            remote.media_max_fps =
                opt_i64(v, "maxFps", remote.media_max_fps as i64).clamp(1, 240) as u32;
            remote.rebuild_media();
            remote.sync_media_sessions();
            let media = remote.media_state_json();
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("media", media)],
            ))
        }
        "mediaState" => {
            remote.sync_media_sessions();
            let media = remote.media_state_json();
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("media", media)],
            ))
        }
        "sendMediaFrame" | "sendCapturedFrame" => {
            remote.sync_media_sessions();
            let encoded = if name == "sendCapturedFrame" {
                let format = match opt_str(v, "format").unwrap_or("bgra") {
                    "bgra" | "bgra8888" => PixelFormat::Bgra8888,
                    "rgba" | "rgba8888" => PixelFormat::Rgba8888,
                    "nv12" => PixelFormat::Nv12,
                    _ => return Err(Error::Arg("unknown captured frame format")),
                };
                let width = opt_i64(v, "width", 0).clamp(0, 65535) as u32;
                let height = opt_i64(v, "height", 0).clamp(0, 65535) as u32;
                let stride = opt_i64(
                    v,
                    "stride",
                    if format == PixelFormat::Nv12 {
                        width as i64
                    } else {
                        width as i64 * 4
                    },
                )
                .clamp(0, i64::MAX) as u32;
                let captured = CapturedFrame {
                    display_id: opt_i64(v, "displayId", 0).clamp(0, 65535) as u16,
                    width,
                    height,
                    stride,
                    format,
                    timestamp_ms: opt_i64(v, "timestampMs", now),
                    sequence: opt_i64(v, "sequence", 0).max(0) as u64,
                    changed_permille: opt_i64(v, "changedPermille", 1000).clamp(0, 1000) as u32,
                    data: req_b64(v, "dataBase64")?,
                };
                let policy = remote
                    .media_sender
                    .as_ref()
                    .map(|s| s.policy())
                    .ok_or(Error::Arg("media sender unavailable"))?;
                PassthroughEncoder
                    .encode(&captured, &policy, true)?
                    .ok_or(Error::Arg("captured frame encode produced no frame"))?
            } else {
                let codec_str = opt_str(v, "codec").unwrap_or("");
                let payload_kind = match codec_str.to_ascii_lowercase().as_str() {
                    "raw" => PayloadKind::RawBgra,
                    "jpeg" | "jpg" => PayloadKind::Jpeg,
                    "png" => PayloadKind::Png,
                    "" => match (remote.media_still, remote.media_codec) {
                        (Some(still), _) => still,
                        (None, Some(c)) => PayloadKind::Bitstream(c),
                        (None, None) => PayloadKind::RawBgra,
                    },
                    _ => PayloadKind::Bitstream(parse_video_codec(codec_str).ok_or(
                        Error::Arg(
                            "unknown media codec (vp8|vp9|av1|h264|h265|jpeg|png|raw)",
                        ),
                    )?),
                };
                EncodedFrame {
                    payload_kind,
                    keyframe: opt_bool(v, "keyframe"),
                    display_id: opt_i64(v, "displayId", 0).clamp(0, 65535) as u16,
                    width: opt_i64(v, "width", remote.media_width as i64).clamp(0, 65535) as u32,
                    height: opt_i64(v, "height", remote.media_height as i64).clamp(0, 65535) as u32,
                    timestamp_ms: opt_i64(v, "timestampMs", now),
                    sequence: opt_i64(v, "sequence", 0).max(0) as u64,
                    payload: req_b64(v, "payloadBase64")?,
                }
            };
            if encoded.sequence == 0 {
                return Err(Error::Arg(
                    "media frame sequence must be >= 1 and monotonic",
                ));
            }
            let mut channel = CollectChannel {
                config: DataChannelConfig::media(),
                frames: Vec::new(),
                buffered: opt_i64(v, "bufferedAmount", 0).max(0) as usize,
            };
            let sender = remote
                .media_sender
                .as_mut()
                .ok_or(Error::Arg("media sender unavailable"))?;
            let result = sender.send_encoded(&mut channel, encoded, now)?;
            let (sent, dropped_reason, fragments, bytes) = match result {
                FrameSendOutcome::Sent { fragments, bytes } => (true, None, fragments, bytes),
                FrameSendOutcome::Dropped(reason) => (false, Some(reason.as_str()), 0, 0),
            };
            let media_frames: Vec<Value> = channel
                .frames
                .iter()
                .map(|f| obj(vec![("frameBase64", sv(&base64_encode(f)))]))
                .collect();
            // 分片自动跨设备投递(壳无 DataChannel 时帧
            // 不再只回壳):逐分片 {kind:"remote_media",
            // frameBase64} 投被控会话对端 host_peer_id,
            // transport 直连优先/中转兜底;sans-IO 入
            // outbox 由 remote_outcome 冲刷(frames[] 写
            // WS 或 signals[] 交壳路由),只保留最新一帧
            // 的分片排队,过期帧不积压。mediaFrames 仍
            // 回壳兼容 DataChannel 壳(双通道时对端靠
            // sequence 水位去重,壳应二选一)。
            let peer_id = remote.host_peer_id.clone();
            let (delivered, transport, fragments_delivered) = if !sent || channel.frames.is_empty()
            {
                (false, "none", 0usize)
            } else if let Some(peer) = peer_id.as_deref() {
                let payloads: Vec<Value> = channel
                    .frames
                    .iter()
                    .map(|f| media_signal_payload("remote_media", f))
                    .collect();
                if engine.live.is_some() {
                    let mut ok = 0usize;
                    let mut any_relay = false;
                    for payload in &payloads {
                        match deliver_media_signal_live(engine, peer, payload) {
                            Some("direct") => ok += 1,
                            Some("relay") => {
                                ok += 1;
                                any_relay = true;
                            }
                            _ => {}
                        }
                    }
                    let all = ok == payloads.len();
                    (
                        all,
                        if !all {
                            "undelivered"
                        } else if any_relay {
                            "relay"
                        } else {
                            "direct"
                        },
                        ok,
                    )
                } else {
                    remote.outbox.retain(|(to, payload, _)| {
                        !(to == peer
                            && payload.get("kind").and_then(|k| k.as_str())
                                == Some("remote_media"))
                    });
                    for payload in payloads {
                        remote.outbox.push((
                            peer.to_string(),
                            payload.clone(),
                            SignalChannel::Paired,
                        ));
                        remote.report_signals.push((peer.to_string(), payload));
                    }
                    (false, "queued", 0usize)
                }
            } else {
                // 有授权会话但无已配对对端 id(公网被控):
                // 本通道不覆盖,明示 undelivered 不假装。
                (false, "undelivered", 0usize)
            };
            let media = remote.media_state_json();
            let mut extra = vec![
                ("sent", bv(sent)),
                ("fragments", iv(fragments as i64)),
                ("bytes", iv(bytes as i64)),
                ("mediaFrames", Value::Array(media_frames)),
                ("delivered", bv(delivered)),
                ("transport", sv(transport)),
                ("fragmentsDelivered", iv(fragments_delivered as i64)),
                (
                    "peerId",
                    peer_id.as_ref().map(|id| sv(id)).unwrap_or(Value::Null),
                ),
                ("media", media),
            ];
            if let Some(reason) = dropped_reason {
                extra.push(("droppedReason", sv(reason)));
            }
            Ok(remote_outcome(engine, &mut remote, Vec::new(), extra))
        }
        "receiveMediaFrame" => {
            let frame = req_b64(v, "frameBase64")?;
            let (accepted, dropped_reason, events) =
                receive_remote_media_frame(&mut remote, &frame, now)?;
            let media = remote.media_state_json();
            let mut extra = vec![("accepted", bv(accepted)), ("media", media)];
            if let Some(reason) = dropped_reason {
                extra.push(("droppedReason", sv(reason)));
            }
            Ok(remote_outcome(engine, &mut remote, events, extra))
        }
        "pollMediaFrames" => {
            remote.sync_media_sessions();
            let max = opt_i64(v, "max", 30).clamp(1, 120) as usize;
            let mut frames = Vec::new();
            while frames.len() < max {
                match remote.media_in_queue.pop_front() {
                    Some(frame) => frames.push(received_frame_json(&frame)),
                    None => break,
                }
            }
            let media = remote.media_state_json();
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("mediaFrames", Value::Array(frames)), ("media", media)],
            ))
        }
        "frameLatest" => {
            // 壳约定拉取式最新帧:排空队列只回最新一帧,
            // 无帧 frame=null 不是错误。
            remote.sync_media_sessions();
            let latest = remote.media_in_queue.drain(..).last();
            let media = remote.media_state_json();
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![
                    (
                        "frame",
                        latest
                            .as_ref()
                            .map(received_frame_json)
                            .unwrap_or(Value::Null),
                    ),
                    ("media", media),
                ],
            ))
        }
        "frameStop" => {
            remote.media_in_queue.clear();
            let media = remote.media_state_json();
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("stopped", bv(true)), ("media", media)],
            ))
        }
        "requestKeyframe" => {
            remote.sync_media_sessions();
            let receiver = remote
                .media_receiver
                .as_ref()
                .ok_or(Error::Arg("media receiver unavailable"))?;
            let bytes = receiver.make_keyframe_request()?;
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("frameBase64", sv(&base64_encode(&bytes)))],
            ))
        }
        "sendQosFeedback" => {
            remote.sync_media_sessions();
            let sample = QosSample {
                rtt_ms: opt_i64(v, "rttMs", 0).clamp(0, u32::MAX as i64) as u32,
                loss_permille: opt_i64(v, "lossPermille", 0).clamp(0, 1000) as u32,
                encode_ms: opt_i64(v, "encodeMs", 0).clamp(0, u32::MAX as i64) as u32,
                queued_frames: opt_i64(v, "queuedFrames", 0).clamp(0, u32::MAX as i64) as u32,
                changed_permille: opt_i64(v, "changedPermille", 0).clamp(0, 1000) as u32,
            };
            let receiver = remote
                .media_receiver
                .as_ref()
                .ok_or(Error::Arg("media receiver unavailable"))?;
            let bytes = receiver.make_qos_feedback(sample)?;
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("frameBase64", sv(&base64_encode(&bytes)))],
            ))
        }
        "handleMediaControl" => {
            remote.sync_media_sessions();
            let frame = req_b64(v, "frameBase64")?;
            let sender = remote
                .media_sender
                .as_mut()
                .ok_or(Error::Arg("media sender unavailable"))?;
            let policy = sender.on_control_message(&frame, now)?;
            let media = remote.media_state_json();
            Ok(remote_outcome(
                engine,
                &mut remote,
                Vec::new(),
                vec![("applied", bv(policy.is_some())), ("media", media)],
            ))
        }
        _ => Err(Error::Arg("unknown remote media method")),
    }
}

// ------------------------------------------------------------ backup
//
// 备份恢复 facade:backup.* 与 Dart BackupManager 同格式
// (zip{ littlelaw.db, identity.crt/key/json } 经 LLBK
// 口令加密,旧备份可互恢复),校验口径对齐并加强:
// 白名单条目/重名/符号链接/zip 炸弹上限/CRC、身份三件套
// 齐全、证书 CN 含 deviceId、且私钥与证书数学配对(Dart
// 未验)、db SQLite 头+页大小+quick_check(暂存后)。
//
// 恢复语义(重启提示):默认 mode="onRestart"——校验解包
// 暂存到 <dataDir>/tmp/restore_<tag> 并写 restore-pending
// 标记,outcome.restartRequired=true,壳提示用户重启;
// 下次 llcore_engine_create 在加载身份/打开 DB 之前自动
// 原子应用(快照回滚目录+INCOMPLETE 崩溃标记、清 wal/shm、
// 身份先 db 后 rename、落位复检,失败自动回滚旧数据),
// 结果经 engine.info.restore / backup.state.lastRestore
// 上报。mode="immediate" 仅 sans-IO 模式可用(transport
// 真节点运行中拒绝,避免换掉正在用的 DB):立即换文件并
// 毒化本引擎(后续调用除 engine.info/backup.state 外一律
// 报错 restart required),壳须随即退出进程。校验失败
// (口令错/包损坏/内容不全)在动现有数据之前以
// outcome{ok:false,error,restartRequired:false} 返回
// 详细原因,不抛 C ABI 错误码丢信息。

const BACKUP_FILES: [&str; 4] = [
    "littlelaw.db",
    "identity.crt",
    "identity.key",
    "identity.json",
];
const BACKUP_IDENTITY_FILES: [&str; 3] = ["identity.crt", "identity.key", "identity.json"];
const BACKUP_DB_SIDECARS: [&str; 2] = ["littlelaw.db-wal", "littlelaw.db-shm"];
const BACKUP_MAX_ENTRIES: usize = 16;
const BACKUP_MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const BACKUP_MAX_IDENTITY_BYTES: u64 = 256 * 1024;
const BACKUP_PENDING_MARKER: &str = "restore-pending.json";

#[derive(Clone)]
struct RestoreStatus {
    applied: bool,
    rolled_back: bool,
    device_id: Option<String>,
    message: String,
    at_ms: i64,
}

fn restore_status_json(status: &RestoreStatus) -> Value {
    obj(vec![
        ("applied", bv(status.applied)),
        ("rolledBack", bv(status.rolled_back)),
        ("deviceId", opt_sv(&status.device_id)),
        ("message", sv(&status.message)),
        ("atMs", iv(status.at_ms)),
    ])
}

fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    let mut crc = 0xFFFF_FFFFu32;
    for b in bytes {
        crc = TABLE[((crc ^ *b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// zip 写出(stored 无压缩;Dart ZipDecoder/标准 unzip 均可
/// 读,备份本体已有 LLBK 加密,压缩收益不抵复杂度)。
fn zip_write_stored(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0x21u16.to_le_bytes()); // mod date 1980-01-01
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
                                                        // external attrs:普通文件 0644。
        central.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

/// zip 白名单解包:只接受 BACKUP_FILES 四个普通文件条目
/// (stored/deflate),其余一律拒绝并给详细原因。目录条目
/// 容忍跳过(其它工具可能添加),但冒充白名单名拒绝。
fn zip_read_whitelist(zip: &[u8]) -> std::result::Result<Vec<(String, Vec<u8>)>, String> {
    let u16le = |b: &[u8], at: usize| -> Option<u16> {
        b.get(at..at + 2)
            .map(|s| u16::from_le_bytes(s.try_into().unwrap()))
    };
    let u32le = |b: &[u8], at: usize| -> Option<u32> {
        b.get(at..at + 4)
            .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
    };
    // 定位 EOCD(尾部扫描,容忍 zip 注释)。
    let scan_from = zip.len().saturating_sub(22 + 65535);
    let mut eocd = None;
    for i in (scan_from..=zip.len().saturating_sub(22)).rev() {
        if u32le(zip, i) == Some(0x0605_4B50) {
            eocd = Some(i);
            break;
        }
    }
    let eocd = eocd.ok_or("备份包损坏:找不到 zip 目录")?;
    let entries = u16le(zip, eocd + 10).ok_or("备份包损坏")? as usize;
    let cd_size = u32le(zip, eocd + 12).ok_or("备份包损坏")? as usize;
    let cd_offset = u32le(zip, eocd + 16).ok_or("备份包损坏")? as usize;
    if entries > BACKUP_MAX_ENTRIES {
        return Err("备份条目过多,已取消恢复".into());
    }
    if cd_offset
        .checked_add(cd_size)
        .map_or(true, |end| end > zip.len())
    {
        return Err("备份包损坏:zip 目录越界".into());
    }
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total: u64 = 0;
    let mut at = cd_offset;
    for _ in 0..entries {
        if u32le(zip, at) != Some(0x0201_4B50) {
            return Err("备份包损坏:zip 中央目录异常".into());
        }
        let flags = u16le(zip, at + 8).unwrap_or(0);
        let method = u16le(zip, at + 10).unwrap_or(0);
        let crc = u32le(zip, at + 16).unwrap_or(0);
        let comp_size = u32le(zip, at + 20).unwrap_or(0) as usize;
        let uncomp_size = u32le(zip, at + 24).unwrap_or(0);
        let name_len = u16le(zip, at + 28).unwrap_or(0) as usize;
        let extra_len = u16le(zip, at + 30).unwrap_or(0) as usize;
        let comment_len = u16le(zip, at + 32).unwrap_or(0) as usize;
        let external_attrs = u32le(zip, at + 38).unwrap_or(0);
        let local_offset = u32le(zip, at + 42).unwrap_or(0) as usize;
        let name_bytes = zip
            .get(at + 46..at + 46 + name_len)
            .ok_or("备份包损坏:条目名越界")?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        at += 46 + name_len + extra_len + comment_len;

        if name.ends_with('/') {
            if BACKUP_FILES.contains(&name.trim_end_matches('/')) {
                return Err("备份条目类型异常,已取消恢复".into());
            }
            continue;
        }
        if flags & 0x1 != 0 {
            return Err("备份条目被加密,已取消恢复".into());
        }
        if !BACKUP_FILES.contains(&name.as_str()) {
            return Err(format!("备份中包含不认识的条目 \"{name}\",已取消恢复"));
        }
        if files.iter().any(|(n, _)| n == &name) {
            return Err("备份中包含重名条目,已取消恢复".into());
        }
        let unix_mode = external_attrs >> 16;
        if unix_mode != 0 {
            let file_type = unix_mode & 0o170000;
            if file_type == 0o120000 {
                return Err("备份中包含符号链接条目,已取消恢复".into());
            }
            if file_type != 0 && file_type != 0o100000 {
                return Err("备份条目类型异常,已取消恢复".into());
            }
        }
        if uncomp_size == 0xFFFF_FFFF || comp_size == 0xFFFF_FFFF {
            return Err("备份包为 zip64 格式,不支持恢复".into());
        }
        if BACKUP_IDENTITY_FILES.contains(&name.as_str())
            && uncomp_size as u64 > BACKUP_MAX_IDENTITY_BYTES
        {
            return Err("备份中身份文件过大,已取消恢复".into());
        }
        total += uncomp_size as u64;
        if total > BACKUP_MAX_TOTAL_BYTES {
            return Err("备份解压后过大,已取消恢复".into());
        }
        // 本地头定位数据区,本地名须与中央目录一致。
        if u32le(zip, local_offset) != Some(0x0403_4B50) {
            return Err("备份包损坏:本地文件头异常".into());
        }
        let local_name_len = u16le(zip, local_offset + 26).unwrap_or(0) as usize;
        let local_extra_len = u16le(zip, local_offset + 28).unwrap_or(0) as usize;
        let local_name = zip
            .get(local_offset + 30..local_offset + 30 + local_name_len)
            .ok_or("备份包损坏:本地条目名越界")?;
        if local_name != name_bytes {
            return Err("备份包损坏:条目名不一致".into());
        }
        let data_at = local_offset + 30 + local_name_len + local_extra_len;
        let comp = zip
            .get(data_at..data_at + comp_size)
            .ok_or("备份包损坏:条目数据越界")?;
        let data = match method {
            0 => comp.to_vec(),
            8 => {
                use std::io::Read;
                let mut decoder = flate2::read::DeflateDecoder::new(comp);
                let mut buf = Vec::new();
                let limit = (BACKUP_MAX_TOTAL_BYTES + 1).min(uncomp_size as u64 + 1);
                decoder
                    .by_ref()
                    .take(limit)
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("备份解压失败:{e}"))?;
                buf
            }
            _ => return Err(format!("备份条目压缩方式不支持(method={method})")),
        };
        if data.len() as u64 != uncomp_size as u64 {
            return Err("备份包损坏:条目大小与声明不符".into());
        }
        if crc32(&data) != crc {
            return Err("备份包损坏:条目 CRC 校验失败".into());
        }
        files.push((name, data));
    }
    let missing: Vec<&str> = BACKUP_FILES
        .iter()
        .filter(|name| !files.iter().any(|(n, _)| n == *name))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "备份内容不完整(缺 {}),已取消恢复",
            missing.join(", ")
        ));
    }
    Ok(files)
}

struct BackupContents {
    files: Vec<(String, Vec<u8>)>,
    device_id: String,
    device_name: String,
    fingerprint: String,
}

fn backup_file<'a>(files: &'a [(String, Vec<u8>)], name: &str) -> &'a [u8] {
    files
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, d)| d.as_slice())
        .unwrap_or(&[])
}

fn sqlite_header_ok(db: &[u8]) -> bool {
    if db.len() < 100 || &db[0..16] != b"SQLite format 3\0" {
        return false;
    }
    let page_size = u16::from_be_bytes([db[16], db[17]]) as usize;
    let page_size = if page_size == 1 { 65536 } else { page_size };
    page_size >= 512 && page_size.is_power_of_two() && db.len() % page_size == 0
}

/// 内容校验(不落盘):db 头、身份元数据、证书/私钥配对。
fn validate_backup_contents(
    files: Vec<(String, Vec<u8>)>,
) -> std::result::Result<BackupContents, String> {
    if !sqlite_header_ok(backup_file(&files, "littlelaw.db")) {
        return Err("备份中的消息库文件损坏,已取消恢复".into());
    }
    let meta_raw = std::str::from_utf8(backup_file(&files, "identity.json"))
        .map_err(|_| "备份中的身份元数据损坏,已取消恢复".to_string())?;
    let meta =
        json::parse(meta_raw).map_err(|_| "备份中的身份元数据损坏,已取消恢复".to_string())?;
    let device_id = opt_str(&meta, "deviceId").unwrap_or("").to_string();
    let device_name = opt_str(&meta, "deviceName").unwrap_or("").to_string();
    if device_id.is_empty() || device_name.is_empty() {
        return Err("备份中的身份元数据不完整,已取消恢复".into());
    }
    let cert_pem = std::str::from_utf8(backup_file(&files, "identity.crt"))
        .map_err(|_| "备份中的身份证书损坏,已取消恢复".to_string())?;
    let der =
        der_of_cert_pem(cert_pem).map_err(|_| "备份中的身份证书损坏,已取消恢复".to_string())?;
    let fingerprint = fingerprint_of_cert_pem(cert_pem)
        .map_err(|_| "备份中的身份证书损坏,已取消恢复".to_string())?;
    if !der
        .windows(device_id.len())
        .any(|w| w == device_id.as_bytes())
    {
        return Err("备份中证书与身份元数据不一致,已取消恢复".into());
    }
    let key_pem = std::str::from_utf8(backup_file(&files, "identity.key"))
        .map_err(|_| "备份中的身份私钥损坏,已取消恢复".to_string())?;
    let scalar =
        key_pem_parse(key_pem).map_err(|_| "备份中的身份私钥损坏,已取消恢复".to_string())?;
    // 私钥与证书数学配对(Dart 未验,此处补上:不配对的
    // 备份重启后必然全失联,必须在动现有数据前拒绝)。
    let cert_pub = public_point65_of_cert_der(&der)
        .map_err(|_| "备份中的身份证书损坏,已取消恢复".to_string())?;
    match llcrypto::p256_public_from_scalar(&scalar) {
        Some(point) if point == cert_pub => {}
        _ => return Err("备份中私钥与证书不配对,已取消恢复".into()),
    }
    Ok(BackupContents {
        files,
        device_id,
        device_name,
        fingerprint,
    })
}

/// 目录校验(暂存后/落位后/回滚后):四文件齐全+内容校验
/// +db quick_check(只读打开,不写不迁移)。
fn validate_backup_dir(dir: &Path) -> std::result::Result<BackupContents, String> {
    let mut files = Vec::new();
    for name in BACKUP_FILES {
        let data =
            std::fs::read(dir.join(name)).map_err(|e| format!("备份文件 {name} 读取失败:{e}"))?;
        files.push((name.to_string(), data));
    }
    let contents = validate_backup_contents(files)?;
    let conn = rusqlite::Connection::open_with_flags(
        dir.join("littlelaw.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("备份中的消息库打不开:{e}"))?;
    let verdict: std::result::Result<String, _> =
        conn.query_row("PRAGMA quick_check", [], |row| row.get(0));
    match verdict {
        Ok(v) if v == "ok" => Ok(contents),
        Ok(v) => Err(format!("备份中的消息库完整性校验失败:{v}")),
        Err(e) => Err(format!("备份中的消息库完整性校验失败:{e}")),
    }
}

fn backup_tag() -> String {
    let mut bytes = [0u8; 6];
    if llcrypto::random_bytes(&mut bytes) {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    } else {
        format!("{:012x}", now_ms() as u64 & 0xFFFF_FFFF_FFFF)
    }
}

fn stage_backup(
    data_dir: &Path,
    contents: &BackupContents,
) -> std::result::Result<PathBuf, String> {
    let tmp_area = data_dir.join("tmp");
    std::fs::create_dir_all(&tmp_area).map_err(|e| format!("创建暂存目录失败:{e}"))?;
    let staging = tmp_area.join(format!("restore_{}", backup_tag()));
    std::fs::create_dir_all(&staging).map_err(|e| format!("创建暂存目录失败:{e}"))?;
    for (name, data) in &contents.files {
        let path = staging.join(name);
        std::fs::write(&path, data).map_err(|e| format!("暂存 {name} 失败:{e}"))?;
        // 私钥落盘即收紧权限(Unix)。
        #[cfg(unix)]
        if name == "identity.key" {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(staging)
}

struct RestoreApplyOutcome {
    applied: bool,
    rolled_back: bool,
    keep_staging: bool,
    message: String,
}

/// 原子应用暂存恢复:快照现有文件到 staging/rollback
/// (INCOMPLETE 崩溃标记)→ 清 wal/shm → 身份先、db 后
/// rename 落位 → 复检;任一步失败用快照回滚。调用方
/// 保证此时无引擎在用 dataDir 的 DB(启动期/毒化后)。
fn apply_staged_restore(data_dir: &Path, staging: &Path) -> RestoreApplyOutcome {
    let rollback = staging.join("rollback");
    let fail = |message: String, rolled_back: bool, keep_staging: bool| RestoreApplyOutcome {
        applied: false,
        rolled_back,
        keep_staging,
        message,
    };
    if let Err(e) = std::fs::create_dir_all(&rollback) {
        return fail(format!("创建回滚目录失败:{e}"), false, false);
    }
    let _ = std::fs::write(rollback.join("INCOMPLETE"), "restore in progress");
    let mut existed: Vec<&str> = Vec::new();
    for name in BACKUP_FILES.iter().chain(BACKUP_DB_SIDECARS.iter()) {
        let src = data_dir.join(name);
        if src.exists() {
            if let Err(e) = std::fs::copy(&src, rollback.join(name)) {
                // 快照未完成:原文件未被触碰,不回滚。
                let _ = std::fs::remove_file(rollback.join("INCOMPLETE"));
                return fail(
                    format!("快照现有数据失败({name}:{e}),原数据未被修改"),
                    false,
                    false,
                );
            }
            existed.push(name);
        }
    }
    let swap = (|| -> std::result::Result<(), String> {
        for name in BACKUP_DB_SIDECARS {
            let sidecar = data_dir.join(name);
            if sidecar.exists() {
                std::fs::remove_file(&sidecar).map_err(|e| format!("清理旧 {name} 失败:{e}"))?;
            }
        }
        for name in BACKUP_IDENTITY_FILES.iter().chain(["littlelaw.db"].iter()) {
            let src = staging.join(name);
            let dst = data_dir.join(name);
            if dst.exists() {
                std::fs::remove_file(&dst)
                    .map_err(|e| format!("替换 {name} 前删除旧文件失败:{e}"))?;
            }
            if std::fs::rename(&src, &dst).is_err() {
                std::fs::copy(&src, &dst).map_err(|e| format!("落位 {name} 失败:{e}"))?;
                let _ = std::fs::remove_file(&src);
            }
        }
        validate_backup_dir(data_dir).map(|_| ())
    })();
    match swap {
        Ok(()) => {
            let _ = std::fs::remove_file(rollback.join("INCOMPLETE"));
            RestoreApplyOutcome {
                applied: true,
                rolled_back: false,
                keep_staging: false,
                message: "恢复完成".into(),
            }
        }
        Err(message) => {
            // 回滚:快照 copy 还原(快照原件保留),原本
            // 不存在的删掉新落位文件,不留新旧混搭。
            let mut rollback_ok = true;
            for name in BACKUP_FILES.iter().chain(BACKUP_DB_SIDECARS.iter()) {
                let dst = data_dir.join(name);
                if existed.contains(name) {
                    let snap = rollback.join(name);
                    if !snap.exists() || std::fs::copy(&snap, &dst).is_err() {
                        rollback_ok = false;
                    }
                } else if dst.exists() && std::fs::remove_file(&dst).is_err() {
                    rollback_ok = false;
                }
            }
            if rollback_ok && validate_backup_dir(data_dir).is_err() && !existed.is_empty() {
                // 旧数据原本就坏时复检会失败;文件已尽力
                // 还原仍报回滚完成会误导,保留快照供人工。
                rollback_ok = false;
            }
            if rollback_ok {
                let _ = std::fs::remove_file(rollback.join("INCOMPLETE"));
                fail(format!("恢复失败({message}),已回滚到原数据"), true, false)
            } else {
                fail(
                    format!(
                        "恢复失败({message})且回滚未完成,旧数据快照保留在 {},请勿删除",
                        rollback.display()
                    ),
                    false,
                    true,
                )
            }
        }
    }
}

/// 启动期应用待恢复标记(build_engine 在加载身份/打开 DB
/// 之前调用)。无标记时清理上次残留暂存(含 INCOMPLETE
/// 的保留现场,与 Dart cleanupResidual 同口径)。
fn apply_pending_restore(data_dir: &Path) -> Option<RestoreStatus> {
    let marker = data_dir.join(BACKUP_PENDING_MARKER);
    let tmp_area = data_dir.join("tmp");
    let cleanup_residual = |keep: Option<&Path>| {
        if let Ok(entries) = std::fs::read_dir(&tmp_area) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("restore_") || Some(path.as_path()) == keep {
                    continue;
                }
                if path.join("rollback/INCOMPLETE").exists() {
                    continue;
                }
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    };
    if !marker.exists() {
        cleanup_residual(None);
        return None;
    }
    let status = |applied: bool, rolled_back: bool, device_id, message: String| RestoreStatus {
        applied,
        rolled_back,
        device_id,
        message,
        at_ms: now_ms(),
    };
    let marker_json = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|text| json::parse(&text).ok());
    let staging_name = marker_json
        .as_ref()
        .and_then(|v| opt_str(v, "staging"))
        .unwrap_or("")
        .to_string();
    let device_id = marker_json
        .as_ref()
        .and_then(|v| opt_str(v, "deviceId"))
        .map(|s| s.to_string());
    // 标记只认 tmp/restore_<tag> 形状,防标记被改指向别处。
    let staging_ok = staging_name.starts_with("restore_")
        && !staging_name.contains('/')
        && !staging_name.contains('\\')
        && !staging_name.contains("..");
    // 无论成败标记只消费一次:暂存文件应用时会被 rename
    // 走,留标记下次启动必然误判。
    let _ = std::fs::remove_file(&marker);
    if !staging_ok {
        cleanup_residual(None);
        return Some(status(
            false,
            false,
            device_id,
            "待恢复标记损坏,已取消恢复,原数据未被修改".into(),
        ));
    }
    let staging = tmp_area.join(&staging_name);
    if let Err(message) = validate_backup_dir(&staging) {
        let _ = std::fs::remove_dir_all(&staging);
        cleanup_residual(None);
        return Some(status(
            false,
            false,
            device_id,
            format!("待恢复备份校验失败({message}),已取消恢复,原数据未被修改"),
        ));
    }
    let outcome = apply_staged_restore(data_dir, &staging);
    if !outcome.keep_staging {
        let _ = std::fs::remove_dir_all(&staging);
    }
    cleanup_residual(if outcome.keep_staging {
        Some(staging.as_path())
    } else {
        None
    });
    Some(status(
        outcome.applied,
        outcome.rolled_back,
        device_id,
        outcome.message,
    ))
}

fn backup_error_outcome(message: &str) -> Value {
    empty_outcome(vec![
        ("ok", bv(false)),
        ("error", sv(message)),
        ("restartRequired", bv(false)),
    ])
}

fn backup_data_dir(engine: &Engine) -> std::result::Result<PathBuf, Value> {
    engine
        .data_dir
        .clone()
        .ok_or_else(|| backup_error_outcome("备份/恢复需要 dataDir(当前引擎无数据目录)"))
}

fn dispatch_backup(engine: &Engine, name: &str, v: &Value) -> Result<Value> {
    match name {
        "state" => {
            let pending = engine
                .data_dir
                .as_ref()
                .map(|dir| dir.join(BACKUP_PENDING_MARKER).exists())
                .unwrap_or(false);
            let last = lock(&engine.restore_status)
                .as_ref()
                .map(restore_status_json)
                .unwrap_or(Value::Null);
            Ok(empty_outcome(vec![
                ("ok", bv(true)),
                ("pendingRestore", bv(pending)),
                (
                    "restartRequired",
                    bv(pending || *lock(&engine.restart_required)),
                ),
                ("lastRestore", last),
            ]))
        }
        "export" | "create" => {
            let data_dir = match backup_data_dir(engine) {
                Ok(dir) => dir,
                Err(outcome) => return Ok(outcome),
            };
            let passphrase = req_str(v, "passphrase")?;
            if passphrase.chars().count() < 6 {
                return Ok(backup_error_outcome("口令至少 6 个字符"));
            }
            let default_db = data_dir.join("littlelaw.db");
            if engine.store_path != default_db.to_string_lossy() {
                return Ok(backup_error_outcome(
                    "备份导出需要默认数据库路径(<dataDir>/littlelaw.db),当前 storePath 自定义",
                ));
            }
            let mut files: Vec<(String, Vec<u8>)> = Vec::new();
            for name in BACKUP_IDENTITY_FILES {
                match std::fs::read(data_dir.join(name)) {
                    Ok(data) => files.push((name.to_string(), data)),
                    Err(_) => {
                        return Ok(backup_error_outcome(&format!(
                            "数据文件缺失({name}),无法备份"
                        )))
                    }
                }
            }
            // DB 原子快照(VACUUM INTO),不受并发写入影响。
            let tmp_area = data_dir.join("tmp");
            if let Err(e) = std::fs::create_dir_all(&tmp_area) {
                return Ok(backup_error_outcome(&format!("创建临时目录失败:{e}")));
            }
            let snapshot = tmp_area.join(format!("backup_{}.db", backup_tag()));
            let snapshot_result = engine_store(engine).vacuum_into(&snapshot);
            if let Err(e) = snapshot_result {
                let _ = std::fs::remove_file(&snapshot);
                return Ok(backup_error_outcome(&format!("数据库快照失败:{e}")));
            }
            let db_bytes = std::fs::read(&snapshot);
            let _ = std::fs::remove_file(&snapshot);
            let db_bytes = match db_bytes {
                Ok(bytes) if sqlite_header_ok(&bytes) => bytes,
                _ => return Ok(backup_error_outcome("消息库文件异常,无法备份")),
            };
            files.insert(0, ("littlelaw.db".to_string(), db_bytes));
            let total: u64 = files.iter().map(|(_, d)| d.len() as u64).sum();
            if total > BACKUP_MAX_TOTAL_BYTES {
                return Ok(backup_error_outcome("数据超过备份上限(1 GiB),无法备份"));
            }
            let packed = BackupCodec::encrypt(&zip_write_stored(&files), passphrase)
                .map_err(|e| Error::Io(format!("backup encrypt failed: {e}")))?;
            let mut extra = vec![
                ("ok", bv(true)),
                ("bytes", iv(packed.len() as i64)),
                (
                    "files",
                    Value::Array(
                        files
                            .iter()
                            .map(|(n, d)| obj(vec![("name", sv(n)), ("bytes", iv(d.len() as i64))]))
                            .collect(),
                    ),
                ),
            ];
            if let Some(path) = opt_str(v, "path").filter(|s| !s.is_empty()) {
                match std::fs::write(path, &packed) {
                    Ok(()) => extra.push(("path", sv(path))),
                    Err(e) => return Ok(backup_error_outcome(&format!("写入备份文件失败:{e}"))),
                }
            } else {
                extra.push(("dataBase64", sv(&base64_encode(&packed))));
            }
            Ok(empty_outcome(extra))
        }
        "inspect" | "restore" => {
            let passphrase = req_str(v, "passphrase")?;
            let packed = if let Some(path) = opt_str(v, "path").filter(|s| !s.is_empty()) {
                let meta = match std::fs::metadata(path) {
                    Ok(meta) => meta,
                    Err(e) => return Ok(backup_error_outcome(&format!("读取备份文件失败:{e}"))),
                };
                if meta.len() > BACKUP_MAX_TOTAL_BYTES + 1024 * 1024 {
                    return Ok(backup_error_outcome("备份文件过大,已取消恢复"));
                }
                match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(e) => return Ok(backup_error_outcome(&format!("读取备份文件失败:{e}"))),
                }
            } else if let Some(b64) = opt_str(v, "dataBase64") {
                match base64_decode(b64) {
                    Ok(bytes) => bytes,
                    Err(_) => return Ok(backup_error_outcome("备份数据不是合法 base64")),
                }
            } else {
                return Err(arg_err());
            };
            let zip = match BackupCodec::decrypt(&packed, passphrase) {
                Ok(zip) => zip,
                Err(Error::Auth) => {
                    return Ok(backup_error_outcome("口令错误或备份已损坏,已取消恢复"))
                }
                Err(e) => {
                    return Ok(backup_error_outcome(&format!(
                        "备份文件无法解析({e}),已取消恢复"
                    )))
                }
            };
            let contents = match zip_read_whitelist(&zip).and_then(validate_backup_contents) {
                Ok(contents) => contents,
                Err(message) => return Ok(backup_error_outcome(&message)),
            };
            let files_json = Value::Array(
                contents
                    .files
                    .iter()
                    .map(|(n, d)| obj(vec![("name", sv(n)), ("bytes", iv(d.len() as i64))]))
                    .collect(),
            );
            if name == "inspect" {
                return Ok(empty_outcome(vec![
                    ("ok", bv(true)),
                    ("deviceId", sv(&contents.device_id)),
                    ("deviceName", sv(&contents.device_name)),
                    ("fingerprint", sv(&contents.fingerprint)),
                    ("files", files_json),
                    ("restartRequired", bv(false)),
                ]));
            }
            // restore:暂存 + 目录级复检(含 quick_check)。
            let data_dir = match backup_data_dir(engine) {
                Ok(dir) => dir,
                Err(outcome) => return Ok(outcome),
            };
            let default_db = data_dir.join("littlelaw.db");
            if engine.store_path != default_db.to_string_lossy() && engine.store_path != ":memory:"
            {
                return Ok(backup_error_outcome(
                    "备份恢复需要默认数据库路径(<dataDir>/littlelaw.db),当前 storePath 自定义",
                ));
            }
            let staging = match stage_backup(&data_dir, &contents) {
                Ok(staging) => staging,
                Err(message) => return Ok(backup_error_outcome(&message)),
            };
            if let Err(message) = validate_backup_dir(&staging) {
                let _ = std::fs::remove_dir_all(&staging);
                return Ok(backup_error_outcome(&message));
            }
            let mode = opt_str(v, "mode").unwrap_or("onRestart");
            if mode == "immediate" {
                if engine.live.is_some() {
                    let _ = std::fs::remove_dir_all(&staging);
                    return Ok(backup_error_outcome(
                        "transport 模式运行中不能立即恢复(会换掉正在用的数据库),请用默认 onRestart 模式并重启应用",
                    ));
                }
                if let Err(err) = engine.store.detach_for_restore() {
                    let _ = std::fs::remove_dir_all(&staging);
                    return Ok(backup_error_outcome(&format!("无法关闭当前数据库: {err}")));
                }
                *lock(&engine.restart_required) = true;
                let outcome = apply_staged_restore(&data_dir, &staging);
                if !outcome.keep_staging {
                    let _ = std::fs::remove_dir_all(&staging);
                }
                *lock(&engine.restore_status) = Some(RestoreStatus {
                    applied: outcome.applied,
                    rolled_back: outcome.rolled_back,
                    device_id: Some(contents.device_id.clone()),
                    message: outcome.message.clone(),
                    at_ms: now_ms(),
                });
                return Ok(empty_outcome(vec![
                    ("ok", bv(outcome.applied)),
                    ("restored", bv(outcome.applied)),
                    ("rolledBack", bv(outcome.rolled_back)),
                    ("pendingRestore", bv(false)),
                    ("restartRequired", bv(true)),
                    ("deviceId", sv(&contents.device_id)),
                    ("deviceName", sv(&contents.device_name)),
                    ("message", sv(&outcome.message)),
                ]));
            }
            if mode != "onRestart" {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(Error::Arg(
                    "backup restore mode must be onRestart|immediate",
                ));
            }
            // 替换旧待恢复暂存(用户改主意选了另一份备份)。
            let marker = data_dir.join(BACKUP_PENDING_MARKER);
            if let Ok(old) = std::fs::read_to_string(&marker) {
                if let Ok(old_json) = json::parse(&old) {
                    if let Some(old_staging) = opt_str(&old_json, "staging") {
                        if old_staging.starts_with("restore_") && !old_staging.contains('/') {
                            let _ = std::fs::remove_dir_all(data_dir.join("tmp").join(old_staging));
                        }
                    }
                }
            }
            let staging_name = staging
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let marker_body = obj(vec![
                ("staging", sv(&staging_name)),
                ("deviceId", sv(&contents.device_id)),
                ("createdMs", iv(now_ms())),
            ])
            .to_json();
            let marker_tmp = data_dir.join(format!(".restore-pending-{}.tmp", backup_tag()));
            let write_marker = std::fs::write(&marker_tmp, &marker_body)
                .and_then(|()| std::fs::rename(&marker_tmp, &marker));
            if let Err(e) = write_marker {
                let _ = std::fs::remove_file(&marker_tmp);
                let _ = std::fs::remove_dir_all(&staging);
                return Ok(backup_error_outcome(&format!(
                    "写入待恢复标记失败:{e},已取消恢复"
                )));
            }
            Ok(empty_outcome(vec![
                ("ok", bv(true)),
                ("restored", bv(false)),
                ("pendingRestore", bv(true)),
                ("restartRequired", bv(true)),
                ("deviceId", sv(&contents.device_id)),
                ("deviceName", sv(&contents.device_name)),
                ("fingerprint", sv(&contents.fingerprint)),
                ("files", files_json),
                ("message", sv("备份已校验并暂存,重启应用后自动恢复")),
            ]))
        }
        "cancelPendingRestore" => {
            let data_dir = match backup_data_dir(engine) {
                Ok(dir) => dir,
                Err(outcome) => return Ok(outcome),
            };
            let marker = data_dir.join(BACKUP_PENDING_MARKER);
            let mut cancelled = false;
            if let Ok(old) = std::fs::read_to_string(&marker) {
                cancelled = true;
                if let Ok(old_json) = json::parse(&old) {
                    if let Some(staging) = opt_str(&old_json, "staging") {
                        if staging.starts_with("restore_") && !staging.contains('/') {
                            let _ = std::fs::remove_dir_all(data_dir.join("tmp").join(staging));
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(&marker);
            Ok(empty_outcome(vec![
                ("ok", bv(true)),
                ("cancelled", bv(cancelled)),
                ("pendingRestore", bv(false)),
                ("restartRequired", bv(false)),
            ]))
        }
        _ => Err(Error::Arg("unknown backup method")),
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
            r#"{{"dataDir":{},"deviceName":"{name}"}}"#,
            Value::str(dir.to_string_lossy()).to_json()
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

    fn request_remote(from: &Engine, to: &Engine, now: i64) -> Value {
        call(from, &obj(vec![
            ("method", sv("remote.request")),
            ("peerId", sv(&to.identity.device_id)),
            ("nowMs", iv(now)),
            ("permissions", obj(vec![("input", bv(true)), ("clipboard", bv(true))])),
        ]).to_json())
    }

    #[test]
    fn remote_trusted_access_is_paired_scoped_persistent_and_revocable() {
        let a = temp_engine("phone", "Alice");
        let b = temp_engine("desktop", "Bob");
        let c = temp_engine("other", "Carol");
        pair_up(&a, &b);
        pair_up(&c, &b);
        let key = "test-strong-key-439";
        let setup = |pw: &str| obj(vec![
            ("method", sv("remote.trustedAccess")), ("action", sv("set")),
            ("peerId", sv(&a.identity.device_id)), ("password", sv(pw)),
            ("permissions", obj(vec![("view", bv(true)), ("input", bv(true))])),
        ]).to_json();
        let request = |from: &Engine, pw: &str, now: i64| {
            let output = call(from, &obj(vec![
                ("method", sv("remote.request")), ("peerId", sv(&b.identity.device_id)),
                ("mode", sv("unattended")), ("password", sv(pw)), ("nowMs", iv(now)),
                ("permissions", obj(vec![("input", bv(true)), ("file", bv(true)), ("clipboard", bv(true))])),
            ]).to_json());
            assert!(!output.to_json().contains(pw));
            deliver(from, &b, &output, now + 1)
        };
        let load = r#"{"method":"remote.trustedAccess","action":"load"}"#;
        assert_eq!(call(&b, load).get("enabled"), Some(&bv(false)));
        assert!(dispatch(&b, &setup("weak")).is_err());
        let saved = call(&b, &setup(key));
        assert!(!saved.to_json().contains(key));
        assert_eq!(saved.get("enabled"), Some(&bv(true)));
        lock(&b.remote).trusted = None;
        assert_eq!(call(&b, load).get("enabled"), Some(&bv(true)));
        assert!(has_type(&request(&c, key, 1000), "remoteRejected"));
        assert!(has_type(&request(&a, "wrong-test-key", 4000), "remoteRejected"));
        assert!(has_type(&request(&a, key, 10000), "remoteAccepted"));
        let session = lock(&b.remote).host.session_info().unwrap();
        assert!(session.unattended && session.capability.allows_input());
        assert!(!session.permissions.contains(Permissions::CLIPBOARD_TO_HOST));
        assert!(!session.permissions.contains(Permissions::FILE_DROP));
        assert!(dispatch(&b, &setup(key)).is_err());
        let clear = call(&b, r#"{"method":"remote.trustedAccess","action":"clear","nowMs":11000}"#);
        deliver(&b, &a, &clear, 11001);
        assert!(lock(&b.remote).host.session_info().is_none());
        assert_eq!(call(&b, load).get("enabled"), Some(&bv(false)));
        assert!(has_type(&request(&a, key, 14000), "remoteRejected"));
        call(&b, &setup(key));
        let mut peer = b.store.get_peer(&a.identity.device_id).unwrap().unwrap();
        peer.token = "re-paired".into();
        b.store.upsert_peer(&peer).unwrap();
        assert!(has_type(&request(&a, key, 18000), "remoteRejected"));
        assert!(dispatch(&b, load).is_err());
        assert!(lock(&b.remote).trusted.is_none());
    }

    #[test]
    fn remote_busy_peer_cannot_replace_pending_or_active_peer() {
        let a = temp_engine("ctrl", "Alice");
        let b = temp_engine("host", "Bob");
        let c = temp_engine("other", "Carol");
        pair_up(&a, &b);
        pair_up(&c, &b);
        let request = request_remote(&a, &b, 100);
        let events = deliver(&a, &b, &request, 101);
        assert!(has_type(&events, "remoteRequested"));
        let other = request_remote(&c, &b, 110);
        assert!(has_type(&deliver(&c, &b, &other, 111), "remoteRejected"));
        let state = || call(&b, r#"{"method":"remote.state"}"#).get("remote").unwrap().clone();
        let pending = state().get("pendingRequest").unwrap().clone();
        assert_eq!(pending.get("peerId"), Some(&sv(&a.identity.device_id)));
        assert_eq!(pending.get("requestedPermissions").unwrap().get("input"), Some(&bv(true)));
        assert_eq!(pending.get("requestKey"), events[0].get("requestKey"));
        let respond = |peer: &Engine, key: Value| {
            dispatch(&b, &obj(vec![
                ("method", sv("remote.respond")), ("peerId", sv(&peer.identity.device_id)),
                ("requestKey", key), ("accept", bv(true)), ("nowMs", iv(200)),
                ("permissions", obj(vec![("input", bv(true)), ("clipboard", bv(false))])),
            ]).to_json())
        };
        let key = pending.get("requestKey").unwrap().clone();
        assert!(respond(&c, key.clone()).is_err());
        assert!(respond(&a, sv("stale")).is_err());
        let end = call(&b, &obj(vec![
            ("method", sv("remote.end")), ("peerId", sv(&c.identity.device_id)),
        ]).to_json());
        assert_eq!(end.get("ended"), Some(&bv(false)));
        let accepted = respond(&a, key).unwrap();
        assert_eq!(accepted.get("accepted"), Some(&bv(true)));
        assert!(has_type(&deliver(&b, &a, &accepted, 201), "remoteAccepted"));
        let other = request_remote(&c, &b, 300);
        deliver(&c, &b, &other, 301);
        let active = state();
        assert_eq!(active.get("peerId"), Some(&sv(&a.identity.device_id)));
        let perms = active.get("hostSession").unwrap().get("permissions").unwrap();
        assert_eq!(perms.get("input"), Some(&bv(true)));
        assert_eq!(perms.get("clipboard"), Some(&bv(false)));
        let controller = call(&a, r#"{"method":"remote.state"}"#);
        assert_eq!(controller.get("remote").unwrap().get("controllerSession").unwrap()
            .get("permissions"), Some(perms));
    }

    #[test]
    fn remote_expired_and_cancelled_requests_clear_binding() {
        let a = temp_engine("ctrl", "Alice");
        let b = temp_engine("host", "Bob");
        pair_up(&a, &b);
        deliver(&a, &b, &request_remote(&a, &b, 100), 101);
        let out = call(&b, r#"{"method":"remote.respond","accept":true,"nowMs":200000}"#);
        assert_eq!(out.get("accepted"), Some(&bv(false)));
        assert!(has_type(&events_of(&out), "remoteRequestExpired"));
        assert_eq!(lock(&b.remote).host_peer_id, None);
        deliver(&b, &a, &out, 200001);
        deliver(&a, &b, &request_remote(&a, &b, 300000), 300001);
        let out = call(&a, r#"{"method":"remote.end","nowMs":300002}"#);
        assert!(lock(&a.remote).outbox.iter().all(|(_, payload, _)| {
            let data = base64_decode(payload.get("messageBase64").unwrap().as_str().unwrap()).unwrap();
            !matches!(RemoteMessage::decode(&data), Ok(RemoteMessage::Request(_)))
        }));
        deliver(&a, &b, &out, 300003);
        assert_eq!(lock(&b.remote).host_peer_id, None);
    }

    #[test]
    fn remote_request_respond_input_end_roundtrip() {
        let a = temp_engine("a", "Alice");
        let b = temp_engine("b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());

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
        assert_eq!(
            out.get("state").and_then(|s| s.as_str()),
            Some("requesting")
        );
        assert_eq!(
            out.get("signals")
                .and_then(|s| s.as_array())
                .map(|s| s.len()),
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
        assert_eq!(
            ev.get("kind").and_then(|k| k.as_str()),
            Some("mouse_button")
        );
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
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());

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

    /// 把 call outcome.outgoing 信封逐条投递给对端
    /// call.handleEnvelope,返回对端事件(模拟 sync 通道)。
    fn deliver_call(from: &Engine, to: &Engine, outcome: &Value, now: i64) -> Vec<Value> {
        let outgoing = outcome
            .get("outgoing")
            .and_then(|o| o.as_array())
            .unwrap_or(&[])
            .to_vec();
        let mut events = Vec::new();
        for item in outgoing {
            let req = obj(vec![
                ("method", sv("call.handleEnvelope")),
                ("from", sv(&from.identity.device_id)),
                (
                    "envelopeBase64",
                    item.get("envelopeBase64").unwrap().clone(),
                ),
                ("nowMs", iv(now)),
            ])
            .to_json();
            let out = call(to, &req);
            events.extend(events_of(&out));
        }
        events
    }

    fn action_generation(outcome: &Value) -> i64 {
        outcome
            .get("actions")
            .and_then(|a| a.as_array())
            .and_then(|actions| {
                actions.iter().find_map(|a| {
                    if a.get("type").and_then(|t| t.as_str()) == Some("createPeerConnection") {
                        a.get("generation").and_then(|g| g.as_i64())
                    } else {
                        None
                    }
                })
            })
            .expect("createPeerConnection action with generation")
    }

    fn call_state_of(engine: &Engine) -> String {
        let out = call(engine, r#"{"method":"call.state"}"#);
        out.get("state")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string()
    }

    #[test]
    fn call_signaling_full_flow_between_two_engines() {
        let a = temp_engine("call-a", "Alice");
        let b = temp_engine("call-b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());

        // 未配对/离线发起明确报错,不产生状态。
        assert!(dispatch(
            &a,
            r#"{"method":"call.start","peerId":"no-such-peer","video":true,"nowMs":1000}"#
        )
        .is_err());
        assert!(dispatch(
            &a,
            &format!(
                r#"{{"method":"call.start","peerId":"{id_b}","video":true,"peerOnline":false,"nowMs":1000}}"#
            )
        )
        .is_err());
        assert_eq!(call_state_of(&a), "idle");

        // A 发起视频通话:actions 建 PC + createOffer。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.start","peerId":"{id_b}","video":true,"callId":"call-1","nowMs":1000}}"#
            ),
        );
        assert_eq!(out.get("state").and_then(|s| s.as_str()), Some("outgoing"));
        let gen_a = action_generation(&out);
        // 重复发起报错(单通话)。
        assert!(dispatch(
            &a,
            &format!(r#"{{"method":"call.start","peerId":"{id_b}","nowMs":1001}}"#)
        )
        .is_err());

        // A 本地 offer 就绪 -> CallOffer 信封(sans-IO 交壳投递)。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.localOffer","generation":{gen_a},"sdp":"v=0 offer-sdp","nowMs":1100}}"#
            ),
        );
        assert_eq!(
            out.get("outgoing")
                .and_then(|o| o.as_array())
                .map(|o| o.len()),
            Some(1)
        );
        assert_eq!(
            out.get("transportRouted"),
            Some(&Value::Bool(false)),
            "sans-IO outgoing 须标注未路由"
        );
        let events = deliver_call(&a, &b, &out, 1200);
        assert!(has_type(&events, "callRequested"), "events: {events:?}");
        assert_eq!(call_state_of(&b), "incoming");
        let state_b = call(&b, r#"{"method":"call.state"}"#);
        assert_eq!(
            state_b
                .get("call")
                .and_then(|c| c.get("callId"))
                .and_then(|c| c.as_str()),
            Some("call-1")
        );
        assert_eq!(
            state_b.get("call").and_then(|c| c.get("video")),
            Some(&Value::Bool(true))
        );

        // B 接听:actions 建 PC + SRD(offer)+ createAnswer。
        let out = call(&b, r#"{"method":"call.accept","nowMs":1300}"#);
        assert_eq!(
            out.get("state").and_then(|s| s.as_str()),
            Some("connecting")
        );
        let gen_b = action_generation(&out);
        let actions = out.get("actions").and_then(|x| x.as_array()).unwrap();
        assert!(actions.iter().any(|x| {
            x.get("type").and_then(|t| t.as_str()) == Some("setRemoteDescription")
                && x.get("sdp").and_then(|s| s.as_str()) == Some("v=0 offer-sdp")
        }));
        assert!(actions
            .iter()
            .any(|x| x.get("type").and_then(|t| t.as_str()) == Some("createAnswer")));

        // B answer 回 A:A 进入 connecting。
        let out = call(
            &b,
            &format!(
                r#"{{"method":"call.localAnswer","generation":{gen_b},"sdp":"v=0 answer-sdp","nowMs":1400}}"#
            ),
        );
        let _ = deliver_call(&b, &a, &out, 1500);
        assert_eq!(call_state_of(&a), "connecting");

        // ICE 候选双向 trickle。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.localCandidate","generation":{gen_a},"candidate":"candidate:a1","sdpMid":"0","sdpMLineIndex":0,"nowMs":1600}}"#
            ),
        );
        let _ = deliver_call(&a, &b, &out, 1600);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"call.localCandidate","generation":{gen_b},"candidate":"candidate:b1","sdpMid":"0","sdpMLineIndex":0,"nowMs":1600}}"#
            ),
        );
        let _ = deliver_call(&b, &a, &out, 1600);

        // ICE 连通:双端 active。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.iceState","generation":{gen_a},"state":"connected","nowMs":2000}}"#
            ),
        );
        assert!(has_type(&events_of(&out), "callAccepted"));
        let _ = call(
            &b,
            &format!(
                r#"{{"method":"call.iceState","generation":{gen_b},"state":"connected","nowMs":2000}}"#
            ),
        );
        assert_eq!(call_state_of(&a), "active");
        assert_eq!(call_state_of(&b), "active");

        // 静音门控:音频帧被丢,视频帧封 LLCM 信封到 B。
        let out = call(&a, r#"{"method":"call.setMuted","muted":true}"#);
        assert!(has_type(&events_of(&out), "callMediaChanged"));
        let payload = base64_encode(&[9u8, 8, 7, 6]);
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.sendMediaFrame","kind":"audio","codec":"opus","payloadBase64":"{payload}","nowMs":2100}}"#
            ),
        );
        assert_eq!(out.get("accepted"), Some(&Value::Bool(false)));
        assert_eq!(
            out.get("droppedReason").and_then(|s| s.as_str()),
            Some("muted")
        );
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.sendMediaFrame","kind":"video","codec":"vp8","keyframe":true,"width":640,"height":480,"payloadBase64":"{payload}","nowMs":2100}}"#
            ),
        );
        assert_eq!(out.get("accepted"), Some(&Value::Bool(true)));
        let frame_b64 = out
            .get("frameBase64")
            .and_then(|s| s.as_str())
            .unwrap()
            .to_string();
        let out = call(
            &b,
            &format!(
                r#"{{"method":"call.receiveMediaFrame","frameBase64":"{frame_b64}","nowMs":2150}}"#
            ),
        );
        assert_eq!(out.get("accepted"), Some(&Value::Bool(true)));
        let events = events_of(&out);
        let media = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("callMediaFrame"))
            .expect("callMediaFrame event");
        assert_eq!(
            media.get("payloadBase64").and_then(|s| s.as_str()),
            Some(payload.as_str())
        );
        // 同帧重放:序号水位丢弃。
        let out = call(
            &b,
            &format!(
                r#"{{"method":"call.receiveMediaFrame","frameBase64":"{frame_b64}","nowMs":2160}}"#
            ),
        );
        assert_eq!(
            out.get("droppedReason").and_then(|s| s.as_str()),
            Some("staleSequence")
        );

        // A 挂断:B 收到 callEnded(hangup),双端 idle。
        let out = call(&a, r#"{"method":"call.hangup","nowMs":3000}"#);
        let events = deliver_call(&a, &b, &out, 3100);
        assert!(has_type(&events, "callEnded"), "events: {events:?}");
        assert_eq!(call_state_of(&a), "idle");
        assert_eq!(call_state_of(&b), "idle");
        let state_b = call(&b, r#"{"method":"call.state"}"#);
        assert_eq!(
            state_b
                .get("call")
                .and_then(|c| c.get("lastReason"))
                .and_then(|s| s.as_str()),
            Some("hangup")
        );
        let _ = id_a;

        // 拒绝流程:A 再呼,B reject,A 收到 ended(reject)。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.request","peerId":"{id_b}","video":false,"callId":"call-2","nowMs":4000}}"#
            ),
        );
        let gen_a2 = action_generation(&out);
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.localOffer","generation":{gen_a2},"sdp":"v=0 offer2","nowMs":4100}}"#
            ),
        );
        let _ = deliver_call(&a, &b, &out, 4200);
        assert_eq!(call_state_of(&b), "incoming");
        let out = call(
            &b,
            &format!(
                r#"{{"method":"call.respond","peerId":"{id_a}","accept":false,"nowMs":4300}}"#
            ),
        );
        let events = deliver_call(&b, &a, &out, 4400);
        assert!(has_type(&events, "callEnded"), "events: {events:?}");
        assert_eq!(call_state_of(&a), "idle");
        let state_a = call(&a, r#"{"method":"call.state"}"#);
        assert_eq!(
            state_a
                .get("call")
                .and_then(|c| c.get("lastReason"))
                .and_then(|s| s.as_str()),
            Some("reject")
        );

        // 响铃超时:A 呼叫无人接,tick 推进 46s 自动结束。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.start","peerId":"{id_b}","callId":"call-3","nowMs":5000}}"#
            ),
        );
        let gen_a3 = action_generation(&out);
        let _ = call(
            &a,
            &format!(
                r#"{{"method":"call.localOffer","generation":{gen_a3},"sdp":"v=0 offer3","nowMs":5100}}"#
            ),
        );
        let out = call(&a, r#"{"method":"call.tick","nowMs":52000}"#);
        assert!(has_type(&events_of(&out), "callEnded"));
        assert_eq!(call_state_of(&a), "idle");
    }

    #[test]
    fn remote_media_frame_loopback_between_two_engines() {
        let a = temp_engine("media-a", "Alice");
        let b = temp_engine("media-b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());

        // 无会话发帧:未授权丢弃,零字节产出。
        let payload = base64_encode(&[1u8, 2, 3, 4, 5]);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendMediaFrame","codec":"vp8","keyframe":true,"sequence":1,"payloadBase64":"{payload}","nowMs":100}}"#
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(false)));
        assert_eq!(
            out.get("droppedReason").and_then(|s| s.as_str()),
            Some("unauthorized")
        );

        // 双端协商 vp8 + 原始兜底(联调),再建远控会话。
        for engine in [&a, &b] {
            let out = call(
                engine,
                r#"{"method":"remote.mediaConfigure","codec":"vp8","allowRawFallback":true,"width":64,"height":64,"maxFps":30}"#,
            );
            assert_eq!(
                out.get("media")
                    .and_then(|m| m.get("codec"))
                    .and_then(|c| c.as_str()),
                Some("vp8")
            );
        }
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.request","peerId":"{id_b}","nowMs":1000,"permissions":{{"view":true,"input":true}}}}"#
            ),
        );
        let _ = deliver(&a, &b, &out, 1100);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.respond","peerId":"{id_a}","accept":true,"nowMs":1200,"permissions":{{"view":true,"input":true}}}}"#
            ),
        );
        let _ = deliver(&b, &a, &out, 1300);

        // 被控 B 注入编码关键帧 -> 分片 -> 主控 A 逐片喂回。
        let frame_payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let payload_b64 = base64_encode(&frame_payload);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendMediaFrame","codec":"vp8","keyframe":true,"sequence":1,"width":64,"height":64,"timestampMs":1400,"payloadBase64":"{payload_b64}","nowMs":1400}}"#
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(true)), "out: {out:?}");
        let fragments = out
            .get("mediaFrames")
            .and_then(|f| f.as_array())
            .unwrap()
            .to_vec();
        assert!(!fragments.is_empty());
        let mut accepted = false;
        for fragment in &fragments {
            let frame_b64 = fragment
                .get("frameBase64")
                .and_then(|s| s.as_str())
                .unwrap();
            let out = call(
                &a,
                &format!(
                    r#"{{"method":"remote.receiveMediaFrame","frameBase64":"{frame_b64}","nowMs":1450}}"#
                ),
            );
            if out.get("accepted") == Some(&Value::Bool(true)) {
                accepted = true;
                assert!(has_type(&events_of(&out), "remoteMediaFrame"));
            }
        }
        assert!(accepted, "主控应收到完整帧");
        let out = call(&a, r#"{"method":"remote.pollMediaFrames","max":10}"#);
        let frames = out.get("mediaFrames").and_then(|f| f.as_array()).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].get("payloadBase64").and_then(|s| s.as_str()),
            Some(payload_b64.as_str())
        );
        assert_eq!(frames[0].get("codec").and_then(|s| s.as_str()), Some("vp8"));

        // 第二帧 + frameLatest 拉取式取帧。
        let payload2 = base64_encode(&[42u8; 100]);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendMediaFrame","codec":"vp8","keyframe":false,"sequence":2,"width":64,"height":64,"timestampMs":1500,"payloadBase64":"{payload2}","nowMs":1500}}"#
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(true)), "out: {out:?}");
        for fragment in out.get("mediaFrames").and_then(|f| f.as_array()).unwrap() {
            let frame_b64 = fragment
                .get("frameBase64")
                .and_then(|s| s.as_str())
                .unwrap();
            let _ = call(
                &a,
                &format!(
                    r#"{{"method":"remote.receiveMediaFrame","frameBase64":"{frame_b64}","nowMs":1550}}"#
                ),
            );
        }
        let out = call(
            &a,
            &format!(r#"{{"method":"remote.frameLatest","peerId":"{id_b}"}}"#),
        );
        let frame = out.get("frame").expect("frame field");
        assert_eq!(frame.get("sequence").and_then(|s| s.as_i64()), Some(2));
        assert_eq!(
            frame.get("dataBase64").and_then(|s| s.as_str()),
            Some(payload2.as_str())
        );

        // 关键帧请求反向控制:B 应用后非关键帧被门控。
        let out = call(&a, r#"{"method":"remote.requestKeyframe"}"#);
        let control_b64 = out
            .get("frameBase64")
            .and_then(|s| s.as_str())
            .unwrap()
            .to_string();
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.handleMediaControl","frameBase64":"{control_b64}","nowMs":1600}}"#
            ),
        );
        assert_eq!(out.get("applied"), Some(&Value::Bool(true)));
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendMediaFrame","codec":"vp8","keyframe":false,"sequence":3,"width":64,"height":64,"timestampMs":1700,"payloadBase64":"{payload2}","nowMs":1700}}"#
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(false)));
        assert_eq!(
            out.get("droppedReason").and_then(|s| s.as_str()),
            Some("waiting_keyframe")
        );

        // 原始采集帧注入(BGRA 直通)同样走通。
        let raw = base64_encode(&vec![7u8; 4 * 4 * 4]);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendCapturedFrame","format":"bgra","width":4,"height":4,"sequence":4,"timestampMs":1800,"dataBase64":"{raw}","nowMs":1800}}"#
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(true)), "out: {out:?}");
        for fragment in out.get("mediaFrames").and_then(|f| f.as_array()).unwrap() {
            let frame_b64 = fragment
                .get("frameBase64")
                .and_then(|s| s.as_str())
                .unwrap();
            let _ = call(
                &a,
                &format!(
                    r#"{{"method":"remote.receiveMediaFrame","frameBase64":"{frame_b64}","nowMs":1850}}"#
                ),
            );
        }
        let out = call(&a, r#"{"method":"remote.pollMediaFrames"}"#);
        let frames = out.get("mediaFrames").and_then(|f| f.as_array()).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].get("codec").and_then(|s| s.as_str()), Some("raw"));

        // mediaState 统计如实。
        let out = call(&b, r#"{"method":"remote.mediaState"}"#);
        let sent = out
            .get("media")
            .and_then(|m| m.get("senderStats"))
            .and_then(|s| s.get("framesSent"))
            .and_then(|n| n.as_i64());
        assert_eq!(sent, Some(3));
    }

    #[test]
    fn remote_jpeg_frame_auto_delivered_via_signal_route() {
        let a = temp_engine("jpeg-a", "Alice");
        let b = temp_engine("jpeg-b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());

        // 双端 mediaConfigure codec=jpeg 可用且如实上报。
        for engine in [&a, &b] {
            let out = call(
                engine,
                r#"{"method":"remote.mediaConfigure","codec":"jpeg","width":1280,"height":720,"maxFps":10}"#,
            );
            assert_eq!(
                out.get("media")
                    .and_then(|m| m.get("codec"))
                    .and_then(|c| c.as_str()),
                Some("jpeg")
            );
        }
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.request","peerId":"{id_b}","nowMs":1000,"permissions":{{"view":true,"input":true}}}}"#
            ),
        );
        let _ = deliver(&a, &b, &out, 1100);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.respond","peerId":"{id_a}","accept":true,"nowMs":1200,"permissions":{{"view":true,"input":true}}}}"#
            ),
        );
        let _ = deliver(&b, &a, &out, 1300);

        // 被控注入 >64KiB 的 jpeg 帧(强制多分片,不标
        // keyframe):sent 且分片自动以 remote_media
        // signal 投向主控(sans-IO 标注 queued 交壳)。
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpeg.extend((0..70_000u32).map(|i| (i % 251) as u8));
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let jpeg_b64 = base64_encode(&jpeg);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendMediaFrame","codec":"jpeg","sequence":1,"width":1280,"height":720,"timestampMs":1400,"payloadBase64":"{jpeg_b64}","nowMs":1400}}"#
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(true)), "out: {out:?}");
        assert_eq!(
            out.get("transport").and_then(|t| t.as_str()),
            Some("queued"),
            "sans-IO 应标注 queued: {out:?}"
        );
        assert_eq!(out.get("delivered"), Some(&Value::Bool(false)));
        assert_eq!(
            out.get("peerId").and_then(|p| p.as_str()),
            Some(id_a.as_str())
        );
        let signals = out.get("signals").and_then(|x| x.as_array()).unwrap().to_vec();
        assert!(signals.len() >= 2, "70KB 帧应多分片: {}", signals.len());
        assert_eq!(
            out.get("fragments").and_then(|f| f.as_i64()),
            Some(signals.len() as i64)
        );

        // 模拟信令投递:逐条 route 到主控,完整帧事件 +
        // frameLatest format=jpeg、载荷逐字节一致。
        let mut events = Vec::new();
        for signal in &signals {
            assert_eq!(signal.get("to").and_then(|t| t.as_str()), Some(id_a.as_str()));
            let payload = signal.get("payload").unwrap();
            assert_eq!(
                payload.get("kind").and_then(|k| k.as_str()),
                Some("remote_media")
            );
            events.extend(route_signal_payload(&a, &id_b, payload));
        }
        let frame_event = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("remoteMediaFrame"))
            .expect("remoteMediaFrame event");
        assert_eq!(
            frame_event
                .get("frame")
                .and_then(|f| f.get("format"))
                .and_then(|f| f.as_str()),
            Some("jpeg")
        );
        let out = call(&a, r#"{"method":"remote.frameLatest"}"#);
        let frame = out.get("frame").expect("frame field");
        assert_eq!(frame.get("format").and_then(|f| f.as_str()), Some("jpeg"));
        assert_eq!(frame.get("codec").and_then(|f| f.as_str()), Some("jpeg"));
        assert_eq!(
            frame.get("dataBase64").and_then(|f| f.as_str()),
            Some(jpeg_b64.as_str())
        );
        assert_eq!(frame.get("keyframe"), Some(&Value::Bool(true)));

        // codec 不符(png 帧发给 jpeg 配置)如实丢弃。
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendMediaFrame","codec":"png","sequence":2,"payloadBase64":"{}","nowMs":1500}}"#,
                base64_encode(&[0x89, b'P', b'N', b'G'])
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(false)));
        assert_eq!(
            out.get("droppedReason").and_then(|r| r.as_str()),
            Some("codec_mismatch")
        );
        assert_eq!(
            out.get("transport").and_then(|t| t.as_str()),
            Some("none")
        );

        // 双端切 png 后同链路出 format=png。
        for engine in [&a, &b] {
            let _ = call(engine, r#"{"method":"remote.mediaConfigure","codec":"png"}"#);
        }
        let png_b64 = base64_encode(&[0x89, b'P', b'N', b'G', 1, 2, 3]);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.sendMediaFrame","codec":"png","sequence":1,"payloadBase64":"{png_b64}","nowMs":1600}}"#
            ),
        );
        assert_eq!(out.get("sent"), Some(&Value::Bool(true)), "out: {out:?}");
        for signal in out.get("signals").and_then(|x| x.as_array()).unwrap() {
            let _ = route_signal_payload(&a, &id_b, signal.get("payload").unwrap());
        }
        let out = call(&a, r#"{"method":"remote.frameLatest"}"#);
        let frame = out.get("frame").expect("frame field");
        assert_eq!(frame.get("format").and_then(|f| f.as_str()), Some("png"));
        assert_eq!(
            frame.get("dataBase64").and_then(|f| f.as_str()),
            Some(png_b64.as_str())
        );
    }

    #[test]
    fn call_media_frame_auto_delivered_via_signal_route() {
        let a = temp_engine("callmedia-a", "Alice");
        let b = temp_engine("callmedia-b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());
        let phase_of = |engine: &Engine| {
            let out = call(engine, r#"{"method":"call.state"}"#);
            (
                out.get("call")
                    .and_then(|c| c.get("phase"))
                    .and_then(|p| p.as_str())
                    .unwrap_or("")
                    .to_string(),
                out.get("call")
                    .and_then(|c| c.get("phaseLabel"))
                    .and_then(|p| p.as_str())
                    .unwrap_or("")
                    .to_string(),
            )
        };

        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.start","peerId":"{id_b}","video":false,"callId":"call-m","nowMs":1000}}"#
            ),
        );
        assert_eq!(phase_of(&a), ("calling".into(), "呼叫中".into()));
        let gen_a = action_generation(&out);
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.localOffer","generation":{gen_a},"sdp":"v=0 offer","nowMs":1100}}"#
            ),
        );
        let _ = deliver_call(&a, &b, &out, 1200);
        assert_eq!(phase_of(&b), ("ringing".into(), "响铃".into()));
        let out = call(&b, r#"{"method":"call.accept","nowMs":1300}"#);
        assert_eq!(phase_of(&b).0, "connecting");
        let gen_b = action_generation(&out);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"call.localAnswer","generation":{gen_b},"sdp":"v=0 answer","nowMs":1400}}"#
            ),
        );
        let _ = deliver_call(&b, &a, &out, 1500);
        for (engine, gen) in [(&a, gen_a), (&b, gen_b)] {
            let _ = call(
                engine,
                &format!(
                    r#"{{"method":"call.iceState","generation":{gen},"state":"connected","nowMs":2000}}"#
                ),
            );
        }
        assert_eq!(phase_of(&a), ("connected".into(), "已接通".into()));
        assert_eq!(phase_of(&b).0, "connected");

        // A 发音频帧:自动以 call_media signal 投 B
        // (sans-IO queued + signals 交壳)。
        let payload = base64_encode(&[1u8, 2, 3, 4, 5, 6]);
        let out = call(
            &a,
            &format!(
                r#"{{"method":"call.sendMediaFrame","kind":"audio","codec":"opus","payloadBase64":"{payload}","nowMs":2100}}"#
            ),
        );
        assert_eq!(out.get("accepted"), Some(&Value::Bool(true)), "out: {out:?}");
        assert_eq!(
            out.get("transport").and_then(|t| t.as_str()),
            Some("queued")
        );
        assert_eq!(out.get("delivered"), Some(&Value::Bool(false)));
        let signals = out.get("signals").and_then(|x| x.as_array()).unwrap().to_vec();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].get("to").and_then(|t| t.as_str()), Some(id_b.as_str()));
        let signal_payload = signals[0].get("payload").unwrap().clone();
        assert_eq!(
            signal_payload.get("kind").and_then(|k| k.as_str()),
            Some("call_media")
        );

        // route 到 B:callMediaFrame 事件 + state 媒体统计。
        let events = route_signal_payload(&b, &id_a, &signal_payload);
        let media = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("callMediaFrame"))
            .expect("callMediaFrame event");
        assert_eq!(
            media.get("payloadBase64").and_then(|p| p.as_str()),
            Some(payload.as_str())
        );
        assert_eq!(media.get("kind").and_then(|k| k.as_str()), Some("audio"));
        let state_b = call(&b, r#"{"method":"call.state"}"#);
        let call_b = state_b.get("call").unwrap();
        assert_eq!(
            call_b.get("mediaFramesReceived").and_then(|n| n.as_i64()),
            Some(1)
        );
        assert!(matches!(
            call_b.get("lastMediaAtMs"),
            Some(Value::Num(_))
        ));

        // 同帧重放被序号水位丢弃,统计不涨。
        let events = route_signal_payload(&b, &id_a, &signal_payload);
        assert!(!has_type(&events, "callMediaFrame"));
        let state_b = call(&b, r#"{"method":"call.state"}"#);
        assert_eq!(
            state_b
                .get("call")
                .and_then(|c| c.get("mediaFramesReceived"))
                .and_then(|n| n.as_i64()),
            Some(1)
        );

        // 挂断后双端 phase=ended/已结束。
        let out = call(&a, r#"{"method":"call.hangup","nowMs":3000}"#);
        let _ = deliver_call(&a, &b, &out, 3100);
        assert_eq!(phase_of(&a), ("ended".into(), "已结束".into()));
        assert_eq!(phase_of(&b), ("ended".into(), "已结束".into()));
    }

    #[test]
    fn backup_export_restore_roundtrip_and_rollback() {
        let a = temp_engine("backup-a", "Alice");
        let b = temp_engine("backup-b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());
        let b_dir = b.data_dir.clone().unwrap();

        // 短口令拒绝;正常导出。
        let out = call(&a, r#"{"method":"backup.export","passphrase":"123"}"#);
        assert_eq!(out.get("ok"), Some(&Value::Bool(false)));
        let out = call(&a, r#"{"method":"backup.export","passphrase":"secret1"}"#);
        assert_eq!(out.get("ok"), Some(&Value::Bool(true)), "out: {out:?}");
        let packed_b64 = out
            .get("dataBase64")
            .and_then(|s| s.as_str())
            .unwrap()
            .to_string();

        // inspect:错口令详细报错,正确口令回身份摘要。
        let out = call(
            &b,
            &format!(
                r#"{{"method":"backup.inspect","passphrase":"wrong-pass","dataBase64":"{packed_b64}"}}"#
            ),
        );
        assert_eq!(out.get("ok"), Some(&Value::Bool(false)));
        assert!(out
            .get("error")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .contains("口令"));
        let out = call(
            &b,
            &format!(
                r#"{{"method":"backup.inspect","passphrase":"secret1","dataBase64":"{packed_b64}"}}"#
            ),
        );
        assert_eq!(out.get("ok"), Some(&Value::Bool(true)));
        assert_eq!(
            out.get("deviceId").and_then(|s| s.as_str()),
            Some(id_a.as_str())
        );

        // 篡改包:校验失败且不动现有数据/不留待恢复标记。
        let mut tampered = base64_decode(&packed_b64).unwrap();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        let tampered_b64 = base64_encode(&tampered);
        let out = call(
            &b,
            &format!(
                r#"{{"method":"backup.restore","passphrase":"secret1","dataBase64":"{tampered_b64}"}}"#
            ),
        );
        assert_eq!(out.get("ok"), Some(&Value::Bool(false)));
        assert_eq!(out.get("restartRequired"), Some(&Value::Bool(false)));
        let out = call(&b, r#"{"method":"backup.state"}"#);
        assert_eq!(out.get("pendingRestore"), Some(&Value::Bool(false)));

        // onRestart 恢复:暂存+标记,重启(重建引擎)后生效。
        let out = call(
            &b,
            &format!(
                r#"{{"method":"backup.restore","passphrase":"secret1","dataBase64":"{packed_b64}"}}"#
            ),
        );
        assert_eq!(out.get("ok"), Some(&Value::Bool(true)), "out: {out:?}");
        assert_eq!(out.get("pendingRestore"), Some(&Value::Bool(true)));
        assert_eq!(out.get("restartRequired"), Some(&Value::Bool(true)));
        assert_eq!(b.identity.device_id, id_b, "重启前身份不变");
        drop(b);
        let b2 = build_engine(&format!(
            r#"{{"dataDir":{},"deviceName":"Bob"}}"#,
            Value::str(b_dir.to_string_lossy()).to_json()
        ))
        .unwrap();
        assert_eq!(b2.identity.device_id, id_a, "重启后身份已恢复为备份");
        let out = call(&b2, r#"{"method":"engine.info"}"#);
        assert_eq!(
            out.get("restore").and_then(|r| r.get("applied")),
            Some(&Value::Bool(true))
        );
        // 备份里的配对关系(A 已配对 B)一并恢复。
        assert!(b2.store.get_peer(&id_b).unwrap().is_some());
        drop(b2);

        // immediate 恢复:立即换文件+毒化引擎。
        let c = temp_engine("backup-c", "Carol");
        let c_dir = c.data_dir.clone().unwrap();
        let out = call(
            &c,
            &format!(
                r#"{{"method":"backup.restore","mode":"immediate","passphrase":"secret1","dataBase64":"{packed_b64}"}}"#
            ),
        );
        assert_eq!(
            out.get("restored"),
            Some(&Value::Bool(true)),
            "out: {out:?}"
        );
        assert_eq!(out.get("restartRequired"), Some(&Value::Bool(true)));
        assert!(dispatch(&c, r#"{"method":"call.state"}"#).is_err());
        let out = call(&c, r#"{"method":"backup.state"}"#);
        assert_eq!(out.get("restartRequired"), Some(&Value::Bool(true)));
        drop(c);
        let c2 = build_engine(&format!(
            r#"{{"dataDir":{},"deviceName":"Carol"}}"#,
            Value::str(c_dir.to_string_lossy()).to_json()
        ))
        .unwrap();
        assert_eq!(c2.identity.device_id, id_a);
        drop(c2);

        // 回滚:暂存缺文件时应用失败,原数据完整保留。
        let d = temp_engine("backup-d", "Dave");
        let d_dir = d.data_dir.clone().unwrap();
        let d_id = d.identity.device_id.clone();
        drop(d);
        let contents = validate_backup_contents(
            zip_read_whitelist(
                &BackupCodec::decrypt(&base64_decode(&packed_b64).unwrap(), "secret1").unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        let staging = stage_backup(&d_dir, &contents).unwrap();
        std::fs::remove_file(staging.join("identity.key")).unwrap();
        let outcome = apply_staged_restore(&d_dir, &staging);
        assert!(!outcome.applied);
        assert!(outcome.rolled_back, "message: {}", outcome.message);
        let meta = std::fs::read_to_string(d_dir.join("identity.json")).unwrap();
        assert!(meta.contains(&d_id), "回滚后原身份保留: {meta}");
        let _ = std::fs::remove_dir_all(&staging);
    }

    #[test]
    fn webrtc_ice_servers_sans_io() {
        let a = temp_engine("ice-a", "Alice");
        let now = 1_700_000_000_000i64;

        // 未连接/无缓存:空 + reason + pending,不伪造 TURN。
        let out = call(
            &a,
            &format!(r#"{{"method":"webrtc.iceServers","nowMs":{now}}}"#),
        );
        assert_eq!(
            out.get("iceServers").and_then(|v| v.as_array()).map(|x| x.len()),
            Some(0)
        );
        assert_eq!(out.get("hasTurn"), Some(&Value::Bool(false)));
        assert_eq!(out.get("pending"), Some(&Value::Bool(true)));
        assert!(out
            .get("reason")
            .and_then(|v| v.as_str())
            .map(|r| r.contains("not connected"))
            .unwrap_or(false));

        // 模拟 rendezvous 上线并收到服务端下发:走状态机帧入口。
        {
            let mut client = lock(&a.rendezvous);
            let out = client.start(now);
            let generation = match out.actions.as_slice() {
                [rendezvous::Action::Connect { generation }] => *generation,
                other => panic!("expected Connect, got {other:?}"),
            };
            client.handle_frame(
                generation,
                br#"{"type":"challenge","nonce":"0123456789abcdef0123456789abcdef"}"#,
                now,
                0,
            );
            let out = client.handle_frame(
                generation,
                br#"{"type":"hello_ok","serverTime":1700000000000}"#,
                now,
                0,
            );
            // hello_ok 预取 ice_servers。
            assert!(out
                .frames
                .iter()
                .any(|f| std::str::from_utf8(f).unwrap().contains("ice_servers")));
            client.handle_frame(
                generation,
                br#"{"type":"ice_servers","iceServers":[{"urls":["stun:turn.example.com:3478"]},{"urls":["turn:turn.example.com:3478?transport=udp","turns:turn.example.com:5349?transport=tcp"],"username":"1700003600:dev-a","credential":"abc123="}],"ttl":3600,"expiresAt":1700003600}"#,
                now,
                0,
            );
        }
        let out = call(
            &a,
            &format!(r#"{{"method":"webrtc.iceServers","nowMs":{now}}}"#),
        );
        assert_eq!(out.get("hasTurn"), Some(&Value::Bool(true)));
        assert_eq!(out.get("pending"), Some(&Value::Bool(false)));
        assert_eq!(out.get("ttl").and_then(|v| v.as_i64()), Some(3600));
        let servers = out.get("iceServers").and_then(|v| v.as_array()).unwrap();
        assert_eq!(servers.len(), 2);
        assert_eq!(
            servers[1].get("username").and_then(|v| v.as_str()),
            Some("1700003600:dev-a")
        );

        // 凭据过期:剔除 TURN 只留 STUN + reason + pending,
        // 且 outcome.frames 带刷新请求帧给壳写 WS。
        let later = now + 3_700_000;
        let out = call(
            &a,
            &format!(r#"{{"method":"webrtc.iceServers","nowMs":{later}}}"#),
        );
        assert_eq!(out.get("hasTurn"), Some(&Value::Bool(false)));
        assert_eq!(out.get("pending"), Some(&Value::Bool(true)));
        let servers = out.get("iceServers").and_then(|v| v.as_array()).unwrap();
        assert_eq!(servers.len(), 1, "expired TURN must be stripped");
        assert!(out
            .get("reason")
            .and_then(|v| v.as_str())
            .map(|r| r.contains("expired"))
            .unwrap_or(false));
        let frames = out.get("frames").and_then(|v| v.as_array()).unwrap();
        assert_eq!(frames.len(), 1, "refresh frame for shell to write");
    }

    #[test]
    fn remote_webrtc_signaling_between_two_engines() {
        let a = temp_engine("wrtc-a", "Alice");
        let b = temp_engine("wrtc-b", "Bob");
        pair_up(&a, &b);
        let (id_a, id_b) = (a.identity.device_id.clone(), b.identity.device_id.clone());
        let sdp = "v=0\\r\\no=- 1 2 IN IP4 127.0.0.1\\r\\ns=-\\r\\nt=0 0\\r\\n";

        // 无活动会话:offer/ice 报错,零字节上线。
        assert!(dispatch(
            &b,
            &format!(r#"{{"method":"remote.webrtcOffer","sdp":"{sdp}","nowMs":100}}"#)
        )
        .is_err());

        // A 申请、B 授权,建立已配对远控会话(B=被控)。
        let out = call(
            &a,
            &format!(
                r#"{{"method":"remote.request","peerId":"{id_b}","nowMs":1000,"permissions":{{"view":true,"input":true}}}}"#
            ),
        );
        let events = deliver(&a, &b, &out, 1100);
        assert!(has_type(&events, "remoteRequested"));
        let out = call(
            &b,
            &format!(
                r#"{{"method":"remote.respond","peerId":"{id_a}","accept":true,"nowMs":1200,"permissions":{{"view":true,"input":true}}}}"#
            ),
        );
        let events = deliver(&b, &a, &out, 1300);
        assert!(has_type(&events, "remoteAccepted"), "events: {events:?}");

        // 方向强制:主控不能 offer、被控不能 answer。
        assert!(dispatch(
            &a,
            &format!(r#"{{"method":"remote.webrtcOffer","sdp":"{sdp}","nowMs":1400}}"#)
        )
        .is_err());
        assert!(dispatch(
            &b,
            &format!(r#"{{"method":"remote.webrtcAnswer","sdp":"{sdp}","nowMs":1400}}"#)
        )
        .is_err());
        // 非 SDP 文本拒绝。
        assert!(dispatch(
            &b,
            r#"{"method":"remote.webrtcOffer","sdp":"hello","nowMs":1400}"#
        )
        .is_err());

        // 被控 offer → 主控收到 remoteWebRtcOffer(带 SDP)。
        let out = call(
            &b,
            &format!(r#"{{"method":"remote.webrtcOffer","sdp":"{sdp}","nowMs":1500}}"#),
        );
        assert_eq!(
            out.get("webrtc")
                .and_then(|w| w.get("phase"))
                .and_then(|x| x.as_str()),
            Some("offered")
        );
        let events = deliver(&b, &a, &out, 1600);
        let offer = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("remoteWebRtcOffer"))
            .expect("controller receives offer");
        assert!(offer
            .get("sdp")
            .and_then(|x| x.as_str())
            .map(|x| x.starts_with("v=0"))
            .unwrap_or(false));

        // 主控 answer + 双向 trickle ICE + iceComplete。
        let out = call(
            &a,
            &format!(r#"{{"method":"remote.webrtcAnswer","sdp":"{sdp}","nowMs":1700}}"#),
        );
        let events = deliver(&a, &b, &out, 1800);
        assert!(has_type(&events, "remoteWebRtcAnswer"), "events: {events:?}");
        let out = call(
            &b,
            r#"{"method":"remote.webrtcIce","candidate":"candidate:1 1 udp 2130706431 127.0.0.1 9 typ host","sdpMid":"0","sdpMLineIndex":0,"nowMs":1900}"#,
        );
        let events = deliver(&b, &a, &out, 2000);
        let ice = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("remoteWebRtcIce"))
            .expect("controller receives ice");
        assert_eq!(
            ice.get("sdpMid").and_then(|x| x.as_str()),
            Some("0")
        );
        let out = call(
            &a,
            r#"{"method":"remote.webrtcIceComplete","nowMs":2100}"#,
        );
        let events = deliver(&a, &b, &out, 2200);
        assert!(has_type(&events, "remoteWebRtcIceComplete"));

        // state 上报协商阶段;伪造 sessionId 的入站信令被丢弃。
        let state = call(&b, r#"{"method":"remote.state"}"#);
        assert_eq!(
            state
                .get("remote")
                .and_then(|r| r.get("webrtc"))
                .and_then(|w| w.get("phase"))
                .and_then(|x| x.as_str()),
            Some("negotiating")
        );
        let forged = obj(vec![
            ("kind", sv("remote_webrtc")),
            ("v", iv(1)),
            ("sessionId", sv("999999")),
            (
                "signal",
                obj(vec![("type", sv("answer")), ("sdp", sv("v=0 forged"))]),
            ),
        ]);
        let req = obj(vec![
            ("method", sv("remote.handleSignal")),
            ("from", sv(&id_a)),
            ("payload", forged),
            ("nowMs", iv(2300)),
        ])
        .to_json();
        let out = call(&b, &req);
        assert!(has_type(&events_of(&out), "remoteWebRtcDropped"));

        // bye 回退:阶段 closed,会话本身仍在(JPEG 可继续)。
        let out = call(
            &a,
            r#"{"method":"remote.webrtcBye","reason":"ice-failed","nowMs":2400}"#,
        );
        let events = deliver(&a, &b, &out, 2500);
        assert!(has_type(&events, "remoteWebRtcBye"));
        let state = call(&b, r#"{"method":"remote.state"}"#);
        let remote = state.get("remote").unwrap();
        assert_eq!(
            remote.get("state").and_then(|x| x.as_str()),
            Some("active")
        );
        assert_eq!(
            remote
                .get("webrtc")
                .and_then(|w| w.get("phase"))
                .and_then(|x| x.as_str()),
            Some("closed")
        );
    }
}
