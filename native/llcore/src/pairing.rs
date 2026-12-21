//! pairing 配对状态机:与 Dart `core/lib/src/pairing/pairing.dart`
//! 逐项对齐,线协议零变更。
//!
//! 形态为 sans-IO:不持有 socket / gRPC channel。传输层把收到的
//! PairingService RPC 请求消息交给本模块,模块返回要回给对端的响应
//! 消息与要通知 UI / 引擎的 [`Event`];主动配对同理,模块产出请求
//! 消息,传输层投递后把响应与 TLS 观测指纹交回。时钟由调用方注入
//! (`now_ms`),过期判定不读系统时间,便于确定性测试;生产门面传
//! `store::now_ms()` 即可。
//!
//! 信任模型与 Dart 版一致:TOFU + SAS PIN。两阶段提交——响应方
//! 用户同意后只暂存(签发令牌 + confirm nonce,不落库),发起方核验
//! TLS 观测指纹后回发身份私钥签名
//! `"pair-confirm-v1|requestId|nonce|responderFingerprint"`,响应方
//! 用请求携带的证书公钥验签通过才 `upsert_peer`;发起方发现中间人
//! 而放弃时,响应方不会留下可被冒充的信任条目。落库令牌为 ECDH
//! 轮换值([`crate::crypto::rotate_session_token`]),配对会话令牌
//! 不兼任长期凭据。
//!
//! 与 Dart 版的形态差异(语义等价):
//! - Dart `requestPair` 挂起 future 等 UI `respond`;sans-IO 下
//! [`PairingManager::on_pair_request`] 只登记挂起并产出
//! [`Event::PairRequested`],传输层须按 request_id 保留 RPC,
//! 直到 `respond` / `on_cancel_pair` / [`PairingManager::tick`]
//! 产出对应的 [`Completion`] 再回响应。挂起请求可经
//! [`PairingManager::pending_requests`] 回放,UI 订阅晚到不丢请求
//! (对应 Dart `requests` 流的订阅回放)。
//! - Dart 回调 `onPeersChanged` / `onPeerRemoved` /
//! `onPeerDataWipe` 统一为 [`Event`] 产出;`answerDeliveries`
//! 流对应 [`Event::AnswerDelivered`]。
//! - Dart 抛错路径(OOB 入账校验、令牌轮换失败)返回
//! [`crate::error::Error`];RPC 层拒绝仍走响应消息的
//! `accepted=false` / `ok=false` + message,文案与 Dart 一致。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::crypto::rotate_session_token;
use crate::error::{Error, Result};
use crate::identity::{compute_sas_pin, fingerprint_of_cert_der, Identity};
use crate::oob::OobBlob;
use crate::store::{Message, Peer, Store};
use crate::util::{base64_encode, hex_encode};

/// 发现层协议版本(与 Dart `DiscoveryProtocol.version` 一致;
/// v2:发现宣告强制签名 + 时间戳新鲜度)。
pub const PROTOCOL_VERSION: &str = "2";

/// 同时挂起的配对请求上限(与 Dart `_maxPending` 一致)。
pub const MAX_PENDING: usize = 3;
/// 请求频次窗口:30s 内同一来源主机超过 8 次即限流。
pub const RATE_WINDOW_MS: i64 = 30_000;
pub const RATE_LIMIT: usize = 8;
/// 两阶段暂存有效期(同意后等 ConfirmPair)。
pub const STAGED_TTL_MS: i64 = 30_000;
/// tap 一次性令牌窗口。
pub const TAP_TOKEN_TTL_MS: i64 = 2 * 60_000;
/// OOB 远程邀请(offer/answer)有效期。
pub const OFFER_TTL_MS: i64 = 10 * 60_000;
/// 默认等待用户批准超时(与 Dart `requestTimeout` 一致)。
pub const DEFAULT_REQUEST_TIMEOUT_MS: i64 = 60_000;

// ------------------------------------------------------------ protobuf
//
// 配对 RPC 消息的编解码,字段号按 proto/littlelaw.proto。规则与
// proto.rs 一致:proto3 默认值省略编码;未知字段(含已知字段号但
// wire type 不符者)保留原始字节,重编码附在已知字段之后;奇异
// 字段重复出现 last-wins(子消息整体替换,不做合并);字符串做
// UTF-8 校验;截断 / varint 溢出 / 非法 wire type / 字段号越界
// 报 Error::Format。proto.rs 的原语未公开,此处独立实现一份。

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

fn put_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    put_varint(out, ((field as u64) << 3) | wire as u64);
}

fn put_len_delim(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_tag(out, field, 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_i32(out: &mut Vec<u8>, field: u32, v: i32) {
    if v != 0 {
        put_tag(out, field, 0);
        // 符号扩展到 64 位:负数写满 10 字节,与 Dart 一致。
        put_varint(out, v as i64 as u64);
    }
}

fn put_bool(out: &mut Vec<u8>, field: u32, v: bool) {
    if v {
        put_tag(out, field, 0);
        out.push(1);
    }
}

fn put_str(out: &mut Vec<u8>, field: u32, v: &str) {
    if !v.is_empty() {
        put_len_delim(out, field, v.as_bytes());
    }
}

fn put_bytes(out: &mut Vec<u8>, field: u32, v: &[u8]) {
    if !v.is_empty() {
        put_len_delim(out, field, v);
    }
}

/// 子消息字段:Some 即编码(全默认值也写空子消息,保留存在性)。
fn put_msg(out: &mut Vec<u8>, field: u32, v: &Option<DeviceInfo>) {
    if let Some(info) = v {
        put_len_delim(out, field, &info.encode());
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn read_varint(&mut self) -> Result<u64> {
        let mut v: u64 = 0;
        for i in 0..10 {
            let Some(&b) = self.buf.get(self.pos) else {
                return Err(Error::Format("proto: truncated varint"));
            };
            self.pos += 1;
            if i == 9 && b > 1 {
                return Err(Error::Format("proto: varint overflow"));
            }
            v |= ((b & 0x7f) as u64) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        unreachable!("10th byte with continuation bit is rejected above")
    }

    fn read_tag(&mut self) -> Result<(u32, u8)> {
        let v = self.read_varint()?;
        if v > u32::MAX as u64 {
            return Err(Error::Format("proto: tag overflow"));
        }
        let field = (v >> 3) as u32;
        let wire = (v & 7) as u8;
        if field == 0 {
            return Err(Error::Format("proto: field number 0"));
        }
        if field > 536_870_911 {
            return Err(Error::Format("proto: field number out of range"));
        }
        if !matches!(wire, 0 | 1 | 2 | 5) {
            return Err(Error::Format("proto: invalid wire type"));
        }
        Ok((field, wire))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.read_varint()?;
        let rest = (self.buf.len() - self.pos) as u64;
        if len > rest {
            return Err(Error::Format("proto: truncated length-delimited field"));
        }
        let start = self.pos;
        self.pos += len as usize;
        Ok(&self.buf[start..self.pos])
    }

    fn read_string(&mut self) -> Result<String> {
        let bytes = self.read_bytes()?;
        match std::str::from_utf8(bytes) {
            Ok(s) => Ok(s.to_owned()),
            Err(_) => Err(Error::Format("proto: invalid utf-8 in string field")),
        }
    }

    fn skip(&mut self, wire: u8) -> Result<()> {
        match wire {
            0 => {
                self.read_varint()?;
            }
            1 => self.advance(8)?,
            2 => {
                self.read_bytes()?;
            }
            5 => self.advance(4)?,
            _ => return Err(Error::Format("proto: invalid wire type")),
        }
        Ok(())
    }

    fn advance(&mut self, n: usize) -> Result<()> {
        if self.buf.len() - self.pos < n {
            return Err(Error::Format("proto: truncated fixed-width field"));
        }
        self.pos += n;
        Ok(())
    }
}

/// 逐字段解码:`handle(field, wire, reader)` 返回 true 表示已消费
/// 该字段值,false 表示按未知字段跳过并保留原始字节(tag + 值)。
/// 返回收集到的未知字段字节。
fn decode_fields(
    data: &[u8],
    mut handle: impl FnMut(u32, u8, &mut Reader) -> Result<bool>,
) -> Result<Vec<u8>> {
    let mut reader = Reader { buf: data, pos: 0 };
    let mut unknown = Vec::new();
    while reader.pos < data.len() {
        let start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        if !handle(field, wire, &mut reader)? {
            reader.skip(wire)?;
            unknown.extend_from_slice(&data[start..reader.pos]);
        }
    }
    Ok(unknown)
}

/// 设备身份信息(proto `DeviceInfo`)。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub cert_fingerprint: String,
    pub port: i32,
    pub protocol_version: String,
    pub device_model: String,
    pub cert_der: Vec<u8>,
    pub unknown: Vec<u8>,
}

impl DeviceInfo {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, 1, &self.device_id);
        put_str(&mut out, 2, &self.device_name);
        put_str(&mut out, 3, &self.platform);
        put_str(&mut out, 4, &self.cert_fingerprint);
        put_i32(&mut out, 5, self.port);
        put_str(&mut out, 6, &self.protocol_version);
        put_str(&mut out, 7, &self.device_model);
        put_bytes(&mut out, 8, &self.cert_der);
        out.extend_from_slice(&self.unknown);
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut m = DeviceInfo::default();
        m.unknown = decode_fields(data, |field, wire, r| {
            Ok(match (field, wire) {
                (1, 2) => {
                    m.device_id = r.read_string()?;
                    true
                }
                (2, 2) => {
                    m.device_name = r.read_string()?;
                    true
                }
                (3, 2) => {
                    m.platform = r.read_string()?;
                    true
                }
                (4, 2) => {
                    m.cert_fingerprint = r.read_string()?;
                    true
                }
                (5, 0) => {
                    m.port = r.read_varint()? as u32 as i32;
                    true
                }
                (6, 2) => {
                    m.protocol_version = r.read_string()?;
                    true
                }
                (7, 2) => {
                    m.device_model = r.read_string()?;
                    true
                }
                (8, 2) => {
                    m.cert_der = r.read_bytes()?.to_vec();
                    true
                }
                _ => false,
            })
        })?;
        Ok(m)
    }
}

macro_rules! pair_message {
($name:ident { $( $field:ident: $ty:ty = $num:literal / $kind:ident),* $(,)?}) => {
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct $name {
$( pub $field: $ty,)*
pub unknown: Vec<u8>,
}
impl $name {
pub fn encode(&self) -> Vec<u8> {
let mut out = Vec::new();
$( pair_message!(@put $kind, &mut out, $num, &self.$field);)*
out.extend_from_slice(&self.unknown);
out
}
pub fn decode(data: &[u8]) -> Result<Self> {
let mut m = $name::default();
m.unknown = decode_fields(data, |field, wire, r| {
Ok(match (field, wire) {
$( ($num, pair_message!(@wire $kind)) => {
pair_message!(@read $kind, m.$field, r);
true
})*
_ => false,
})
})?;
Ok(m)
}
}
};
(@wire bool) => { 0};
(@wire str) => { 2};
(@wire bytes) => { 2};
(@wire info) => { 2};
(@put bool, $out:expr, $num:literal, $v:expr) => { put_bool($out, $num, *$v)};
(@put str, $out:expr, $num:literal, $v:expr) => { put_str($out, $num, $v)};
(@put bytes, $out:expr, $num:literal, $v:expr) => { put_bytes($out, $num, $v)};
(@put info, $out:expr, $num:literal, $v:expr) => { put_msg($out, $num, $v)};
(@read bool, $dst:expr, $r:expr) => { $dst = $r.read_varint()?!= 0};
(@read str, $dst:expr, $r:expr) => { $dst = $r.read_string()?};
(@read bytes, $dst:expr, $r:expr) => { $dst = $r.read_bytes()?.to_vec()};
(@read info, $dst:expr, $r:expr) => { $dst = Some(DeviceInfo::decode($r.read_bytes()?)?)};
}

pair_message!(PairRequest {
requester: Option<DeviceInfo> = 1 / info,
request_id: String = 2 / str,
});
pair_message!(PairResponse {
accepted: bool = 1 / bool,
responder: Option<DeviceInfo> = 2 / info,
session_token: Vec<u8> = 3 / bytes,
message: String = 4 / str,
confirm_nonce: String = 5 / str,
});
pair_message!(PairConfirmRequest {
request_id: String = 1 / str,
requester_id: String = 2 / str,
signature: Vec<u8> = 3 / bytes,
});
pair_message!(PairConfirmResponse {
    ok: bool = 1 / bool,
    message: String = 2 / str,
});
pair_message!(TapPairRequest {
requester: Option<DeviceInfo> = 1 / info,
tap_token: String = 2 / str,
});
pair_message!(TapPairResponse {
accepted: bool = 1 / bool,
responder: Option<DeviceInfo> = 2 / info,
session_token: Vec<u8> = 3 / bytes,
message: String = 4 / str,
});
pair_message!(DeliverAnswerRequest {
requester: Option<DeviceInfo> = 1 / info,
offer_token: String = 2 / str,
answer_blob: String = 3 / str,
});
pair_message!(DeliverAnswerResponse {
    ok: bool = 1 / bool,
    message: String = 2 / str,
});
pair_message!(PairCancelRequest {
    request_id: String = 1 / str,
    requester_id: String = 2 / str,
});
pair_message!(PairCancelResponse {
    ok: bool = 1 / bool,
});
pair_message!(UnpairRequest {
    device_id: String = 1 / str,
});
pair_message!(UnpairResponse {
    ok: bool = 1 / bool,
});

// ------------------------------------------------------------ 事件/结果

/// 待用户批准的配对请求(UI 弹出 PIN 核对框;对应 Dart
/// `PairRequestEvent`,completer 由 sans-IO 的 Completion 替代)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRequest {
    pub request_id: String,
    pub requester: DeviceInfo,
    pub pin: String,
    pub host: String,
    /// 等待批准截止时刻(注入时钟口径);到期由 tick 产出拒绝完成。
    pub deadline_ms: i64,
}

/// 挂起的 RequestPair RPC 的最终响应:传输层按 request_id 找到
/// 等待中的 RPC 并回送 response。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub request_id: String,
    pub response: PairResponse,
}

/// 配对层事件(UI / 引擎消费)。对应 Dart 回调与广播流:
/// PairRequested≈requests 流,PeersChanged≈onPeersChanged,
/// PeerRemoved≈onPeerRemoved+onPeerDataWipe(removed_messages
/// 供引擎清理收件目录附件),AnswerDelivered≈answerDeliveries 流。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    PairRequested(PendingRequest),
    PeersChanged,
    PeerPaired {
        peer: Peer,
    },
    PeerRemoved {
        device_id: String,
        device_name: String,
        /// 是否由对端发起解绑。
        remote: bool,
        removed_messages: Vec<Message>,
    },
    AnswerDelivered {
        answer_blob: String,
    },
}

/// 服务端收到 PairRequest 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestOutcome {
    /// 已挂起等待用户批准;events 含 PairRequested,completions
    /// 为被同设备新请求顶掉的旧挂起(须回送拒绝响应)。
    Pending {
        event: PendingRequest,
        completions: Vec<Completion>,
        events: Vec<Event>,
    },
    /// 校验未过,立即回送拒绝响应;completions 为本次清扫/顶替
    /// 产出的旧挂起拒绝(不能因新请求被拒而丢弃)。
    Rejected {
        response: PairResponse,
        completions: Vec<Completion>,
    },
}

/// UI 响应挂起请求 / 取消 / 超时清扫的产出。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolveOutcome {
    pub completions: Vec<Completion>,
    pub events: Vec<Event>,
}

/// ConfirmPair 处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmOutcome {
    pub response: PairConfirmResponse,
    pub events: Vec<Event>,
}

/// CancelPair 处理结果;completion 为被取消挂起的拒绝响应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelOutcome {
    pub response: PairCancelResponse,
    pub completion: Option<Completion>,
}

/// PairWithTap 处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapOutcome {
    pub response: TapPairResponse,
    pub events: Vec<Event>,
}

/// DeliverAnswer 处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverOutcome {
    pub response: DeliverAnswerResponse,
    pub events: Vec<Event>,
}

/// Unpair RPC 处理结果。Dart 版以 gRPC 错误区分未认证与设备不符,
/// sans-IO 下用枚举产出,传输层映射回 gRPC status。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnpairOutcome {
    Done {
        response: UnpairResponse,
        events: Vec<Event>,
    },
    /// 调用方令牌无效 / 缺失(Dart: unauthenticated)。
    Unauthorized,
    /// 请求 device_id 与已认证调用方不一致(Dart: permissionDenied)。
    DeviceMismatch,
}

/// 本地主动解绑结果:peer 快照供传输层拨号通知对方(成功后调
/// [`PairingManager::confirm_unpair_delivered`] 清 outbox;失败
/// 留在 outbox 待补发,与 Dart `unpairWith` 同序:先入箱+本地清)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUnpairOutcome {
    pub peer: Option<Peer>,
    pub events: Vec<Event>,
}

/// 主动配对(PairRequest 两阶段 / Tap 单阶段)客户端结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientOutcome {
    /// 指纹核验通过,传输层须把 request 发给响应方 ConfirmPair,
    /// 再把 PairConfirmResponse 交回 `on_confirm_response` 落库。
    Confirm {
        request: PairConfirmRequest,
    },
    /// 配对完成且已落库。token 为轮换后的长期令牌。
    Paired {
        peer_info: DeviceInfo,
        token: String,
        observed_fingerprint: String,
        events: Vec<Event>,
    },
    Rejected {
        message: String,
    },
}

/// 取消主动配对时要发出的 CancelPair 及其目标地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingCancel {
    pub request: PairCancelRequest,
    pub host: String,
    pub port: i32,
}

/// OOB 入账(accept offer/answer)结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OobOutcome {
    pub peer: Peer,
    pub events: Vec<Event>,
}

// ------------------------------------------------------------ 内部状态

/// 两阶段暂存:用户已同意、令牌已签发,等发起方签名确认。
struct StagedPairing {
    peer: Peer,
    /// 配对会话令牌(轮换前原值)。
    token: String,
    nonce: String,
    expires_at_ms: i64,
}

/// 客户端两阶段暂存:响应已核验、Confirm 已产出,等确认回执落库。
struct ClientStaged {
    responder: DeviceInfo,
    offer_token: String,
    host: String,
    port: i32,
    observed_fingerprint: String,
}

struct Outgoing {
    request_id: String,
    host: String,
    port: i32,
}

#[derive(Default)]
struct State {
    /// 挂起请求,插入序(UI 回放顺序与 Dart Map 一致)。
    pending: Vec<PendingRequest>,
    staged: HashMap<String, StagedPairing>,
    /// 每来源主机的请求时刻(弹窗骚扰 / 槽位占满 DoS 防护)。
    request_rates: HashMap<String, Vec<i64>>,
    /// 主动配对:目标设备 ID → 登记信息(取消定位用)。
    outgoing: HashMap<String, Outgoing>,
    /// 客户端暂存:request_id → 待确认回执落库条目。
    client_staged: HashMap<String, ClientStaged>,
    tap_token: Option<(String, i64)>,
    /// 邀请方进行中的 offer 令牌及生成时刻。
    pending_offer: Option<(String, i64)>,
    /// 受邀方暂存的 offer 令牌(deliverAnswer 出示用)。
    pending_delivery_token: Option<String>,
}

// ------------------------------------------------------------ 工具

/// 生成 32 字节随机令牌的 SHA-256 hex(与 Dart `Auth.newToken` 同形)。
fn new_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    if !llcrypto::random_bytes(&mut bytes) {
        return Err(Error::Io("random source failed".into()));
    }
    Ok(hex_encode(&llcrypto::sha256(&bytes)))
}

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

/// 常量时间比较(令牌比对,防时序侧信道;与 Dart 同口径)。
fn constant_time_equals(a: &str, b: &str) -> bool {
    let (ba, bb) = (a.as_bytes(), b.as_bytes());
    if ba.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..ba.len() {
        diff |= ba[i] ^ bb[i];
    }
    diff == 0
}

pub(crate) fn platform_name() -> &'static str {
    if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

fn rejected_response(message: &str) -> PairResponse {
    PairResponse {
        accepted: false,
        message: message.to_string(),
        ..PairResponse::default()
    }
}

// ------------------------------------------------------------ 管理器

/// 配对管理器:服务端状态机 + 主动配对客户端 + OOB/tap 窗口。
/// 线程安全(内部 Mutex),方法均为 &self 同步调用。
pub struct PairingManager {
    identity: Identity,
    cert_der: Vec<u8>,
    platform: String,
    store: Arc<Store>,
    grpc_port: Mutex<i32>,
    request_timeout_ms: i64,
    state: Mutex<State>,
}

impl PairingManager {
    pub fn new(identity: Identity, store: Arc<Store>, grpc_port: i32) -> Result<Self> {
        Self::with_platform(identity, store, grpc_port, platform_name())
    }

    /// 平台名由原生壳注入时用(如 iOS 壳在 macOS 上构建测试)。
    pub fn with_platform(
        identity: Identity,
        store: Arc<Store>,
        grpc_port: i32,
        platform: &str,
    ) -> Result<Self> {
        let cert_der = identity.cert_der()?;
        // 私钥提前校验:签名/ECDH 轮换在配对中途才发现坏钥匙
        // 会留下半成品状态。
        identity.private_scalar()?;
        Ok(PairingManager {
            identity,
            cert_der,
            platform: platform.to_string(),
            store,
            grpc_port: Mutex::new(grpc_port),
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            state: Mutex::new(State::default()),
        })
    }

    /// 等待用户批准超时(默认 60s,与 Dart 构造参数对应)。
    pub fn set_request_timeout_ms(&mut self, timeout_ms: i64) {
        self.request_timeout_ms = timeout_ms;
    }

    /// gRPC 实际绑定端口回填(47520 被占退化随机端口时,配对
    /// 广播 / myInfo 用;与 Dart 可变 grpcPort 对应)。
    pub fn set_grpc_port(&self, port: i32) {
        *self.grpc_port.lock().unwrap() = port;
    }

    pub fn my_info(&self) -> DeviceInfo {
        DeviceInfo {
            device_id: self.identity.device_id.clone(),
            device_name: self.identity.device_name.clone(),
            platform: self.platform.clone(),
            cert_fingerprint: self.identity.fingerprint.clone(),
            port: *self.grpc_port.lock().unwrap(),
            protocol_version: PROTOCOL_VERSION.to_string(),
            device_model: self.identity.device_model.clone(),
            cert_der: self.cert_der.clone(),
            unknown: Vec::new(),
        }
    }

    /// 主动方在配对界面展示的 PIN(与对端弹窗同源)。
    pub fn pin_for(&self, peer_fingerprint: &str) -> String {
        compute_sas_pin(&self.identity.fingerprint, peer_fingerprint)
    }

    /// 入账前统一校验(主动/带外入账路径共用):返回拒绝原因,
    /// None=通过。与 Dart `_ingressRejection` 逐项一致。
    fn ingress_rejection(
        &self,
        device_id: &str,
        cert_fingerprint: &str,
        cert_der: &[u8],
        expected_device_id: Option<&str>,
    ) -> Result<Option<&'static str>> {
        if device_id.is_empty() || device_id == self.identity.device_id {
            return Ok(Some("invalid peer device id"));
        }
        if let Some(expected) = expected_device_id {
            if !expected.is_empty() && device_id != expected {
                return Ok(Some("peer device id mismatch"));
            }
        }
        if cert_fingerprint.len() != 64 {
            return Ok(Some("invalid peer fingerprint"));
        }
        if cert_der.is_empty() {
            return Ok(Some(
                "peer cert missing; upgrade the other device and re-pair",
            ));
        }
        if fingerprint_of_cert_der(cert_der) != cert_fingerprint {
            return Ok(Some("peer cert invalid"));
        }
        if let Some(existing) = self.store.get_peer(device_id)? {
            if existing.cert_fingerprint != cert_fingerprint {
                return Ok(Some("fingerprint changed; unpair first"));
            }
        }
        Ok(None)
    }

    /// 配对成功入库前清理上次解绑留下的墓碑系统消息。
    fn purge_tombstone_for(&self, device_id: &str) -> Result<()> {
        let conv_id = Store::conv_id_for(&self.identity.device_id, device_id);
        self.store.purge_tombstones(&conv_id)
    }

    fn peer_from_info(
        &self,
        info: &DeviceInfo,
        token: String,
        host: Option<String>,
        port: Option<i64>,
        now_ms: i64,
    ) -> Peer {
        Peer {
            device_id: info.device_id.clone(),
            device_name: info.device_name.clone(),
            platform: info.platform.clone(),
            cert_fingerprint: info.cert_fingerprint.clone(),
            token,
            device_model: info.device_model.clone(),
            cert_der_base64: base64_encode(&info.cert_der),
            last_host: host,
            last_port: port,
            paired_at_ms: now_ms,
            ..Peer::default()
        }
    }

    fn rotate(&self, offer_token: &str, peer_cert_der: &[u8]) -> Result<String> {
        rotate_session_token(&self.identity.private_scalar()?, peer_cert_der, offer_token)
    }

    // -------------------------------------------------------- 服务端

    fn rate_limited(state: &mut State, host: &str, now_ms: i64) -> bool {
        let list = state.request_rates.entry(host.to_string()).or_default();
        list.push(now_ms);
        list.retain(|t| now_ms - t <= RATE_WINDOW_MS);
        list.len() > RATE_LIMIT
    }

    /// 淘汰过期挂起/暂存,返回过期挂起的拒绝完成。
    fn sweep(state: &mut State, now_ms: i64) -> Vec<Completion> {
        let mut completions = Vec::new();
        state.pending.retain(|e| {
            if e.deadline_ms <= now_ms {
                completions.push(Completion {
                    request_id: e.request_id.clone(),
                    response: rejected_response("rejected or timeout"),
                });
                false
            } else {
                true
            }
        });
        state.staged.retain(|_, s| s.expires_at_ms > now_ms);
        completions
    }

    /// 服务端收到 RequestPair:校验通过则挂起并产出
    /// PairRequested 事件,等 UI respond / cancel / 超时完成。
    /// `host` 为传输层观测到的真实来源地址(限流键与 lastHost;
    /// 不要用:authority,那是本机拨号目标,会让所有来源共用一桶)。
    pub fn on_pair_request(
        &self,
        request: &PairRequest,
        host: &str,
        now_ms: i64,
    ) -> Result<RequestOutcome> {
        let requester = request.requester.clone().unwrap_or_default();
        // 基础校验(顺序与 Dart 一致:先身份/版本/证书,再限流,
        // 避免无效请求也占限流桶?——Dart 顺序即如此,保持)。
        if requester.device_id.is_empty()
            || requester.cert_fingerprint.len() != 64
            || requester.device_id == self.identity.device_id
        {
            return Ok(RequestOutcome::Rejected {
                response: rejected_response("invalid request"),
                completions: Vec::new(),
            });
        }
        if requester.protocol_version != PROTOCOL_VERSION {
            return Ok(RequestOutcome::Rejected {
                response: rejected_response("protocol version mismatch"),
                completions: Vec::new(),
            });
        }
        // 请求方证书必须携带且与宣称指纹一致(两阶段验签依据)。
        if requester.cert_der.is_empty()
            || fingerprint_of_cert_der(&requester.cert_der) != requester.cert_fingerprint
        {
            return Ok(RequestOutcome::Rejected {
                response: rejected_response("requester cert invalid"),
                completions: Vec::new(),
            });
        }

        let mut state = self.state.lock().unwrap();
        if Self::rate_limited(&mut state, host, now_ms) {
            return Ok(RequestOutcome::Rejected {
                response: rejected_response("too many requests"),
                completions: Vec::new(),
            });
        }
        // 先淘汰过期挂起,再查容量(顺序颠倒会让 stale 占槽位)。
        let mut completions = Self::sweep(&mut state, now_ms);
        if state.pending.len() >= MAX_PENDING {
            return Ok(RequestOutcome::Rejected {
                response: rejected_response("too many pending"),
                completions,
            });
        }
        // 同一设备重复请求:踢掉旧的,以新的为准。必须同时匹配
        // 证书指纹,否则任意主机自报他人 deviceId 即可顶掉
        // 正在进行的配对。
        let mut i = 0;
        while i < state.pending.len() {
            let e = &state.pending[i];
            if e.requester.device_id == requester.device_id
                && e.requester.cert_fingerprint == requester.cert_fingerprint
            {
                let old = state.pending.remove(i);
                completions.push(Completion {
                    request_id: old.request_id,
                    response: rejected_response("rejected or timeout"),
                });
            } else {
                i += 1;
            }
        }
        // requestId 冲突防护:同 ID 不同设备 → 拒绝,防覆盖他人
        // 挂起请求后 respond() 批准了覆盖者。
        if !request.request_id.is_empty() {
            if let Some(conflict) = state
                .pending
                .iter()
                .find(|e| e.request_id == request.request_id)
            {
                if conflict.requester.device_id != requester.device_id {
                    return Ok(RequestOutcome::Rejected {
                        response: rejected_response("request id conflict"),
                        completions,
                    });
                }
            }
        }
        // 已配对设备重新配对:指纹一致允许(幂等),变化必须先解绑。
        if let Some(existing) = self.store.get_peer(&requester.device_id)? {
            if existing.cert_fingerprint != requester.cert_fingerprint {
                return Ok(RequestOutcome::Rejected {
                    response: rejected_response("fingerprint changed; unpair first"),
                    completions,
                });
            }
        }

        let pin = compute_sas_pin(&self.identity.fingerprint, &requester.cert_fingerprint);
        let event = PendingRequest {
            request_id: if request.request_id.is_empty() {
                uuid_v4()?
            } else {
                request.request_id.clone()
            },
            requester,
            pin,
            host: host.to_string(),
            deadline_ms: now_ms + self.request_timeout_ms,
        };
        state.pending.push(event.clone());
        Ok(RequestOutcome::Pending {
            events: vec![Event::PairRequested(event.clone())],
            event,
            completions,
        })
    }

    /// 当前挂起请求快照(UI 订阅晚到时回放补弹)。只返回未过期
    /// 条目;过期条目的拒绝完成由 tick/respond 产出,不在此吞掉。
    pub fn pending_requests(&self, now_ms: i64) -> Vec<PendingRequest> {
        self.state
            .lock()
            .unwrap()
            .pending
            .iter()
            .filter(|e| e.deadline_ms > now_ms && !e.requester.device_id.is_empty())
            .cloned()
            .collect()
    }

    /// 用户响应配对请求(UI 调用)。同意则签发令牌并
    /// (不落库),完成响应携带 confirm nonce;拒绝/已过期完成
    /// 为拒绝。未知 request_id 返回空产出(幂等)。
    pub fn respond(&self, request_id: &str, accept: bool, now_ms: i64) -> Result<ResolveOutcome> {
        let mut state = self.state.lock().unwrap();
        let mut completions = Self::sweep(&mut state, now_ms);
        let Some(pos) = state
            .pending
            .iter()
            .position(|e| e.request_id == request_id)
        else {
            return Ok(ResolveOutcome {
                completions,
                events: Vec::new(),
            });
        };
        let event = state.pending.remove(pos);
        if !accept {
            completions.push(Completion {
                request_id: event.request_id,
                response: rejected_response("rejected or timeout"),
            });
            return Ok(ResolveOutcome {
                completions,
                events: Vec::new(),
            });
        }
        let token = new_token()?;
        let nonce = new_token()?[..32].to_string();
        let peer = self.peer_from_info(
            &event.requester,
            token.clone(),
            Some(event.host.clone()),
            Some(event.requester.port as i64),
            now_ms,
        );
        state.staged.insert(
            event.request_id.clone(),
            StagedPairing {
                peer,
                token: token.clone(),
                nonce: nonce.clone(),
                expires_at_ms: now_ms + STAGED_TTL_MS,
            },
        );
        completions.push(Completion {
            request_id: event.request_id,
            response: PairResponse {
                accepted: true,
                responder: Some(self.my_info()),
                session_token: token.into_bytes(),
                message: String::new(),
                confirm_nonce: nonce,
                unknown: Vec::new(),
            },
        });
        Ok(ResolveOutcome {
            completions,
            events: Vec::new(),
        })
    }

    /// 周期清扫:过期挂起产出拒绝完成,过期暂存作废。传输层/
    /// 引擎定时调用(或每次 RPC 前调用)。
    pub fn tick(&self, now_ms: i64) -> ResolveOutcome {
        let mut state = self.state.lock().unwrap();
        ResolveOutcome {
            completions: Self::sweep(&mut state, now_ms),
            events: Vec::new(),
        }
    }

    /// 两阶段第二阶段:验签通过才落库。签名内容
    /// "pair-confirm-v1|requestId|nonce|responderFingerprint",
    /// 用请求时携带的证书公钥验——纯转发者无发起方私钥,无法伪造。
    pub fn on_confirm_pair(
        &self,
        request: &PairConfirmRequest,
        now_ms: i64,
    ) -> Result<ConfirmOutcome> {
        let fail = |message: &str| ConfirmOutcome {
            response: PairConfirmResponse {
                ok: false,
                message: message.to_string(),
                unknown: Vec::new(),
            },
            events: Vec::new(),
        };
        let mut state = self.state.lock().unwrap();
        // Dart 仅在新请求到达时清扫暂存,confirm 本身不查过期;
        // 这里强制过期作废(30s 窗口本意即时效,偏差见报告)。
        Self::sweep(&mut state, now_ms);
        let Some(staged) = state.staged.get(&request.request_id) else {
            return Ok(fail("no staged pairing"));
        };
        if request.requester_id != staged.peer.device_id {
            return Ok(fail("requester mismatch"));
        }
        let cert_der = crate::util::base64_decode(&staged.peer.cert_der_base64).unwrap_or_default();
        let msg = format!(
            "pair-confirm-v1|{}|{}|{}",
            request.request_id, staged.nonce, self.identity.fingerprint
        );
        if !Identity::verify_with_cert_der(&cert_der, msg.as_bytes(), &request.signature) {
            return Ok(fail("bad signature"));
        }
        // 暂存窗口内可能被其他路径抢先入账同 deviceId 异指纹
        // 条目——落库前复查,异指纹拒绝覆盖。
        if let Some(existing) = self.store.get_peer(&staged.peer.device_id)? {
            if existing.cert_fingerprint != staged.peer.cert_fingerprint {
                return Ok(fail("fingerprint changed; unpair first"));
            }
        }
        // 先轮换再移除暂存:轮换抛错时暂存仍在有效期内可重试。
        let rotated = self.rotate(&staged.token, &cert_der)?;
        let staged = state.staged.remove(&request.request_id).unwrap();
        let mut peer = staged.peer;
        peer.token = rotated;
        self.purge_tombstone_for(&peer.device_id)?;
        self.store.upsert_peer(&peer)?;
        Ok(ConfirmOutcome {
            response: PairConfirmResponse {
                ok: true,
                message: String::new(),
                unknown: Vec::new(),
            },
            events: vec![Event::PeerPaired { peer }, Event::PeersChanged],
        })
    }

    /// 发起方取消挂起请求。未认证接口:只允许取消 requester_id
    /// 与挂起请求发起方一致的条目。
    pub fn on_cancel_pair(&self, request: &PairCancelRequest, now_ms: i64) -> CancelOutcome {
        let mut state = self.state.lock().unwrap();
        Self::sweep(&mut state, now_ms);
        if let Some(pos) = state.pending.iter().position(|e| {
            e.request_id == request.request_id && e.requester.device_id == request.requester_id
        }) {
            let event = state.pending.remove(pos);
            return CancelOutcome {
                response: PairCancelResponse {
                    ok: true,
                    unknown: Vec::new(),
                },
                completion: Some(Completion {
                    request_id: event.request_id,
                    response: rejected_response("rejected or timeout"),
                }),
            };
        }
        CancelOutcome {
            response: PairCancelResponse {
                ok: false,
                unknown: Vec::new(),
            },
            completion: None,
        }
    }

    // -------------------------------------------------------- tap 窗口

    /// 开启免 PIN 配对窗口:生成 tap 令牌(随二维码/NFC 载荷
    /// 带外传递),2 分钟内对方凭此令牌可完成配对。
    pub fn generate_tap_token(&self, now_ms: i64) -> Result<String> {
        let token = new_token()?;
        self.state.lock().unwrap().tap_token = Some((token.clone(), now_ms));
        Ok(token)
    }

    /// 关闭免 PIN 配对窗口:已展示载荷立即失效。
    pub fn revoke_tap_token(&self) {
        self.state.lock().unwrap().tap_token = None;
    }

    fn check_tap_token(state: &State, token: &str, now_ms: i64) -> bool {
        match &state.tap_token {
            Some((t, at)) => now_ms - at <= TAP_TOKEN_TTL_MS && constant_time_equals(token, t),
            None => false,
        }
    }

    /// 服务端收到 PairWithTap:校验一次性令牌窗口后签发会话
    /// 令牌并单阶段落库(物理在场即同意,无 PIN/确认阶段)。
    pub fn on_pair_with_tap(
        &self,
        request: &TapPairRequest,
        host: &str,
        now_ms: i64,
    ) -> Result<TapOutcome> {
        let fail = |message: &str| TapOutcome {
            response: TapPairResponse {
                accepted: false,
                message: message.to_string(),
                ..TapPairResponse::default()
            },
            events: Vec::new(),
        };
        let requester = request.requester.clone().unwrap_or_default();
        if requester.device_id.is_empty()
            || requester.cert_fingerprint.len() != 64
            || requester.device_id == self.identity.device_id
            || requester.protocol_version != PROTOCOL_VERSION
        {
            return Ok(fail("invalid request"));
        }
        // 证书 DER 必须与宣称指纹一致:否则持 tap 令牌者可填
        // 受害者 deviceId/指纹配自己的证书,覆盖已有 peer 令牌。
        if requester.cert_der.is_empty()
            || fingerprint_of_cert_der(&requester.cert_der) != requester.cert_fingerprint
        {
            return Ok(fail("requester cert invalid"));
        }
        let mut state = self.state.lock().unwrap();
        if !Self::check_tap_token(&state, &request.tap_token, now_ms) {
            return Ok(fail("tap token invalid or expired"));
        }
        if let Some(existing) = self.store.get_peer(&requester.device_id)? {
            if existing.cert_fingerprint != requester.cert_fingerprint {
                return Ok(fail("fingerprint changed; unpair first"));
            }
        }
        let offer_token = new_token()?;
        // 先轮换再作废一次性令牌:轮换抛错时窗口未被烧掉。
        let rotated = self.rotate(&offer_token, &requester.cert_der)?;
        state.tap_token = None;
        // 落库令牌 = ECDH 轮换值;响应回原始 offer 令牌,对方
        // 轮换后一致。
        let peer = self.peer_from_info(
            &requester,
            rotated,
            Some(host.to_string()),
            Some(requester.port as i64),
            now_ms,
        );
        self.purge_tombstone_for(&peer.device_id)?;
        self.store.upsert_peer(&peer)?;
        Ok(TapOutcome {
            response: TapPairResponse {
                accepted: true,
                responder: Some(self.my_info()),
                session_token: offer_token.into_bytes(),
                message: String::new(),
                unknown: Vec::new(),
            },
            events: vec![Event::PeerPaired { peer }, Event::PeersChanged],
        })
    }

    // -------------------------------------------------------- OOB 邀请

    /// (邀请方)开始远程邀请:生成共享令牌,由 app 层组装 offer
    /// 引导包带外传递。令牌内存暂存,10 分钟有效。
    pub fn begin_remote_offer(&self, now_ms: i64) -> Result<String> {
        let token = new_token()?;
        self.state.lock().unwrap().pending_offer = Some((token.clone(), now_ms));
        Ok(token)
    }

    /// 放弃进行中的邀请。
    pub fn cancel_remote_offer(&self) {
        self.state.lock().unwrap().pending_offer = None;
    }

    /// 当前进行中的远程邀请令牌(中转回退解密受邀方应答用)。
    pub fn pending_remote_offer_token(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .pending_offer
            .as_ref()
            .map(|(t, _)| t.clone())
    }

    /// 受邀方暂存的 offer 令牌(应答回传加密用)。
    pub fn pending_delivery_token(&self) -> Option<String> {
        self.state.lock().unwrap().pending_delivery_token.clone()
    }

    /// (受邀方)应用对方 offer 引导包:带外到达,指纹即信任锚,
    /// 无需 PIN。校验失败抛错且不暂存令牌。
    pub fn accept_remote_offer(&self, blob: &OobBlob, now_ms: i64) -> Result<OobOutcome> {
        if blob.blob_type != OobBlob::TYPE_OFFER {
            return Err(Error::Arg("不是 offer 引导包"));
        }
        if now_ms - blob.created_at_ms > OFFER_TTL_MS {
            return Err(Error::Format("引导包已过期,请对方重新生成"));
        }
        if blob.device_id == self.identity.device_id {
            return Err(Error::Format("不能与本机配对"));
        }
        if let Some(rejection) =
            self.ingress_rejection(&blob.device_id, &blob.fingerprint, &blob.cert_der, None)?
        {
            return Err(Error::Format(rejection));
        }
        let rotated = self.rotate(&blob.token, &blob.cert_der)?;
        let peer = self.peer_from_blob(blob, rotated, now_ms);
        // 记住 offer 令牌:邀请方地址可达时自动回传应答。
        self.state.lock().unwrap().pending_delivery_token = Some(blob.token.clone());
        self.purge_tombstone_for(&peer.device_id)?;
        self.store.upsert_peer(&peer)?;
        Ok(OobOutcome {
            events: vec![
                Event::PeerPaired { peer: peer.clone() },
                Event::PeersChanged,
            ],
            peer,
        })
    }

    /// (邀请方)应用对方 answer 引导包:校验令牌回显后入账。
    /// 校验失败不消费邀请令牌,处理后可用同一应答重试。
    pub fn accept_remote_answer(&self, blob: &OobBlob, now_ms: i64) -> Result<OobOutcome> {
        if blob.blob_type != OobBlob::TYPE_ANSWER {
            return Err(Error::Arg("不是 answer 引导包"));
        }
        if blob.device_id == self.identity.device_id {
            return Err(Error::Format("不能与本机配对"));
        }
        {
            let mut state = self.state.lock().unwrap();
            let Some((pending, at)) = state.pending_offer.clone() else {
                return Err(Error::Format("没有进行中的邀请,请先生成 offer"));
            };
            if now_ms - at > OFFER_TTL_MS {
                state.pending_offer = None;
                return Err(Error::Format("邀请已过期,请重新生成"));
            }
            // 令牌原样回显 = 对方确实持有了我们的 offer。
            if !constant_time_equals(&blob.token, &pending) {
                return Err(Error::Format("令牌回显不匹配,这不是本次邀请的应答"));
            }
        }
        if let Some(rejection) =
            self.ingress_rejection(&blob.device_id, &blob.fingerprint, &blob.cert_der, None)?
        {
            return Err(Error::Format(rejection));
        }
        let rotated = self.rotate(&blob.token, &blob.cert_der)?;
        let peer = self.peer_from_blob(blob, rotated, now_ms);
        self.state.lock().unwrap().pending_offer = None;
        self.purge_tombstone_for(&peer.device_id)?;
        self.store.upsert_peer(&peer)?;
        Ok(OobOutcome {
            events: vec![
                Event::PeerPaired { peer: peer.clone() },
                Event::PeersChanged,
            ],
            peer,
        })
    }

    fn peer_from_blob(&self, blob: &OobBlob, token: String, now_ms: i64) -> Peer {
        Peer {
            device_id: blob.device_id.clone(),
            device_name: blob.device_name.clone(),
            platform: blob.platform.clone(),
            cert_fingerprint: blob.fingerprint.clone(),
            token,
            device_model: blob.device_model.clone(),
            cert_der_base64: base64_encode(&blob.cert_der),
            paired_at_ms: now_ms,
            ..Peer::default()
        }
    }

    /// 服务端收到 DeliverAnswer:校验 offer token(持有邀请
    /// 二维码的物理证明)与应答包格式,产出 AnswerDelivered
    /// 事件;不做入账/消费——入账与链路建立由 WebRTC 层经
    /// 事件一次性完成,避免双重消费令牌。
    pub fn on_deliver_answer(&self, request: &DeliverAnswerRequest, now_ms: i64) -> DeliverOutcome {
        let fail = |message: String| DeliverOutcome {
            response: DeliverAnswerResponse {
                ok: false,
                message,
                unknown: Vec::new(),
            },
            events: Vec::new(),
        };
        let state = self.state.lock().unwrap();
        let Some((pending, at)) = &state.pending_offer else {
            return fail("no pending invite or expired".to_string());
        };
        if now_ms - at > OFFER_TTL_MS {
            return fail("no pending invite or expired".to_string());
        }
        if !constant_time_equals(&request.offer_token, pending) {
            return fail("token mismatch".to_string());
        }
        drop(state);
        if let Err(e) = OobBlob::decode_at(&request.answer_blob, now_ms) {
            return fail(e.to_string());
        }
        DeliverOutcome {
            response: DeliverAnswerResponse {
                ok: true,
                message: String::new(),
                unknown: Vec::new(),
            },
            events: vec![Event::AnswerDelivered {
                answer_blob: request.answer_blob.clone(),
            }],
        }
    }

    /// (受邀方)组装应答回传请求。传输层连接必须 pin 邀请方
    /// 指纹——offer 令牌是共享秘密,发给任意 TLS 终结者会被
    /// 截获并注入伪造 answer。
    pub fn begin_deliver_answer(&self, answer_blob: &str) -> DeliverAnswerRequest {
        DeliverAnswerRequest {
            requester: Some(self.my_info()),
            offer_token: self.pending_delivery_token().unwrap_or_default(),
            answer_blob: answer_blob.to_string(),
            unknown: Vec::new(),
        }
    }

    /// 注入一份经任意通道到达的远程应答(统一走 WebRTC 应用路径)。
    pub fn note_remote_answer(&self, answer_blob: &str) -> Event {
        Event::AnswerDelivered {
            answer_blob: answer_blob.to_string(),
        }
    }

    // -------------------------------------------------------- 解绑

    /// 本地信任、消息、会话水位与附件引用全部归零。不保留解绑
    /// 墓碑会话:提示由 PeerRemoved 事件展示,不伪装成聊天消息。
    fn wipe_peer(&self, device_id: &str, queue_notice: bool, remote: bool) -> Result<Vec<Event>> {
        let peer = self.store.get_peer(device_id)?;
        let conv_id = Store::conv_id_for(&self.identity.device_id, device_id);
        let name = peer
            .as_ref()
            .map(|p| p.device_name.clone())
            .unwrap_or_else(|| device_id.chars().take(8).collect());
        if queue_notice {
            if let Some(p) = &peer {
                // 对端离线没收到通知:进 outbox,链路恢复后补发。
                self.store.queue_unpair_notice(p)?;
            }
        }
        let removed_messages = self.store.delete_conversation(&conv_id, true)?;
        self.store.compact_ops(device_id, 1 << 62)?;
        self.store.remove_peer(device_id)?;
        self.store.remove_from_all_groups(device_id)?;
        Ok(vec![Event::PeerRemoved {
            device_id: device_id.to_string(),
            device_name: name,
            remote,
            removed_messages,
        }])
    }

    /// 服务端收到 Unpair RPC。`caller_device_id`/`caller_token`
    /// 为传输层从 gRPC metadata 取出的鉴权材料(Dart
    /// `Auth.verify` 同口径:令牌必须属于已配对设备且与
    /// device_id 匹配);请求 device_id 必须等于调用方。
    pub fn on_unpair(
        &self,
        request: &UnpairRequest,
        caller_device_id: Option<&str>,
        caller_token: Option<&str>,
    ) -> Result<UnpairOutcome> {
        let (Some(caller_id), Some(token)) = (caller_device_id, caller_token) else {
            return Ok(UnpairOutcome::Unauthorized);
        };
        let Some(peer) = self.store.get_peer(caller_id)? else {
            return Ok(UnpairOutcome::Unauthorized);
        };
        if !constant_time_equals(&peer.token, token) {
            return Ok(UnpairOutcome::Unauthorized);
        }
        if peer.device_id != request.device_id {
            return Ok(UnpairOutcome::DeviceMismatch);
        }
        let events = self.wipe_peer(&peer.device_id, false, true)?;
        Ok(UnpairOutcome::Done {
            response: UnpairResponse {
                ok: true,
                unknown: Vec::new(),
            },
            events,
        })
    }

    /// 应用对端经信封送达的解绑通知(幂等:已不在 peers 表跳过)。
    pub fn apply_remote_unpair(&self, peer_id: &str) -> Result<Vec<Event>> {
        if self.store.get_peer(peer_id)?.is_none() {
            return Ok(Vec::new());
        }
        self.wipe_peer(peer_id, false, true)
    }

    /// 本地主动解绑:先入 outbox + 本地清除,再由传输层拨号
    /// 通知对方(顺序不能反:对方离线时本地不能等 RPC 超时)。
    /// 拨号成功后调 `confirm_unpair_delivered` 清箱。
    pub fn unpair_local(&self, device_id: &str) -> Result<LocalUnpairOutcome> {
        let peer = self.store.get_peer(device_id)?;
        let events = self.wipe_peer(device_id, true, false)?;
        Ok(LocalUnpairOutcome { peer, events })
    }

    /// 解绑通知已送达对方:清 outbox 条目。
    pub fn confirm_unpair_delivered(&self, device_id: &str) -> Result<()> {
        self.store.clear_unpair_notice(device_id)
    }

    /// 待补发的解绑通知计划:已重新配对的条目作废清箱,其余
    /// 返回快照供传输层主动拨回调用 Unpair(本地 peer 行已删,
    /// 对方连进来会被鉴权拒绝,只能主动拨;地址/指纹/旧令牌
    /// 均在快照内)。无地址条目也返回,由传输层跳过等待发现层
    /// 刷新地址(`store.update_unpair_host`)。
    pub fn unpair_outbox_plan(&self) -> Result<Vec<Peer>> {
        let mut plan = Vec::new();
        for entry in self.store.unpair_outbox()? {
            if self.store.get_peer(&entry.device_id)?.is_some() {
                self.store.clear_unpair_notice(&entry.device_id)?;
                continue;
            }
            plan.push(entry);
        }
        Ok(plan)
    }

    // -------------------------------------------------------- 客户端

    /// 主动发起配对:登记 outgoing(取消定位)并产出 PairRequest。
    /// PIN 经 `pin_for(目标指纹)` 展示给用户与对端弹窗核对。
    /// 响应回来后交 `on_pair_response`。
    pub fn begin_pair_request(
        &self,
        host: &str,
        port: i32,
        target_device_id: Option<&str>,
    ) -> Result<PairRequest> {
        let request_id = uuid_v4()?;
        if let Some(target) = target_device_id {
            if !target.is_empty() {
                self.state.lock().unwrap().outgoing.insert(
                    target.to_string(),
                    Outgoing {
                        request_id: request_id.clone(),
                        host: host.to_string(),
                        port,
                    },
                );
            }
        }
        Ok(PairRequest {
            requester: Some(self.my_info()),
            request_id,
            unknown: Vec::new(),
        })
    }

    /// 收到 PairResponse:核验 TLS 观测指纹与宣称/发现指纹,
    /// 入账校验通过后产出签名 Confirm(确认前校验,避免响应方
    /// 已落库而本地拒绝的单边信任)。`observed_fingerprint` 为
    /// 传输层 TLS 观测值;`expected_fingerprint` 为发现层签名
    /// 宣告给出的信任锚(有则必须与观测值一致,防循环自证)。
    pub fn on_pair_response(
        &self,
        request_id: &str,
        response: &PairResponse,
        observed_fingerprint: Option<&str>,
        expected_fingerprint: Option<&str>,
        target_device_id: Option<&str>,
        host: &str,
        port: i32,
    ) -> Result<ClientOutcome> {
        // 无论成败,本次 outgoing 登记结束;但取消后立即重试时
        // 旧请求不能吃掉新登记——只清 request_id 匹配的条目。
        {
            let mut state = self.state.lock().unwrap();
            if let Some(target) = target_device_id {
                let mine = state
                    .outgoing
                    .get(target)
                    .map(|o| o.request_id == request_id)
                    .unwrap_or(false);
                if mine {
                    state.outgoing.remove(target);
                }
            }
        }
        if !response.accepted {
            return Ok(ClientOutcome::Rejected {
                message: response.message.clone(),
            });
        }
        let responder = response.responder.clone().unwrap_or_default();
        if let Some(expected) = expected_fingerprint {
            if !expected.is_empty() && observed_fingerprint != Some(expected) {
                return Ok(ClientOutcome::Rejected {
                    message: "peer certificate does not match discovery, possible MITM".to_string(),
                });
            }
        }
        let Some(observed) = observed_fingerprint else {
            return Ok(ClientOutcome::Rejected {
                message: "fingerprint mismatch, possible MITM".to_string(),
            });
        };
        if observed != responder.cert_fingerprint {
            // 不确认:响应方暂存条目超时作废,不会单边入账。
            return Ok(ClientOutcome::Rejected {
                message: "fingerprint mismatch, possible MITM".to_string(),
            });
        }
        if let Some(rejection) = self.ingress_rejection(
            &responder.device_id,
            &responder.cert_fingerprint,
            &responder.cert_der,
            target_device_id,
        )? {
            return Ok(ClientOutcome::Rejected {
                message: rejection.to_string(),
            });
        }
        let offer_token = match std::str::from_utf8(&response.session_token) {
            Ok(s) => s.to_string(),
            Err(_) => {
                return Ok(ClientOutcome::Rejected {
                    message: "invalid session token".to_string(),
                })
            }
        };
        let msg = format!(
            "pair-confirm-v1|{}|{}|{}",
            request_id, response.confirm_nonce, responder.cert_fingerprint
        );
        let signature = self.identity.sign_message(msg.as_bytes())?.to_vec();
        self.state.lock().unwrap().client_staged.insert(
            request_id.to_string(),
            ClientStaged {
                responder,
                offer_token,
                host: host.to_string(),
                port,
                observed_fingerprint: observed.to_string(),
            },
        );
        Ok(ClientOutcome::Confirm {
            request: PairConfirmRequest {
                request_id: request_id.to_string(),
                requester_id: self.identity.device_id.clone(),
                signature,
                unknown: Vec::new(),
            },
        })
    }

    /// 收到 PairConfirmResponse:ok 后轮换令牌并本地落库。
    pub fn on_confirm_response(
        &self,
        request_id: &str,
        response: &PairConfirmResponse,
        now_ms: i64,
    ) -> Result<ClientOutcome> {
        let staged = self.state.lock().unwrap().client_staged.remove(request_id);
        let Some(staged) = staged else {
            return Ok(ClientOutcome::Rejected {
                message: "no pending confirm".to_string(),
            });
        };
        if !response.ok {
            return Ok(ClientOutcome::Rejected {
                message: format!("confirm failed: {}", response.message),
            });
        }
        let rotated = self.rotate(&staged.offer_token, &staged.responder.cert_der)?;
        let peer = self.peer_from_info(
            &staged.responder,
            rotated.clone(),
            Some(staged.host.clone()),
            Some(staged.port as i64),
            now_ms,
        );
        self.purge_tombstone_for(&peer.device_id)?;
        self.store.upsert_peer(&peer)?;
        Ok(ClientOutcome::Paired {
            peer_info: staged.responder,
            token: rotated,
            observed_fingerprint: staged.observed_fingerprint,
            events: vec![Event::PeerPaired { peer }, Event::PeersChanged],
        })
    }

    /// 主动方取消挂起配对:产出要发给对端的 CancelPair。
    /// 若对端恰好刚同意(竞态),调用方应再执行解绑回滚。
    pub fn cancel_outgoing_request(&self, target_device_id: &str) -> Option<OutgoingCancel> {
        let outgoing = self
            .state
            .lock()
            .unwrap()
            .outgoing
            .remove(target_device_id)?;
        Some(OutgoingCancel {
            request: PairCancelRequest {
                request_id: outgoing.request_id,
                requester_id: self.identity.device_id.clone(),
                unknown: Vec::new(),
            },
            host: outgoing.host,
            port: outgoing.port,
        })
    }

    /// (读取方)一碰/一扫配对:产出携带 tap 令牌的请求。
    /// 传输层连接须 pin 载荷中的展示方指纹。
    pub fn begin_tap_pair(&self, tap_token: &str) -> TapPairRequest {
        TapPairRequest {
            requester: Some(self.my_info()),
            tap_token: tap_token.to_string(),
            unknown: Vec::new(),
        }
    }

    /// 收到 TapPairResponse:核验指纹与入账校验后单阶段落库。
    /// 注意 tap 为单阶段:展示方此时已落库,本地拒绝只能防本机
    /// 条目被覆盖,无法回滚对方(其窗口本就是同意)。
    pub fn on_tap_response(
        &self,
        response: &TapPairResponse,
        observed_fingerprint: Option<&str>,
        expected_fingerprint: &str,
        expected_device_id: Option<&str>,
        host: &str,
        port: i32,
        now_ms: i64,
    ) -> Result<ClientOutcome> {
        if !response.accepted {
            return Ok(ClientOutcome::Rejected {
                message: response.message.clone(),
            });
        }
        let responder = response.responder.clone().unwrap_or_default();
        let Some(observed) = observed_fingerprint else {
            return Ok(ClientOutcome::Rejected {
                message: "fingerprint mismatch, possible MITM".to_string(),
            });
        };
        if observed != responder.cert_fingerprint {
            return Ok(ClientOutcome::Rejected {
                message: "fingerprint mismatch, possible MITM".to_string(),
            });
        }
        if !expected_fingerprint.is_empty() && responder.cert_fingerprint != expected_fingerprint {
            return Ok(ClientOutcome::Rejected {
                message: "fingerprint mismatch, possible MITM".to_string(),
            });
        }
        if let Some(rejection) = self.ingress_rejection(
            &responder.device_id,
            &responder.cert_fingerprint,
            &responder.cert_der,
            expected_device_id,
        )? {
            return Ok(ClientOutcome::Rejected {
                message: rejection.to_string(),
            });
        }
        let offer_token = match std::str::from_utf8(&response.session_token) {
            Ok(s) => s.to_string(),
            Err(_) => {
                return Ok(ClientOutcome::Rejected {
                    message: "invalid session token".to_string(),
                })
            }
        };
        let rotated = self.rotate(&offer_token, &responder.cert_der)?;
        let peer = self.peer_from_info(
            &responder,
            rotated.clone(),
            Some(host.to_string()),
            Some(port as i64),
            now_ms,
        );
        self.purge_tombstone_for(&peer.device_id)?;
        self.store.upsert_peer(&peer)?;
        Ok(ClientOutcome::Paired {
            peer_info: responder,
            token: rotated,
            observed_fingerprint: observed.to_string(),
            events: vec![Event::PeerPaired { peer }, Event::PeersChanged],
        })
    }

    /// 关闭管理器:全部挂起产出拒绝完成,暂存/窗口令牌作废。
    pub fn shutdown(&self) -> ResolveOutcome {
        let mut state = self.state.lock().unwrap();
        let completions = state
            .pending
            .drain(..)
            .filter(|e| !e.requester.device_id.is_empty())
            .map(|e| Completion {
                request_id: e.request_id,
                response: rejected_response("rejected or timeout"),
            })
            .collect();
        state.staged.clear();
        state.client_staged.clear();
        state.tap_token = None;
        state.pending_offer = None;
        ResolveOutcome {
            completions,
            events: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{build_cert_der, cert_pem_encode, key_pem_encode};

    const NOW: i64 = 1_700_000_000_000;

    fn identity(seed: u8, device_id: &str, name: &str) -> Identity {
        // 确定性标量:seed 填充,末字节区分,远小于曲线阶。
        let mut scalar = [seed; 32];
        scalar[0] = 0x11;
        let cert_der = build_cert_der(&scalar, device_id, 42, 1_700_000_000).unwrap();
        Identity {
            device_id: device_id.to_string(),
            device_name: name.to_string(),
            device_model: "TestPhone".to_string(),
            cert_pem: cert_pem_encode(&cert_der),
            key_pem: key_pem_encode(&scalar).unwrap(),
            fingerprint: fingerprint_of_cert_der(&cert_der),
        }
    }

    struct Node {
        mgr: PairingManager,
        store: Arc<Store>,
    }

    fn node(seed: u8, device_id: &str, name: &str) -> Node {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mgr = PairingManager::with_platform(
            identity(seed, device_id, name),
            Arc::clone(&store),
            47520,
            "linux",
        )
        .unwrap();
        Node { mgr, store }
    }

    fn pair_nodes() -> (Node, Node) {
        (
            node(0x22, "aaaaaaaa-0000-4000-8000-000000000001", "A"),
            node(0x33, "bbbbbbbb-0000-4000-8000-000000000002", "B"),
        )
    }

    /// A 发起 → B 挂起 → B 同意 → A 核验+签名 → B 验签落库 →
    /// A 收确认落库。返回双方落库 token。
    fn full_pair(a: &Node, b: &Node) -> (String, String) {
        let req = a
            .mgr
            .begin_pair_request("192.168.1.2", 47520, Some(&b.mgr.my_info().device_id))
            .unwrap();
        let outcome = b.mgr.on_pair_request(&req, "192.168.1.1", NOW).unwrap();
        let RequestOutcome::Pending { event, .. } = outcome else {
            panic!("expected pending, got {outcome:?}");
        };
        // PIN 两端一致。
        assert_eq!(event.pin, a.mgr.pin_for(&b.mgr.my_info().cert_fingerprint));
        // 同意前 B 未落库。
        assert!(b
            .store
            .get_peer(&a.mgr.my_info().device_id)
            .unwrap()
            .is_none());
        let resolved = b.mgr.respond(&event.request_id, true, NOW + 1).unwrap();
        assert_eq!(resolved.completions.len(), 1);
        let resp = resolved.completions[0].response.clone();
        assert!(resp.accepted);
        // 同意后、确认前 B 仍未落库(两阶段)。
        assert!(b
            .store
            .get_peer(&a.mgr.my_info().device_id)
            .unwrap()
            .is_none());
        let b_fpr = b.mgr.my_info().cert_fingerprint;
        let client = a
            .mgr
            .on_pair_response(
                &req.request_id,
                &resp,
                Some(&b_fpr),
                Some(&b_fpr),
                Some(&b.mgr.my_info().device_id),
                "192.168.1.2",
                47520,
            )
            .unwrap();
        let ClientOutcome::Confirm { request: confirm } = client else {
            panic!("expected confirm, got {client:?}");
        };
        let confirmed = b.mgr.on_confirm_pair(&confirm, NOW + 2).unwrap();
        assert!(confirmed.response.ok, "{:?}", confirmed.response);
        assert!(confirmed
            .events
            .iter()
            .any(|e| matches!(e, Event::PeerPaired { .. })));
        let done = a
            .mgr
            .on_confirm_response(&req.request_id, &confirmed.response, NOW + 3)
            .unwrap();
        let ClientOutcome::Paired { token, .. } = done else {
            panic!("expected paired, got {done:?}");
        };
        let b_token = b
            .store
            .get_peer(&a.mgr.my_info().device_id)
            .unwrap()
            .unwrap()
            .token;
        (token, b_token)
    }

    #[test]
    fn two_phase_full_flow_tokens_match() {
        let (a, b) = pair_nodes();
        let (a_token, b_token) = full_pair(&a, &b);
        // ECDH 轮换双方一致,且不是会话令牌原样。
        assert_eq!(a_token, b_token);
        assert_eq!(a_token.len(), 64);
        let a_peer = a
            .store
            .get_peer(&b.mgr.my_info().device_id)
            .unwrap()
            .unwrap();
        assert_eq!(a_peer.token, a_token);
        assert_eq!(a_peer.last_host.as_deref(), Some("192.168.1.2"));
        assert_eq!(a_peer.last_port, Some(47520));
        assert!(!a_peer.cert_der_base64.is_empty());
    }

    #[test]
    fn rejection_and_timeout_complete_as_rejected() {
        let (a, b) = pair_nodes();
        let req = a.mgr.begin_pair_request("h", 47520, None).unwrap();
        let RequestOutcome::Pending { event, .. } =
            b.mgr.on_pair_request(&req, "192.168.1.1", NOW).unwrap()
        else {
            panic!("pending expected");
        };
        let resolved = b.mgr.respond(&event.request_id, false, NOW + 1).unwrap();
        assert!(!resolved.completions[0].response.accepted);
        assert_eq!(
            resolved.completions[0].response.message,
            "rejected or timeout"
        );
        // 客户端收到拒绝。
        let client = a
            .mgr
            .on_pair_response(
                &req.request_id,
                &resolved.completions[0].response,
                None,
                None,
                None,
                "h",
                47520,
            )
            .unwrap();
        assert!(matches!(client, ClientOutcome::Rejected { .. }));

        // 超时:tick 产出拒绝完成,pending 回放不再含它。
        let req2 = a.mgr.begin_pair_request("h", 47520, None).unwrap();
        b.mgr.on_pair_request(&req2, "192.168.1.1", NOW).unwrap();
        let ticked = b.mgr.tick(NOW + DEFAULT_REQUEST_TIMEOUT_MS + 1);
        assert_eq!(ticked.completions.len(), 1);
        assert!(!ticked.completions[0].response.accepted);
        assert!(b
            .mgr
            .pending_requests(NOW + DEFAULT_REQUEST_TIMEOUT_MS + 1)
            .is_empty());
    }

    #[test]
    fn pending_replay_for_late_subscriber() {
        let (a, b) = pair_nodes();
        let req = a.mgr.begin_pair_request("h", 47520, None).unwrap();
        b.mgr.on_pair_request(&req, "192.168.1.1", NOW).unwrap();
        // UI 晚订阅:回放快照含挂起请求,PIN/host 齐全。
        let replay = b.mgr.pending_requests(NOW + 1000);
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].request_id, req.request_id);
        assert_eq!(replay[0].host, "192.168.1.1");
        assert_eq!(replay[0].pin.len(), 6);
        // 回放不消费:respond 仍可完成。
        let resolved = b.mgr.respond(&req.request_id, false, NOW + 2000).unwrap();
        assert_eq!(resolved.completions.len(), 1);
        assert!(b.mgr.pending_requests(NOW + 2000).is_empty());
    }

    #[test]
    fn forged_confirm_signature_rejected_no_upsert() {
        let (a, b) = pair_nodes();
        let req = a.mgr.begin_pair_request("h", 47520, None).unwrap();
        let RequestOutcome::Pending { event, .. } =
            b.mgr.on_pair_request(&req, "192.168.1.1", NOW).unwrap()
        else {
            panic!("pending expected");
        };
        let resolved = b.mgr.respond(&event.request_id, true, NOW + 1).unwrap();
        let resp = resolved.completions[0].response.clone();
        // 攻击者 C 冒充 A 签名(无 A 私钥)。
        let c = node(0x44, "cccccccc-0000-4000-8000-000000000003", "C");
        let msg = format!(
            "pair-confirm-v1|{}|{}|{}",
            req.request_id,
            resp.confirm_nonce,
            b.mgr.my_info().cert_fingerprint
        );
        let forged = PairConfirmRequest {
            request_id: req.request_id.clone(),
            requester_id: a.mgr.my_info().device_id.clone(),
            signature: c
                .mgr
                .identity
                .sign_message(msg.as_bytes())
                .unwrap()
                .to_vec(),
            unknown: Vec::new(),
        };
        let out = b.mgr.on_confirm_pair(&forged, NOW + 2).unwrap();
        assert!(!out.response.ok);
        assert_eq!(out.response.message, "bad signature");
        assert!(b
            .store
            .get_peer(&a.mgr.my_info().device_id)
            .unwrap()
            .is_none());
        // 伪造失败不烧暂存:A 本人随后确认仍可成功。
        let b_fpr = b.mgr.my_info().cert_fingerprint;
        let ClientOutcome::Confirm { request: confirm } = a
            .mgr
            .on_pair_response(&req.request_id, &resp, Some(&b_fpr), None, None, "h", 47520)
            .unwrap()
        else {
            panic!("confirm expected");
        };
        assert!(
            b.mgr
                .on_confirm_pair(&confirm, NOW + 3)
                .unwrap()
                .response
                .ok
        );
    }

    #[test]
    fn cancel_pair_only_by_requester() {
        let (a, b) = pair_nodes();
        let target = b.mgr.my_info().device_id;
        let req = a
            .mgr
            .begin_pair_request("192.168.1.2", 47520, Some(&target))
            .unwrap();
        b.mgr.on_pair_request(&req, "192.168.1.1", NOW).unwrap();
        // 他人冒充取消:拒绝,挂起仍在。
        let bad = b.mgr.on_cancel_pair(
            &PairCancelRequest {
                request_id: req.request_id.clone(),
                requester_id: "someone-else".to_string(),
                unknown: Vec::new(),
            },
            NOW + 1,
        );
        assert!(!bad.response.ok);
        assert!(bad.completion.is_none());
        assert_eq!(b.mgr.pending_requests(NOW + 1).len(), 1);
        // 本人经客户端取消路径。
        let cancel = a.mgr.cancel_outgoing_request(&target).unwrap();
        assert_eq!(cancel.host, "192.168.1.2");
        let out = b.mgr.on_cancel_pair(&cancel.request, NOW + 2);
        assert!(out.response.ok);
        let completion = out.completion.unwrap();
        assert!(!completion.response.accepted);
        assert!(b.mgr.pending_requests(NOW + 2).is_empty());
        // 重复取消幂等返回 false。
        assert!(!b.mgr.on_cancel_pair(&cancel.request, NOW + 3).response.ok);
    }

    #[test]
    fn tap_pair_window_one_shot_and_expiry() {
        let (a, b) = pair_nodes();
        // B 开窗,A 凭令牌配对。
        let tap = b.mgr.generate_tap_token(NOW).unwrap();
        let req = a.mgr.begin_tap_pair(&tap);
        let out = b
            .mgr
            .on_pair_with_tap(&req, "192.168.1.1", NOW + 1000)
            .unwrap();
        assert!(out.response.accepted, "{:?}", out.response);
        let b_fpr = b.mgr.my_info().cert_fingerprint;
        let client = a
            .mgr
            .on_tap_response(
                &out.response,
                Some(&b_fpr),
                &b_fpr,
                Some(&b.mgr.my_info().device_id),
                "192.168.1.2",
                47520,
                NOW + 2000,
            )
            .unwrap();
        let ClientOutcome::Paired { token, .. } = client else {
            panic!("paired expected, got {client:?}");
        };
        let b_token = b
            .store
            .get_peer(&a.mgr.my_info().device_id)
            .unwrap()
            .unwrap()
            .token;
        assert_eq!(token, b_token);
        // 一次性:同一令牌再用失效。
        let again = b
            .mgr
            .on_pair_with_tap(&a.mgr.begin_tap_pair(&tap), "192.168.1.1", NOW + 3000)
            .unwrap();
        assert!(!again.response.accepted);
        assert_eq!(again.response.message, "tap token invalid or expired");
        // 过期窗口失效;撤销立即失效。
        let tap2 = b.mgr.generate_tap_token(NOW).unwrap();
        let expired = b
            .mgr
            .on_pair_with_tap(
                &a.mgr.begin_tap_pair(&tap2),
                "192.168.1.1",
                NOW + TAP_TOKEN_TTL_MS + 1,
            )
            .unwrap();
        assert!(!expired.response.accepted);
        let tap3 = b.mgr.generate_tap_token(NOW).unwrap();
        b.mgr.revoke_tap_token();
        let revoked = b
            .mgr
            .on_pair_with_tap(&a.mgr.begin_tap_pair(&tap3), "192.168.1.1", NOW + 1)
            .unwrap();
        assert!(!revoked.response.accepted);
    }

    #[test]
    fn mitm_fingerprint_mismatch_not_confirmed() {
        let (a, b) = pair_nodes();
        let req = a.mgr.begin_pair_request("h", 47520, None).unwrap();
        let RequestOutcome::Pending { event, .. } =
            b.mgr.on_pair_request(&req, "192.168.1.1", NOW).unwrap()
        else {
            panic!("pending expected");
        };
        let resp = b
            .mgr
            .respond(&event.request_id, true, NOW + 1)
            .unwrap()
            .completions[0]
            .response
            .clone();
        // TLS 观测指纹与宣称不符:客户端拒绝且不产出 Confirm。
        let client = a
            .mgr
            .on_pair_response(
                &req.request_id,
                &resp,
                Some(&"00".repeat(32)),
                None,
                None,
                "h",
                47520,
            )
            .unwrap();
        assert!(matches!(
        client,
        ClientOutcome::Rejected { ref message} if message.contains("MITM")
        ));
        assert!(a
            .store
            .get_peer(&b.mgr.my_info().device_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn deliver_answer_requires_offer_token() {
        let (a, b) = pair_nodes();
        let offer_token = a.mgr.begin_remote_offer(NOW).unwrap();
        // B 组装 answer blob(格式合法即可,入账不在此路径)。
        let blob = OobBlob {
            blob_type: OobBlob::TYPE_ANSWER.to_string(),
            device_id: b.mgr.my_info().device_id.clone(),
            device_name: "B".to_string(),
            platform: "linux".to_string(),
            fingerprint: b.mgr.my_info().cert_fingerprint.clone(),
            device_model: String::new(),
            cert_der: b.mgr.my_info().cert_der.clone(),
            token: offer_token.clone(),
            sdp: None,
            candidates: Vec::new(),
            rendezvous_url: None,
            addresses: Vec::new(),
            created_at_ms: NOW,
        };
        let encoded = blob.encode().unwrap();
        let bad = a.mgr.on_deliver_answer(
            &DeliverAnswerRequest {
                requester: Some(b.mgr.my_info()),
                offer_token: "wrong".to_string(),
                answer_blob: encoded.clone(),
                unknown: Vec::new(),
            },
            NOW + 1000,
        );
        assert!(!bad.response.ok);
        assert_eq!(bad.response.message, "token mismatch");
        let ok = a.mgr.on_deliver_answer(
            &DeliverAnswerRequest {
                requester: Some(b.mgr.my_info()),
                offer_token: offer_token.clone(),
                answer_blob: encoded.clone(),
                unknown: Vec::new(),
            },
            NOW + 1000,
        );
        assert!(ok.response.ok);
        assert!(matches!(
        &ok.events[0],
        Event::AnswerDelivered { answer_blob} if *answer_blob == encoded
        ));
        // 过期邀请拒绝。
        let expired = a.mgr.on_deliver_answer(
            &DeliverAnswerRequest {
                requester: None,
                offer_token,
                answer_blob: encoded,
                unknown: Vec::new(),
            },
            NOW + OFFER_TTL_MS + 1,
        );
        assert!(!expired.response.ok);
    }

    #[test]
    fn unpair_local_outbox_and_remote() {
        let (a, b) = pair_nodes();
        let (a_token, _b_token) = full_pair(&a, &b);
        let b_id = b.mgr.my_info().device_id;
        let a_id = a.mgr.my_info().device_id;
        // A 本地解绑:本地清除 + outbox 入箱。
        let out = a.mgr.unpair_local(&b_id).unwrap();
        assert!(out.peer.is_some());
        assert!(matches!(
            &out.events[0],
            Event::PeerRemoved { remote: false, .. }
        ));
        assert!(a.store.get_peer(&b_id).unwrap().is_none());
        let plan = a.mgr.unpair_outbox_plan().unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].device_id, b_id);
        // 传输层拨给 B:B 校验 A 的旧令牌后清除。
        let remote = b
            .mgr
            .on_unpair(
                &UnpairRequest {
                    device_id: a_id.clone(),
                    unknown: Vec::new(),
                },
                Some(&a_id),
                Some(&a_token),
            )
            .unwrap();
        assert!(matches!(remote, UnpairOutcome::Done { .. }));
        assert!(b.store.get_peer(&a_id).unwrap().is_none());
        a.mgr.confirm_unpair_delivered(&b_id).unwrap();
        assert!(a.mgr.unpair_outbox_plan().unwrap().is_empty());
        // 伪造令牌 / 设备不符。
        let (a2, b2) = pair_nodes();
        full_pair(&a2, &b2);
        let a2_id = a2.mgr.my_info().device_id;
        let forged = b2
            .mgr
            .on_unpair(
                &UnpairRequest {
                    device_id: a2_id.clone(),
                    unknown: Vec::new(),
                },
                Some(&a2_id),
                Some("forged"),
            )
            .unwrap();
        assert_eq!(forged, UnpairOutcome::Unauthorized);
        assert!(b2.store.get_peer(&a2_id).unwrap().is_some());
    }

    #[test]
    fn proto_roundtrip_and_unknown_retained() {
        let info = DeviceInfo {
            device_id: "dev-1".to_string(),
            device_name: "手机".to_string(),
            platform: "ios".to_string(),
            cert_fingerprint: "ab".repeat(32),
            port: -1,
            protocol_version: "2".to_string(),
            device_model: "iPhone".to_string(),
            cert_der: vec![1, 2, 3],
            unknown: vec![0x48, 0x07], // field 9 varint 7
        };
        let decoded = DeviceInfo::decode(&info.encode()).unwrap();
        assert_eq!(decoded, info);
        assert_eq!(decoded.encode(), info.encode());

        let resp = PairResponse {
            accepted: true,
            responder: Some(info.clone()),
            session_token: b"tok".to_vec(),
            message: String::new(),
            confirm_nonce: "nonce".to_string(),
            unknown: vec![0x7a, 0x02, b'x', b'y'], // field 15 bytes
        };
        let decoded = PairResponse::decode(&resp.encode()).unwrap();
        assert_eq!(decoded, resp);
        // 默认值省略:空消息编码为空;Some(默认 DeviceInfo)保留存在性。
        assert!(PairCancelResponse::default().encode().is_empty());
        let req = PairRequest {
            requester: Some(DeviceInfo::default()),
            request_id: String::new(),
            unknown: Vec::new(),
        };
        assert_eq!(req.encode(), vec![0x0a, 0x00]);
        assert_eq!(PairRequest::decode(&req.encode()).unwrap(), req);
        // 截断/非法 wire type 报错。
        assert!(PairRequest::decode(&[0x0a, 0x05, 0x01]).is_err());
        assert!(PairRequest::decode(&[0x0b]).is_err());
        assert!(UnpairRequest::decode(&[0x0a, 0x01, 0xff]).is_err());
    }

    #[test]
    fn duplicate_request_supersedes_and_rate_limit() {
        let (a, b) = pair_nodes();
        let req1 = a.mgr.begin_pair_request("h", 47520, None).unwrap();
        b.mgr.on_pair_request(&req1, "192.168.1.1", NOW).unwrap();
        let req2 = a.mgr.begin_pair_request("h", 47520, None).unwrap();
        let outcome = b
            .mgr
            .on_pair_request(&req2, "192.168.1.1", NOW + 1)
            .unwrap();
        let RequestOutcome::Pending { completions, .. } = outcome else {
            panic!("pending expected");
        };
        // 旧请求被顶掉并产出拒绝完成,挂起只剩新请求。
        assert_eq!(completions.len(), 1);
        assert_eq!(completions[0].request_id, req1.request_id);
        assert_eq!(b.mgr.pending_requests(NOW + 1).len(), 1);
        assert_eq!(
            b.mgr.pending_requests(NOW + 1)[0].request_id,
            req2.request_id
        );
    }
}
