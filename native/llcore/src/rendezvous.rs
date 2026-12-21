//! Rendezvous 客户端状态机(阶段 5):与 Dart
//! `core/lib/src/rendezvous/rendezvous.dart` 及 Go 服务端 `server/`
//! 的线协议逐字节对齐,协议零变更。
//!
//! 形态为 sans-IO:本模块不持有 socket。传输层(WebSocket/TCP)负责
//! 按 [`Action::Connect`]/[`Action::Close`] 建拆连接、把 [`Outcome::frames`]
//! 作为 WS 文本消息发出、把收到的文本帧字节连同建连时的 generation
//! 喂给 [`RendezvousClient::handle_frame`],并用定时器周期调用
//! [`RendezvousClient::tick`] 驱动握手超时/邮箱轮询/重连。
//! 时间(now_ms)与抖动熵(rand_u32)都由调用方注入,状态机本身
//! 不读时钟、不取随机(加密 nonce 除外,走 SecureCodec)。
//!
//! 协议要点(与 Dart/Go 一致):
//! - 帧为 WS JSON 文本消息,紧凑无空格,键序与 Dart `jsonEncode`
//!   的 Map 插入序一致(见各 `encode_*`);
//! - 建连后服务端先发 `challenge{nonce}`,客户端回
//!   `hello{deviceId,fingerprint,cert,sig[,endpoint]}`,其中
//!   sig = hex(ECDSA-P256 对 auth_digest 的 r||s 64B),
//!   auth_digest = SHA256("littlelaw-hello-v1|" + 长度前缀字段);
//!   服务端验签 + 指纹绑定后回 `hello_ok{serverTime}`;
//! - hello_ok 后客户端立即 `subscribe{ids}` + `mailbox_fetch`
//!   (+ ICE 缓存不新鲜时 `ice_servers` 预取 TURN 临时凭据),
//!   此后每 15s 轮询邮箱;45s 无任何服务端帧判半开连接已死;
//! - `ice_servers` 请求(仅已认证连接)回同名帧:STUN + TURN
//!   临时凭据(coturn use-auth-secret,username=`<exp>:<deviceId>`),
//!   状态机缓存并在凭据进入最后 1/4 寿命时经 tick 刷新;
//!   服务端未配置 TURN 时回空/仅 STUN + `reason`,如实上报;
//! - `signal{to,data}` / `mailbox_push{to,data}` 的 data 为
//!   base64(SecureCodec(token) 密文),AAD = "ll-rc-v1|from|to"
//!   绑定方向与双方;服务端只见设备 ID 与密文;
//! - 信令明文为 JSON 对象:`{"kind":"offer"|"answer","sdp":...,
//!   "candidates":[...]}`、`{"kind":"ice","candidates":[...]}`、
//!   `{"kind":"pair_answer","blob":...}`;candidate 为紧凑三元组
//!   `[candidate, sdpMid, sdpMLineIndex]`;
//! - 邮箱 `mailbox{items:[{id,from,data}]}` 解密成功只投递事件,
//!   不自动 ack:应用层落库成功后调 [`RendezvousClient::ack_mail`]
//!   才发 `mailbox_ack{ids}`(ack 后置,崩溃靠服务端重投 + 幂等);
//!   反射/畸形/已知对端毒丸立即 ack 丢弃,未知对端保留不 ack
//!   (配对入账后下次拉取重试),与 Dart `_handleMailbox` 同口径;
//! - presence:`presence{online:[{id,endpoint?}|id],offline:[id]}`、
//!   `peer_online{id,endpoint?}`、`peer_offline{id}`;endpoint 为
//!   对端公网直连端点 host:port(服务端仅向双向关注者披露);
//! - 重连退避 1s 起翻倍封顶 30s,每次 ±50% 抖动;hello_ok 复位;
//! - generation 防竞态:每次建连/停止/判死都递增代次,旧连接的
//!   迟到帧、关闭事件、重连定时器一律按代次丢弃(Dart P0-10)。
//!
//! 配额/帧长(与 Go 服务端 `client.go`/`mailbox.go` 对齐,客户端
//! 先行校验,避免发出去才吃 error 帧或被服务端断开):
//! - 出站单帧 ≤ 1MiB(服务端 SetReadLimit),入站单帧 ≤ 4MiB
//!   (邮箱单页服务端封顶 2MiB,留 JSON 开销余量);
//! - signal/mailbox 的 data(base64 文本)≤ 256KiB
//!   (maxSignalDataBytes / maxMailDataBytes);
//! - subscribe ids ≤ 512(maxSubscribe,超限截断,与服务端一致);
//! - endpoint ≤ 260B 且须 host:port;push token ≤ 4096B 可见 ASCII;
//! - deviceId `^[0-9a-zA-Z-]{1,64}$`,fingerprint 64 位小写 hex。
//! 服务端邮箱配额(每箱 500 封/16MiB、全库 2GiB)客户端无法预知,
//! 触顶时服务端回 error 帧,经 [`Event::ServerError`] 上报。

use crate::crypto::SecureCodec;
use crate::error::{Error, Result};
use crate::identity::Identity;
use crate::json::{self, Value};
use crate::util::{base64_decode, base64_encode, hex_encode};

/// 内置公共中转服务器(与 Dart `RendezvousClient.defaultUrl` 一致;
/// 传输层据此建连,本模块不解析 URL)。
pub const DEFAULT_URL: &str = "wss://littlelaw.joywiki.cc/ws";

/// 建连握手超时:连接后在此时间内没收到 hello_ok 主动断开重连
/// (服务端 authTimeout 同为 15s)。
pub const HANDSHAKE_TIMEOUT_MS: u64 = 15_000;
/// 邮箱轮询间隔(链路僵死兜底,双路投递的接收端)。
pub const MAIL_POLL_MS: i64 = 15_000;
/// 半开连接看门狗:超过此时长没收到服务端任何帧即判死重连。
pub const STALE_FRAME_MS: i64 = 45_000;
/// 重连退避初值 / 封顶(hello_ok 后复位到初值)。
pub const BACKOFF_INITIAL_MS: u64 = 1_000;
pub const BACKOFF_MAX_MS: u64 = 30_000;

/// 出站单帧上限(Go 服务端 maxMessageSize,超限服务端直接断开)。
pub const MAX_OUTBOUND_FRAME_BYTES: usize = 1 << 20;
/// 入站单帧上限(服务端邮箱单页 fetchMaxBytes=2MiB + 帧开销)。
pub const MAX_INBOUND_FRAME_BYTES: usize = 4 << 20;
/// signal/mailbox_push 的 data(base64 文本)上限(服务端同值)。
pub const MAX_DATA_B64_BYTES: usize = 256 << 10;
/// subscribe 单帧 ids 上限(服务端 maxSubscribe,超限截断)。
pub const MAX_SUBSCRIBE_IDS: usize = 512;
/// hello endpoint 上限(服务端同值,防 presence 广播放大)。
pub const MAX_ENDPOINT_BYTES: usize = 260;
/// push_register token 上限(服务端同值)。
pub const MAX_PUSH_TOKEN_BYTES: usize = 4096;
/// 单帧邮箱条目处理上限(服务端单页 50 封;超限部分不 ack,
/// 下次拉取重投,防畸形服务端一帧塞爆内存)。
pub const MAX_MAILBOX_ITEMS_PER_FRAME: usize = 500;
/// 单帧 presence online/offline 各自处理上限(订阅上限同量级)。
pub const MAX_PRESENCE_ENTRIES: usize = 512;
/// mailbox_ack 单帧 ids 上限(超限分帧;正常一页 ≤50)。
pub const MAX_ACK_IDS_PER_FRAME: usize = 512;
/// challenge nonce 上限(服务端为 32 位 hex;超限视为畸形丢弃)。
pub const MAX_NONCE_BYTES: usize = 256;

// ------------------------------------------------------------ 基础类型

/// 对端上线信息(可携带公网直连端点),与 Dart
/// `RendezvousPeerOnline` 对应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerOnline {
    pub id: String,
    /// host:port(对端 UPnP 映射,可空)。
    pub endpoint: Option<String>,
}

/// ICE 候选紧凑三元组 `[candidate, sdpMid, sdpMLineIndex]`
/// (与 Dart `_compactCandidate` / `_candidateFromCompact` 对应)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceCandidate {
    pub candidate: String,
    pub sdp_mid: String,
    pub sdp_mline_index: i64,
}

impl IceCandidate {
    pub fn to_value(&self) -> Value {
        Value::Array(vec![
            Value::str(self.candidate.clone()),
            Value::str(self.sdp_mid.clone()),
            Value::int(self.sdp_mline_index),
        ])
    }

    /// 容忍式解码:缺位/类型不对按 Dart 口径给默认值
    /// (candidate/sdpMid 空串、index 0)。
    pub fn from_value(v: &Value) -> IceCandidate {
        let items = v.as_array().unwrap_or(&[]);
        IceCandidate {
            candidate: items
                .first()
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string(),
            sdp_mid: items
                .get(1)
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string(),
            sdp_mline_index: items.get(2).and_then(|x| x.as_i64()).unwrap_or(0),
        }
    }
}

/// ICE 服务器条目(STUN/TURN),形状与 WebRTC `RTCIceServer`
/// JSON 一致:`{urls:[...],username?,credential?}`。TURN 条目
/// 带服务端签发的临时凭据(coturn use-auth-secret,见 Go
/// server/turn.go),STUN 条目无凭据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

impl IceServer {
    pub fn is_turn(&self) -> bool {
        self.urls
            .iter()
            .any(|u| u.starts_with("turn:") || u.starts_with("turns:"))
    }

    pub fn to_value(&self) -> Value {
        let mut pairs = vec![(
            "urls".into(),
            Value::Array(self.urls.iter().map(|u| Value::str(u.clone())).collect()),
        )];
        if let Some(username) = &self.username {
            pairs.push(("username".into(), Value::str(username.clone())));
        }
        if let Some(credential) = &self.credential {
            pairs.push(("credential".into(), Value::str(credential.clone())));
        }
        Value::Object(pairs)
    }
}

/// 服务端下发的 ICE 服务器集(`ice_servers` 帧)。`reason`
/// 非空表示 TURN 不可用(未配置/无凭据),此时 servers 为空或
/// 仅 STUN——如实上报,不伪造 TURN 条目。`ttl_secs` 为签发时
/// 凭据剩余寿命,`expires_at_unix` 为过期时刻(unix 秒,0 =
/// 无凭据);`received_at_ms` 由状态机收到帧时填(解码为 0)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServers {
    pub servers: Vec<IceServer>,
    pub ttl_secs: i64,
    pub expires_at_unix: i64,
    pub reason: Option<String>,
    pub received_at_ms: i64,
}

impl IceServers {
    pub fn has_turn(&self) -> bool {
        self.servers.iter().any(|s| s.is_turn() && s.credential.is_some())
    }

    /// 凭据剩余寿命秒数(无凭据/已过期为 ≤0)。
    pub fn remaining_secs(&self, now_ms: i64) -> i64 {
        if self.expires_at_unix <= 0 {
            return 0;
        }
        self.expires_at_unix - now_ms.div_euclid(1000)
    }

    /// 是否需要刷新:无 TURN(未配置,低频重试防服务端后开)
    /// 或剩余寿命进入最后 1/4(下限 30s)。壳在建
    /// PeerConnection 前据此决定是否等新凭据。
    pub fn needs_refresh(&self, now_ms: i64) -> bool {
        if !self.has_turn() {
            return now_ms.saturating_sub(self.received_at_ms) >= ICE_RETRY_NO_TURN_MS;
        }
        let threshold = (self.ttl_secs / 4).max(30);
        self.remaining_secs(now_ms) <= threshold
    }

    pub fn to_value(&self) -> Value {
        Value::Array(self.servers.iter().map(|s| s.to_value()).collect())
    }
}

/// 无 TURN 下发时的重试间隔(服务端可能后配置,低频即可)。
pub const ICE_RETRY_NO_TURN_MS: i64 = 600_000;
/// ice_servers 请求最小间隔(旧服务端不回帧时防刷)。
pub const ICE_REQUEST_MIN_INTERVAL_MS: i64 = 60_000;
/// 单帧 ICE 条目/URL 上限(防畸形服务端塞爆)。
pub const MAX_ICE_SERVERS: usize = 16;
pub const MAX_ICE_URLS_PER_SERVER: usize = 8;

/// 信令明文 kind(未知 kind 原样保留,上层自行忽略,与 Dart 一致)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalKind {
    Offer,
    Answer,
    Ice,
    PairAnswer,
    Other(String),
}

impl SignalKind {
    pub fn of_payload(payload: &Value) -> SignalKind {
        match payload.get("kind").and_then(|v| v.as_str()).unwrap_or("") {
            "offer" => SignalKind::Offer,
            "answer" => SignalKind::Answer,
            "ice" => SignalKind::Ice,
            "pair_answer" => SignalKind::PairAnswer,
            other => SignalKind::Other(other.to_string()),
        }
    }
}

/// offer 信令载荷(键序 kind/sdp/candidates,与 webrtc_link 一致;
/// 现版 offer 的 candidates 为空数组,候选走 ice 帧 trickle 补发)。
pub fn offer_payload(sdp: &str, candidates: &[IceCandidate]) -> Value {
    sdp_payload("offer", sdp, candidates)
}

/// answer 信令载荷(键序同 offer)。
pub fn answer_payload(sdp: &str, candidates: &[IceCandidate]) -> Value {
    sdp_payload("answer", sdp, candidates)
}

/// ice 信令载荷(键序 kind/candidates)。
pub fn ice_payload(candidates: &[IceCandidate]) -> Value {
    Value::Object(vec![
        ("kind".into(), Value::str("ice")),
        (
            "candidates".into(),
            Value::Array(candidates.iter().map(|c| c.to_value()).collect()),
        ),
    ])
}

/// pair_answer 信令载荷(键序 kind/blob,与 Dart sendPairAnswer 一致)。
pub fn pair_answer_payload(blob: &str) -> Value {
    Value::Object(vec![
        ("kind".into(), Value::str("pair_answer")),
        ("blob".into(), Value::str(blob)),
    ])
}

fn sdp_payload(kind: &str, sdp: &str, candidates: &[IceCandidate]) -> Value {
    Value::Object(vec![
        ("kind".into(), Value::str(kind)),
        ("sdp".into(), Value::str(sdp)),
        (
            "candidates".into(),
            Value::Array(candidates.iter().map(|c| c.to_value()).collect()),
        ),
    ])
}

/// 取信令载荷 sdp(缺失/类型不对为空串,与 Dart `as String? ?? ''` 一致)。
pub fn payload_sdp(payload: &Value) -> &str {
    payload.get("sdp").and_then(|v| v.as_str()).unwrap_or("")
}

/// 取信令载荷 candidates(缺失/非数组为空;元素容忍式解码)。
pub fn payload_candidates(payload: &Value) -> Vec<IceCandidate> {
    payload
        .get("candidates")
        .and_then(|v| v.as_array())
        .map(|items| items.iter().map(IceCandidate::from_value).collect())
        .unwrap_or_default()
}

// ------------------------------------------------------------ 校验与摘要

/// deviceId 格式(Go `deviceIDRe`):1..=64 位字母/数字/连字符。
pub fn valid_device_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// fingerprint 格式(Go `fingerprintRe`):64 位小写 hex。
pub fn valid_fingerprint(fp: &str) -> bool {
    fp.len() == 64
        && fp
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// endpoint 格式:≤260B 且 host:port(与 Go `net.SplitHostPort`
/// 同口径:须有非空 host 与非空 port,IPv6 host 须带方括号;
/// port 不强制纯数字,SplitHostPort 亦然)。
pub fn valid_endpoint(endpoint: &str) -> bool {
    if endpoint.is_empty() || endpoint.len() > MAX_ENDPOINT_BYTES {
        return false;
    }
    let (host, port) = if let Some(rest) = endpoint.strip_prefix('[') {
        match rest.split_once("]:") {
            Some((host, port)) => (host, port),
            None => return false,
        }
    } else {
        match endpoint.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (host, port),
            _ => return false,
        }
    };
    !host.is_empty() && !port.is_empty()
}

/// 挑战签名材料:域分隔 + 长度前缀(与 Go `authDigest` 一致;
/// 长度为字节数——Dart 用 UTF-16 码元数,但 deviceId/fingerprint/
/// nonce 均为 ASCII,两边恒等)。
pub fn auth_material(device_id: &str, fingerprint: &str, nonce: &str) -> String {
    let mut s = String::from("littlelaw-hello-v1|");
    for f in [device_id, fingerprint, nonce] {
        s.push_str(&f.len().to_string());
        s.push(':');
        s.push_str(f);
    }
    s
}

/// 挑战签名摘要 SHA256(auth_material),ECDSA 对此 32B 直接签名。
pub fn auth_digest(device_id: &str, fingerprint: &str, nonce: &str) -> [u8; 32] {
    llcrypto::sha256(auth_material(device_id, fingerprint, nonce).as_bytes())
}

/// E2E 上下文绑定 AAD:sender|recipient,密文被反射/重定向到
/// 其他上下文时认证失败(与 Dart `_aad` 一致)。
pub fn aad(from: &str, to: &str) -> Vec<u8> {
    format!("ll-rc-v1|{from}|{to}").into_bytes()
}

/// 用配对令牌加密一封信封/信令明文,返回 SecureCodec 打包字节
/// (nonce12 || ct || tag16),AAD 绑定 from→to。
pub fn seal_envelope(token: &str, from: &str, to: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    SecureCodec::new(token).encrypt(plaintext, &aad(from, to))
}

/// 解密一封信封/信令打包字节(AAD 绑定 from→to,方向反了必失败)。
pub fn open_envelope(token: &str, from: &str, to: &str, packed: &[u8]) -> Result<Vec<u8>> {
    SecureCodec::new(token).decrypt(packed, &aad(from, to))
}

// ------------------------------------------------------------ 退避

/// 下一档退避:翻倍封顶 30s(Dart 在重连定时器触发时推进)。
pub fn next_backoff_ms(current_ms: u64) -> u64 {
    current_ms
        .max(BACKOFF_INITIAL_MS)
        .saturating_mul(2)
        .min(BACKOFF_MAX_MS)
}

/// 本次重连延迟:backoff ±50% 抖动(公共服务器重启时全体客户端
/// 不齐连)。rand_u32 由调用方注入熵;结果落在
/// [backoff/2, backoff + backoff/2],与 Dart
/// `backoff + (randInt(backoff+1) - backoff/2)` 同分布同区间。
pub fn backoff_delay_ms(backoff_ms: u64, rand_u32: u32) -> u64 {
    if backoff_ms == 0 {
        return 0;
    }
    let offset = (rand_u32 as u64) % (backoff_ms + 1);
    backoff_ms + offset - backoff_ms / 2
}

// ------------------------------------------------------------ 帧编解码

fn frame_bytes(pairs: Vec<(String, Value)>) -> Vec<u8> {
    Value::Object(pairs).to_json().into_bytes()
}

/// hello 帧(键序 type/deviceId/fingerprint/cert/sig[/endpoint],
/// 与 Dart `_answerChallenge` 一致;endpoint 为空时省略该键)。
pub fn encode_hello(
    device_id: &str,
    fingerprint: &str,
    cert_pem: &str,
    sig_hex: &str,
    endpoint: Option<&str>,
) -> Vec<u8> {
    let mut pairs = vec![
        ("type".into(), Value::str("hello")),
        ("deviceId".into(), Value::str(device_id)),
        ("fingerprint".into(), Value::str(fingerprint)),
        ("cert".into(), Value::str(cert_pem)),
        ("sig".into(), Value::str(sig_hex)),
    ];
    if let Some(ep) = endpoint.filter(|e| !e.is_empty()) {
        pairs.push(("endpoint".into(), Value::str(ep)));
    }
    frame_bytes(pairs)
}

/// subscribe 帧(键序 type/ids;截断到上限由客户端方法负责,
/// 本函数按给定 ids 原样编码)。
pub fn encode_subscribe(ids: &[String]) -> Vec<u8> {
    frame_bytes(vec![
        ("type".into(), Value::str("subscribe")),
        (
            "ids".into(),
            Value::Array(ids.iter().map(|id| Value::str(id.clone())).collect()),
        ),
    ])
}

/// signal 帧(键序 type/to/data,data 为 base64 密文)。
pub fn encode_signal(to: &str, data_b64: &str) -> Vec<u8> {
    frame_bytes(vec![
        ("type".into(), Value::str("signal")),
        ("to".into(), Value::str(to)),
        ("data".into(), Value::str(data_b64)),
    ])
}

/// mailbox_push 帧(键序 type/to/data)。
pub fn encode_mailbox_push(to: &str, data_b64: &str) -> Vec<u8> {
    frame_bytes(vec![
        ("type".into(), Value::str("mailbox_push")),
        ("to".into(), Value::str(to)),
        ("data".into(), Value::str(data_b64)),
    ])
}

/// mailbox_fetch 帧。
pub fn encode_mailbox_fetch() -> Vec<u8> {
    frame_bytes(vec![("type".into(), Value::str("mailbox_fetch"))])
}

/// mailbox_ack 帧(键序 type/ids;分帧由客户端方法负责)。
pub fn encode_mailbox_ack(ids: &[u64]) -> Vec<u8> {
    frame_bytes(vec![
        ("type".into(), Value::str("mailbox_ack")),
        (
            "ids".into(),
            Value::Array(ids.iter().map(|id| Value::int(*id as i64)).collect()),
        ),
    ])
}

/// ice_servers 请求帧:已认证后请求 TURN 临时凭据(服务端按
/// 本连接 deviceId 签发,见 Go server/turn.go)。旧服务端
/// 不认识此 type 时静默忽略,客户端按无 TURN 处理。
pub fn encode_ice_servers_request() -> Vec<u8> {
    frame_bytes(vec![("type".into(), Value::str("ice_servers"))])
}

/// push_register 帧(键序 type/token/platform)。
pub fn encode_push_register(token: &str, platform: &str) -> Vec<u8> {
    frame_bytes(vec![
        ("type".into(), Value::str("push_register")),
        ("token".into(), Value::str(token)),
        ("platform".into(), Value::str(platform)),
    ])
}

/// 邮箱条目原始形态(解密前;字段类型不对时按 Dart 口径取
/// 空串/0,由状态机决定 ack 丢弃还是保留)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxItemRaw {
    pub id: u64,
    pub from: String,
    pub data: String,
}

/// 服务端→客户端帧(解码后)。未知 type 归 [`InboundFrame::Unknown`]
/// 静默忽略,与 Dart switch 无 default 分支一致。
#[derive(Debug, Clone, PartialEq)]
pub enum InboundFrame {
    Challenge {
        nonce: String,
    },
    HelloOk {
        server_time_ms: Option<i64>,
    },
    Presence {
        online: Vec<PeerOnline>,
        offline: Vec<String>,
    },
    PeerOnline(PeerOnline),
    PeerOffline(String),
    Signal {
        from: String,
        data: String,
    },
    Mailbox {
        items: Vec<MailboxItemRaw>,
    },
    IceServers(IceServers),
    Error {
        message: String,
    },
    Unknown {
        kind: String,
    },
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

/// presence 条目:新格式 `{id,endpoint?}` 与旧格式纯 id 字符串
/// 都认;id 非法/为空跳过,endpoint 超长按无端点处理。
fn parse_presence_item(v: &Value) -> Option<PeerOnline> {
    let (id, endpoint) = match v {
        Value::Str(s) => (s.as_str(), None),
        Value::Object(_) => {
            let ep = str_field(v, "endpoint");
            (
                str_field(v, "id"),
                if ep.is_empty() || ep.len() > MAX_ENDPOINT_BYTES {
                    None
                } else {
                    Some(ep.to_string())
                },
            )
        }
        _ => return None,
    };
    if !valid_device_id(id) {
        return None;
    }
    Some(PeerOnline {
        id: id.to_string(),
        endpoint,
    })
}

/// 邮箱条目 id:Dart `rawId is num ? toInt : 0`(浮点截断);
/// 负数/非数字归 0(服务端 id 为 uint64 自增,0 表示无 id)。
fn parse_mail_id(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Num(raw)) => raw
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite() && *f > 0.0)
            .map(|f| f as u64)
            .unwrap_or(0),
        _ => 0,
    }
}

/// 解码一帧服务端文本消息。全程类型安全取值:字段类型不对只
/// 影响该字段/条目,不抛错毒化连接(与 Dart `_onMessage` 一致);
/// 仅帧本身超长/非 UTF-8/非 JSON 对象时返回 Err。
pub fn decode_inbound_frame(bytes: &[u8]) -> Result<InboundFrame> {
    if bytes.len() > MAX_INBOUND_FRAME_BYTES {
        return Err(Error::Format("rendezvous frame too large"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Format("frame not UTF-8"))?;
    let f = json::parse(text)?;
    if !f.is_object() {
        return Err(Error::Format("frame not a JSON object"));
    }
    let kind = str_field(&f, "type");
    Ok(match kind {
        "challenge" => InboundFrame::Challenge {
            nonce: str_field(&f, "nonce").to_string(),
        },
        "hello_ok" => InboundFrame::HelloOk {
            server_time_ms: f.get("serverTime").and_then(|v| v.as_i64()),
        },
        "presence" => {
            let online = f
                .get("online")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .take(MAX_PRESENCE_ENTRIES)
                        .filter_map(parse_presence_item)
                        .collect()
                })
                .unwrap_or_default();
            let offline = f
                .get("offline")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .take(MAX_PRESENCE_ENTRIES)
                        .filter_map(|v| v.as_str())
                        .filter(|id| valid_device_id(id))
                        .map(|id| id.to_string())
                        .collect()
                })
                .unwrap_or_default();
            InboundFrame::Presence { online, offline }
        }
        "peer_online" => {
            let ep = str_field(&f, "endpoint");
            InboundFrame::PeerOnline(PeerOnline {
                id: str_field(&f, "id").to_string(),
                endpoint: if ep.is_empty() || ep.len() > MAX_ENDPOINT_BYTES {
                    None
                } else {
                    Some(ep.to_string())
                },
            })
        }
        "peer_offline" => InboundFrame::PeerOffline(str_field(&f, "id").to_string()),
        "signal" => InboundFrame::Signal {
            from: str_field(&f, "from").to_string(),
            data: str_field(&f, "data").to_string(),
        },
        "mailbox" => {
            let items = f
                .get("items")
                .and_then(|v| v.as_array())
                .map(|raw_items| {
                    raw_items
                        .iter()
                        .take(MAX_MAILBOX_ITEMS_PER_FRAME)
                        .map(|raw| MailboxItemRaw {
                            id: parse_mail_id(raw.get("id")),
                            from: str_field(raw, "from").to_string(),
                            data: str_field(raw, "data").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            InboundFrame::Mailbox { items }
        }
        "ice_servers" => InboundFrame::IceServers(parse_ice_servers(&f)),
        "error" => InboundFrame::Error {
            message: truncate_str(str_field(&f, "message"), 4096),
        },
        other => InboundFrame::Unknown {
            kind: other.to_string(),
        },
    })
}

/// 解析 ice_servers 帧:条目/URL 数与字段长度封顶,类型不对
/// 的条目丢弃;urls 只收 stun:/turn:/turns: 前缀(防服务端
/// 下发任意 scheme 喂给 PeerConnection)。
fn parse_ice_servers(f: &Value) -> IceServers {
    let mut servers = Vec::new();
    if let Some(items) = f.get("iceServers").and_then(|v| v.as_array()) {
        for item in items.iter().take(MAX_ICE_SERVERS) {
            let urls: Vec<String> = item
                .get("urls")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|u| u.as_str())
                        .filter(|u| {
                            u.len() <= 512
                                && (u.starts_with("stun:")
                                    || u.starts_with("turn:")
                                    || u.starts_with("turns:"))
                        })
                        .take(MAX_ICE_URLS_PER_SERVER)
                        .map(|u| u.to_string())
                        .collect()
                })
                .unwrap_or_default();
            if urls.is_empty() {
                continue;
            }
            let field = |key: &str| {
                item.get(key)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                    .map(|s| s.to_string())
            };
            servers.push(IceServer {
                urls,
                username: field("username"),
                credential: field("credential"),
            });
        }
    }
    let reason = f
        .get("reason")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| truncate_str(s, 512));
    IceServers {
        servers,
        ttl_secs: f.get("ttl").and_then(|v| v.as_i64()).unwrap_or(0).max(0),
        expires_at_unix: f
            .get("expiresAt")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0),
        reason,
        received_at_ms: 0,
    }
}

fn truncate_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// 日志/报错用短 id(与 Dart `_shortId` 一致:>8 字符截断加 …)。
fn short_id(id: &str) -> String {
    if id.chars().count() <= 8 {
        id.to_string()
    } else {
        format!("{}…", id.chars().take(8).collect::<String>())
    }
}

// ------------------------------------------------------------ 状态机

/// 客户端配置(endpoint 注册时上报,可空;握手超时默认 15s)。
#[derive(Debug, Clone)]
pub struct RendezvousConfig {
    pub endpoint: Option<String>,
    pub handshake_timeout_ms: u64,
}

impl Default for RendezvousConfig {
    fn default() -> Self {
        RendezvousConfig {
            endpoint: None,
            handshake_timeout_ms: HANDSHAKE_TIMEOUT_MS,
        }
    }
}

/// 连接阶段。`Up` 即 Dart `_up`(hello_ok 已到)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// 已发起建连,等 challenge。
    AwaitingChallenge,
    /// hello 已发,等 hello_ok。
    Authenticating,
    Up,
    /// 连接已死,等退避到期重连。
    Backoff,
    Stopped,
}

/// 要传输层执行的动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// 建立新连接;此后该连接的帧/关闭事件都带此 generation 回报。
    Connect { generation: u64 },
    /// 关闭该 generation 的连接(停止/重启/判死)。
    Close { generation: u64 },
    /// after_ms 后调用 `tick`(届时状态机自动重连);
    /// generation 为重连令牌,期间 start/stop 会使其失效。
    ScheduleReconnect { after_ms: u64, generation: u64 },
}

/// 状态机事件(与 Dart 各 Stream 对应:sans-IO 下统一走事件流)。
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// hello_ok:已认证上线(connectionState true)。
    Connected {
        server_time_ms: Option<i64>,
    },
    /// 连接断开/停止(connectionState false;仅曾 Up 时发出)。
    Disconnected,
    PeerOnline(PeerOnline),
    PeerOffline(String),
    /// 已解密信令(payload 为明文 JSON 对象)。
    Signal {
        from: String,
        payload: Value,
    },
    /// 配对应答引导包(pairAnswers)。
    PairAnswer {
        from: String,
        blob: String,
    },
    /// 已解密离线信封(mail;落库成功后调 ack_mail 确认,
    /// 未 ack 下次拉取重投,应用层须幂等去重)。
    Mail {
        id: u64,
        from: String,
        envelope_bytes: Vec<u8>,
    },
    /// 服务端下发的 ICE 服务器集(STUN/TURN 临时凭据);
    /// 状态机已缓存,壳也可经 facade webrtc.iceServers 同步取。
    IceServers(IceServers),
    /// 服务端 error 帧(认证失败/邮箱满/限频等,errors)。
    ServerError(String),
    /// 本地错误(邮箱毒丸解密失败等,errors)。
    Error(String),
    /// 畸形/超长帧被丢弃(连接不受影响;Dart 版静默,此处可观测)。
    FrameDropped(&'static str),
}

/// 一次状态机推进的产出:待发帧字节 + 传输动作 + 事件。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Outcome {
    pub frames: Vec<Vec<u8>>,
    pub actions: Vec<Action>,
    pub events: Vec<Event>,
}

impl Outcome {
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty() && self.actions.is_empty() && self.events.is_empty()
    }
}

/// Rendezvous 客户端状态机。职责:注册(ECDSA 挑战认证)、
/// presence 订阅、信令收发(密文)、离线邮箱推拉(密文)。
/// 对端令牌表由上层从 store 同步进来([`Self::set_peers`]),
/// 本模块不直接依赖 store。
pub struct RendezvousClient {
    identity: Identity,
    private_scalar: [u8; 32],
    endpoint: Option<String>,
    handshake_timeout_ms: u64,
    /// 已配对对端 (device_id, token),保持上层给定顺序
    /// (subscribe ids 顺序与此一致)。
    peers: Vec<(String, String)>,
    /// 回退令牌:信令/邮箱来自未入账设备(远程配对受邀方)时
    /// 用进行中的邀请令牌尝试解密;send_pair_answer 优先用它加密。
    fallback_token: Option<String>,

    generation: u64,
    phase: Phase,
    stopping: bool,
    backoff_ms: u64,
    handshake_deadline_ms: Option<i64>,
    next_poll_ms: Option<i64>,
    last_frame_at_ms: Option<i64>,
    reconnect_at_ms: Option<i64>,
    online: Vec<PeerOnline>,
    /// 最近一次服务端下发的 ICE 服务器集(断线不清除:
    /// TURN 凭据在过期前跨重连仍有效)。
    ice_servers: Option<IceServers>,
    /// 最近一次发出 ice_servers 请求的时刻(限频防刷)。
    ice_requested_at_ms: Option<i64>,
}

impl RendezvousClient {
    /// 校验身份格式与私钥可用性后构造(服务端 hello 校验的
    /// 客户端先行版:格式不对在建连前就报错,不等 error 帧)。
    pub fn new(identity: Identity, config: RendezvousConfig) -> Result<RendezvousClient> {
        if !valid_device_id(&identity.device_id) {
            return Err(Error::Arg("invalid deviceId"));
        }
        if !valid_fingerprint(&identity.fingerprint) {
            return Err(Error::Arg("invalid fingerprint"));
        }
        if config.handshake_timeout_ms == 0 {
            return Err(Error::Arg("handshake timeout must be positive"));
        }
        let endpoint = normalize_endpoint(config.endpoint)?;
        let private_scalar = identity.private_scalar()?;
        if llcrypto::p256_public_from_scalar(&private_scalar).is_none() {
            return Err(Error::Key);
        }
        Ok(RendezvousClient {
            identity,
            private_scalar,
            endpoint,
            handshake_timeout_ms: config.handshake_timeout_ms,
            peers: Vec::new(),
            fallback_token: None,
            generation: 0,
            phase: Phase::Idle,
            stopping: false,
            backoff_ms: BACKOFF_INITIAL_MS,
            handshake_deadline_ms: None,
            next_poll_ms: None,
            last_frame_at_ms: None,
            reconnect_at_ms: None,
            online: Vec::new(),
            ice_servers: None,
            ice_requested_at_ms: None,
        })
    }

    pub fn device_id(&self) -> &str {
        &self.identity.device_id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// 是否已认证上线(Dart `connected`)。
    pub fn is_connected(&self) -> bool {
        self.phase == Phase::Up
    }

    /// 当前在线对端快照(Dart peerOnlineEx 的快照语义:
    /// 新监听者先读快照,再消费后续事件)。
    pub fn online_peers(&self) -> &[PeerOnline] {
        &self.online
    }

    /// 最近下发的 ICE 服务器集缓存(从未收到为 None)。
    pub fn ice_servers(&self) -> Option<&IceServers> {
        self.ice_servers.as_ref()
    }

    /// ICE 缓存是否需要刷新(无缓存/无 TURN 到重试期/
    /// 凭据进入最后 1/4 寿命)。
    pub fn ice_servers_needs_refresh(&self, now_ms: i64) -> bool {
        match &self.ice_servers {
            None => true,
            Some(ice) => ice.needs_refresh(now_ms),
        }
    }

    /// 请求刷新 ICE 服务器集:已上线且距上次请求 ≥ 最小间隔
    /// 时发 ice_servers 帧,否则空产出(调用方读缓存即可)。
    /// force=true 跳过最小间隔(壳明确要新凭据时),仍须上线。
    pub fn request_ice_servers(&mut self, now_ms: i64, force: bool) -> Outcome {
        let mut out = Outcome::default();
        if !self.is_connected() {
            return out;
        }
        if !force {
            if let Some(last) = self.ice_requested_at_ms {
                if now_ms.saturating_sub(last) < ICE_REQUEST_MIN_INTERVAL_MS {
                    return out;
                }
            }
        }
        self.ice_requested_at_ms = Some(now_ms);
        out.frames.push(encode_ice_servers_request());
        out
    }

    /// 当前退避档位(ms,诊断/测试用)。
    pub fn backoff_ms(&self) -> u64 {
        self.backoff_ms
    }

    /// 下一个需调用 tick 的时刻(握手截止/邮箱轮询/重连到期),
    /// 无待办定时器时 None。传输层据此设定时器即可。
    pub fn next_deadline_ms(&self) -> Option<i64> {
        match self.phase {
            Phase::AwaitingChallenge | Phase::Authenticating => self.handshake_deadline_ms,
            Phase::Up => self.next_poll_ms,
            Phase::Backoff => self.reconnect_at_ms,
            Phase::Idle | Phase::Stopped => None,
        }
    }

    /// 同步已配对对端表(顺序即 subscribe ids 顺序);
    /// 配对变化后上层应再调 [`Self::subscribe_peers`]。
    pub fn set_peers(&mut self, peers: Vec<(String, String)>) {
        self.peers = peers;
    }

    pub fn upsert_peer(&mut self, device_id: String, token: String) {
        if let Some(slot) = self.peers.iter_mut().find(|(id, _)| *id == device_id) {
            slot.1 = token;
        } else {
            self.peers.push((device_id, token));
        }
    }

    pub fn remove_peer(&mut self, device_id: &str) {
        self.peers.retain(|(id, _)| id != device_id);
    }

    /// 设置/清除回退(邀请)令牌。
    pub fn set_fallback_token(&mut self, token: Option<String>) {
        self.fallback_token = token;
    }

    /// 设置本机公网直连端点(下一次 hello 时上报;空串视为清除)。
    pub fn set_endpoint(&mut self, endpoint: Option<String>) -> Result<()> {
        self.endpoint = normalize_endpoint(endpoint)?;
        Ok(())
    }

    fn peer_token(&self, peer_id: &str) -> Option<&str> {
        self.peers
            .iter()
            .find(|(id, _)| id == peer_id)
            .map(|(_, token)| token.as_str())
    }

    fn is_live(&self) -> bool {
        matches!(
            self.phase,
            Phase::AwaitingChallenge | Phase::Authenticating | Phase::Up
        )
    }

    // -------------------------------------------------------- 生命周期

    /// 启动/重启:复位退避,拆旧连接(作废其代次),发起新连接。
    pub fn start(&mut self, now_ms: i64) -> Outcome {
        self.stopping = false;
        self.backoff_ms = BACKOFF_INITIAL_MS;
        let mut out = Outcome::default();
        if self.is_live() {
            out.actions.push(Action::Close {
                generation: self.generation,
            });
        }
        self.mark_down(&mut out);
        self.begin_connect(now_ms, &mut out);
        out
    }

    /// 停止:作废当前代次全部回调/定时器,迟到事件直接忽略;
    /// 不再自动重连(与 Dart stop 一致)。
    pub fn stop(&mut self) -> Outcome {
        self.stopping = true;
        let mut out = Outcome::default();
        if self.is_live() {
            out.actions.push(Action::Close {
                generation: self.generation,
            });
        }
        self.generation = self.generation.wrapping_add(1);
        self.mark_down(&mut out);
        self.phase = Phase::Stopped;
        self.reconnect_at_ms = None;
        out
    }

    /// 传输层回报某代次连接已关闭/出错/建连失败:当前代次则
    /// 判死并排重连,过期代次的迟到事件直接忽略(不动新连接)。
    pub fn handle_closed(&mut self, generation: u64, now_ms: i64, rand_u32: u32) -> Outcome {
        let mut out = Outcome::default();
        if generation != self.generation || self.stopping || !self.is_live() {
            return out;
        }
        self.fail_connection(now_ms, rand_u32, false, &mut out);
        out
    }

    /// 定时器推进:握手超时判死、邮箱轮询(+半开看门狗)、
    /// 退避到期重连。rand_u32 供判死时算重连抖动。
    pub fn tick(&mut self, now_ms: i64, rand_u32: u32) -> Outcome {
        let mut out = Outcome::default();
        match self.phase {
            Phase::AwaitingChallenge | Phase::Authenticating => {
                if matches!(self.handshake_deadline_ms, Some(d) if now_ms >= d) {
                    self.fail_connection(now_ms, rand_u32, true, &mut out);
                }
            }
            Phase::Up => {
                // TURN 凭据临近过期/未下发到重试期:提前刷新,
                // 不等建 PeerConnection 时才发现凭据已死。
                if self.ice_servers_needs_refresh(now_ms) {
                    let refresh = self.request_ice_servers(now_ms, false);
                    out.frames.extend(refresh.frames);
                }
                if matches!(self.next_poll_ms, Some(poll) if now_ms >= poll) {
                    // 半开看门狗:TCP 已死但 FIN 到不了时发送仍"成功",
                    // 投递会静默蒸发;45s 无服务端帧主动判死重连。
                    if matches!(self.last_frame_at_ms, Some(last) if now_ms - last > STALE_FRAME_MS)
                    {
                        self.fail_connection(now_ms, rand_u32, true, &mut out);
                    } else {
                        out.frames.push(encode_mailbox_fetch());
                        self.next_poll_ms = Some(now_ms.saturating_add(MAIL_POLL_MS));
                    }
                }
            }
            Phase::Backoff => {
                if matches!(self.reconnect_at_ms, Some(due) if now_ms >= due) && !self.stopping {
                    // Dart 在定时器触发时推进退避档位再建连:
                    // 延迟序列 1s,2s,4s,…,30s,30s。
                    self.backoff_ms = next_backoff_ms(self.backoff_ms);
                    self.begin_connect(now_ms, &mut out);
                }
            }
            Phase::Idle | Phase::Stopped => {}
        }
        out
    }

    fn begin_connect(&mut self, now_ms: i64, out: &mut Outcome) {
        self.generation = self.generation.wrapping_add(1);
        self.phase = Phase::AwaitingChallenge;
        self.handshake_deadline_ms = Some(now_ms.saturating_add(self.handshake_timeout_ms as i64));
        self.next_poll_ms = None;
        self.reconnect_at_ms = None;
        out.actions.push(Action::Connect {
            generation: self.generation,
        });
    }

    /// 当前连接判死:作废代次、清在线快照、按退避排重连。
    fn fail_connection(
        &mut self,
        now_ms: i64,
        rand_u32: u32,
        close_current: bool,
        out: &mut Outcome,
    ) {
        let dead = self.generation;
        self.generation = self.generation.wrapping_add(1);
        if close_current {
            out.actions.push(Action::Close { generation: dead });
        }
        self.mark_down(out);
        self.phase = Phase::Backoff;
        let delay = backoff_delay_ms(self.backoff_ms, rand_u32);
        self.reconnect_at_ms = Some(now_ms.saturating_add(delay as i64));
        out.actions.push(Action::ScheduleReconnect {
            after_ms: delay,
            generation: self.generation,
        });
    }

    fn mark_down(&mut self, out: &mut Outcome) {
        self.handshake_deadline_ms = None;
        self.next_poll_ms = None;
        // 重连后以新的 presence 快照为准,不回放陈旧状态。
        self.online.clear();
        if self.phase == Phase::Up {
            out.events.push(Event::Disconnected);
        }
        if self.is_live() {
            self.phase = Phase::Idle;
        }
    }

    // -------------------------------------------------------- 入站帧

    /// 喂入一帧服务端文本消息。旧代次/已停止/无活连接时整帧
    /// 丢弃且无任何副作用(generation 防竞态)。
    pub fn handle_frame(
        &mut self,
        generation: u64,
        bytes: &[u8],
        now_ms: i64,
        rand_u32: u32,
    ) -> Outcome {
        let mut out = Outcome::default();
        if generation != self.generation || self.stopping || !self.is_live() {
            return out;
        }
        // 任何帧都证明链路活着(畸形帧亦然,与 Dart 一致)。
        self.last_frame_at_ms = Some(now_ms);
        if bytes.len() > MAX_INBOUND_FRAME_BYTES {
            out.events.push(Event::FrameDropped("frame too large"));
            return out;
        }
        let frame = match decode_inbound_frame(bytes) {
            Ok(frame) => frame,
            Err(_) => {
                out.events.push(Event::FrameDropped("malformed frame"));
                return out;
            }
        };
        match frame {
            InboundFrame::Challenge { nonce } => {
                self.answer_challenge(&nonce, now_ms, rand_u32, &mut out)
            }
            InboundFrame::HelloOk { server_time_ms } => {
                self.phase = Phase::Up;
                self.handshake_deadline_ms = None;
                self.backoff_ms = BACKOFF_INITIAL_MS;
                self.next_poll_ms = Some(now_ms.saturating_add(MAIL_POLL_MS));
                out.events.push(Event::Connected { server_time_ms });
                out.frames.push(self.subscribe_frame());
                out.frames.push(encode_mailbox_fetch());
                // 预取 TURN 临时凭据缓存:通话/远控建
                // PeerConnection 时同步可取,不必等一轮往返。
                // 缓存仍新鲜时不重复请求;旧服务端忽略此帧。
                if self.ice_servers_needs_refresh(now_ms) {
                    self.ice_requested_at_ms = Some(now_ms);
                    out.frames.push(encode_ice_servers_request());
                }
            }
            InboundFrame::Presence { online, offline } => {
                for peer in online {
                    self.upsert_online(peer.clone());
                    out.events.push(Event::PeerOnline(peer));
                }
                for id in offline {
                    self.online.retain(|p| p.id != id);
                    out.events.push(Event::PeerOffline(id));
                }
            }
            InboundFrame::PeerOnline(peer) => {
                if valid_device_id(&peer.id) {
                    self.upsert_online(peer.clone());
                    out.events.push(Event::PeerOnline(peer));
                }
            }
            InboundFrame::PeerOffline(id) => {
                if valid_device_id(&id) {
                    self.online.retain(|p| p.id != id);
                    out.events.push(Event::PeerOffline(id));
                }
            }
            InboundFrame::Signal { from, data } => self.handle_signal(&from, &data, &mut out),
            InboundFrame::Mailbox { items } => self.handle_mailbox(&items, &mut out),
            InboundFrame::IceServers(mut ice) => {
                ice.received_at_ms = now_ms;
                self.ice_servers = Some(ice.clone());
                out.events.push(Event::IceServers(ice));
            }
            InboundFrame::Error { message } => {
                if !message.is_empty() {
                    out.events.push(Event::ServerError(message));
                }
            }
            InboundFrame::Unknown { .. } => {}
        }
        out
    }

    fn upsert_online(&mut self, peer: PeerOnline) {
        if let Some(slot) = self.online.iter_mut().find(|p| p.id == peer.id) {
            *slot = peer;
        } else {
            self.online.push(peer);
        }
    }

    /// 用身份私钥对挑战摘要签名,回 hello 帧完成认证。
    fn answer_challenge(&mut self, nonce: &str, now_ms: i64, rand_u32: u32, out: &mut Outcome) {
        if nonce.is_empty() || nonce.len() > MAX_NONCE_BYTES {
            return;
        }
        let digest = auth_digest(&self.identity.device_id, &self.identity.fingerprint, nonce);
        match llcrypto::p256_sign_digest(&self.private_scalar, &digest) {
            Ok(sig) => {
                if self.phase != Phase::Up {
                    self.phase = Phase::Authenticating;
                }
                out.frames.push(encode_hello(
                    &self.identity.device_id,
                    &self.identity.fingerprint,
                    &self.identity.cert_pem,
                    &hex_encode(&sig),
                    self.endpoint.as_deref(),
                ));
            }
            Err(_) => {
                // 构造时已验私钥,此处不可达;真发生则判死重连,
                // 不无限挂在"已连未认证"(Dart 靠握手超时兜底)。
                out.events
                    .push(Event::Error("challenge signing failed".to_string()));
                self.fail_connection(now_ms, rand_u32, true, out);
            }
        }
    }

    /// 候选令牌:已配对令牌 + 回退邀请令牌(应对令牌轮换/
    /// 未入账来源)。返回 (候选, 是否已知对端)——邮箱 ack 分支
    /// 需区分"未知对端"(保留重试)与"已知对端解不开"(毒丸丢弃)。
    fn candidate_tokens(&self, from: &str) -> (Vec<String>, bool) {
        let known = self.peer_token(from);
        let mut tokens = Vec::new();
        if let Some(token) = known {
            tokens.push(token.to_string());
        }
        if let Some(token) = &self.fallback_token {
            tokens.push(token.clone());
        }
        (tokens, known.is_some())
    }

    fn decrypt_from(&self, from: &str, packed: &[u8]) -> (Option<Vec<u8>>, bool) {
        let (tokens, known) = self.candidate_tokens(from);
        let aad = aad(from, &self.identity.device_id);
        for token in &tokens {
            if let Ok(plain) = SecureCodec::new(token).decrypt(packed, &aad) {
                return (Some(plain), known);
            }
        }
        (None, known)
    }

    fn handle_signal(&mut self, from: &str, data: &str, out: &mut Outcome) {
        if from.is_empty() || data.is_empty() || data.len() > MAX_DATA_B64_BYTES {
            return;
        }
        // 反射防护:声称来自自己的信令直接丢弃。
        if from == self.identity.device_id {
            return;
        }
        let Ok(packed) = base64_decode(data) else {
            return;
        };
        let (plain, _) = self.decrypt_from(from, &packed);
        let Some(plain) = plain else {
            // 公网远控(remote_public)未配对信令:无配对令牌
            // 可密封,载荷本身是 JSON 且敏感阶段在载荷内做
            // ECDH 会话加密(见 remote_public)。只接受
            // kind=remote_public 的对象,其余解不开的一律
            // 静默丢弃(与既有毒丸口径一致);from 仍是服务端
            // 认证过的 deviceId,伪造不了。
            if let Ok(text) = std::str::from_utf8(&packed) {
                if let Ok(payload) = json::parse(text) {
                    if payload.is_object()
                        && payload.get("kind").and_then(|k| k.as_str())
                            == Some(crate::remote_public::PUBLIC_SIGNAL_KIND)
                    {
                        out.events.push(Event::Signal {
                            from: from.to_string(),
                            payload,
                        });
                    }
                }
            }
            return;
        };
        let Ok(text) = std::str::from_utf8(&plain) else {
            return;
        };
        let Ok(payload) = json::parse(text) else {
            return;
        };
        if !payload.is_object() {
            return;
        }
        if SignalKind::of_payload(&payload) == SignalKind::PairAnswer {
            let blob = payload.get("blob").and_then(|v| v.as_str()).unwrap_or("");
            if !blob.is_empty() {
                out.events.push(Event::PairAnswer {
                    from: from.to_string(),
                    blob: blob.to_string(),
                });
            }
            return;
        }
        out.events.push(Event::Signal {
            from: from.to_string(),
            payload,
        });
    }

    fn handle_mailbox(&mut self, items: &[MailboxItemRaw], out: &mut Outcome) {
        // 立即 ack 的 id:反射/伪造、畸形不可解、已知对端毒丸。
        // 解密成功的不在此列——ack 后置到应用落库成功后。
        let mut ack_ids: Vec<u64> = Vec::new();
        for item in items {
            let malformed = item.from == self.identity.device_id
                || item.from.is_empty()
                || item.data.is_empty()
                || item.data.len() > MAX_DATA_B64_BYTES;
            if malformed {
                if item.id > 0 {
                    ack_ids.push(item.id);
                }
                continue;
            }
            let Ok(packed) = base64_decode(&item.data) else {
                if item.id > 0 {
                    ack_ids.push(item.id); // 畸形 base64 永不可解:ack 防堵队
                }
                continue;
            };
            let (plain, known_peer) = self.decrypt_from(&item.from, &packed);
            match plain {
                Some(envelope_bytes) => out.events.push(Event::Mail {
                    id: item.id,
                    from: item.from.clone(),
                    envelope_bytes,
                }),
                None if !known_peer => {
                    // 对端未知(未配对/未入账):不 ack 保留在服务端,
                    // 配对入账后下次拉取重试(有无回退令牌同策略)。
                    continue;
                }
                None => {
                    // 已知对端但令牌全解不开:旧令牌毒丸,ack 丢弃
                    // 防堵队/占配额,并报错让用户可见。
                    out.events.push(Event::Error(format!(
                        "邮箱消息解密失败(来自 {})",
                        short_id(&item.from)
                    )));
                    if item.id > 0 {
                        ack_ids.push(item.id);
                    }
                }
            }
        }
        if !ack_ids.is_empty() {
            out.frames.push(encode_mailbox_ack(&ack_ids));
        }
    }

    // -------------------------------------------------------- 出站 API

    fn require_up(&self) -> Result<()> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(Error::Arg("rendezvous not connected"))
        }
    }

    fn check_recipient(&self, to: &str) -> Result<()> {
        if valid_device_id(to) {
            Ok(())
        } else {
            Err(Error::Arg("invalid recipient deviceId"))
        }
    }

    /// 加密明文为 data(base64),先行配额校验:打包长 =
    /// 明文 + nonce12 + tag16,base64 长超 256KiB 直接报错
    /// (服务端 message/signal too large 的客户端先行版)。
    fn seal_data(&self, to: &str, token: &str, plaintext: &[u8]) -> Result<String> {
        let packed_len = plaintext.len() + 12 + 16;
        if (packed_len + 2) / 3 * 4 > MAX_DATA_B64_BYTES {
            return Err(Error::Arg("message too large"));
        }
        let packed = seal_envelope(token, &self.identity.device_id, to, plaintext)?;
        Ok(base64_encode(&packed))
    }

    fn checked_frame(&self, frame: Vec<u8>) -> Result<Outcome> {
        if frame.len() > MAX_OUTBOUND_FRAME_BYTES {
            return Err(Error::Arg("frame too large"));
        }
        Ok(Outcome {
            frames: vec![frame],
            ..Outcome::default()
        })
    }

    fn subscribe_frame(&self) -> Vec<u8> {
        let ids: Vec<String> = self
            .peers
            .iter()
            .take(MAX_SUBSCRIBE_IDS)
            .map(|(id, _)| id.clone())
            .collect();
        encode_subscribe(&ids)
    }

    /// 订阅全部已配对设备的在线状态(配对变化后重新调用;
    /// 未上线时静默无操作,与 Dart subscribePeers 一致)。
    pub fn subscribe_peers(&mut self) -> Outcome {
        let mut out = Outcome::default();
        if self.is_connected() {
            out.frames.push(self.subscribe_frame());
        }
        out
    }

    /// 订阅指定 ids(超 512 截断,与服务端一致)。
    pub fn subscribe_ids(&mut self, ids: &[String]) -> Outcome {
        let mut out = Outcome::default();
        if self.is_connected() {
            let capped = &ids[..ids.len().min(MAX_SUBSCRIBE_IDS)];
            out.frames.push(encode_subscribe(capped));
        }
        out
    }

    /// 发送信令(内部加密,AAD 绑定收发双方)。
    /// 未连接/未知对端/载荷非对象/超配额返回 Err
    /// (Dart sendSignal 抛 StateError 的对应)。
    pub fn send_signal(&mut self, to: &str, payload: &Value) -> Result<Outcome> {
        self.require_up()?;
        self.check_recipient(to)?;
        if !payload.is_object() {
            return Err(Error::Arg("signal payload must be a JSON object"));
        }
        let token = self
            .peer_token(to)
            .ok_or(Error::Arg("unknown peer"))?
            .to_string();
        let data = self.seal_data(to, &token, payload.to_json().as_bytes())?;
        self.checked_frame(encode_signal(to, &data))
    }

    /// 发送公网远控信令(remote_public):对端未配对、无共享
    /// 令牌,data 为 base64(载荷 JSON) 不做令牌密封——
    /// 验证码证明与键鼠等敏感内容由 remote_public 在载荷内
    /// 以临时 ECDH 会话密钥加密,中继只见握手元数据与密文。
    /// 只允许 kind=remote_public 载荷,防此通道被借道发
    /// 明文业务信令;配额与 send_signal 同口径。
    pub fn send_public_signal(&mut self, to: &str, payload: &Value) -> Result<Outcome> {
        self.require_up()?;
        self.check_recipient(to)?;
        if !payload.is_object()
            || payload.get("kind").and_then(|k| k.as_str())
                != Some(crate::remote_public::PUBLIC_SIGNAL_KIND)
        {
            return Err(Error::Arg(
                "public signal payload kind must be remote_public",
            ));
        }
        let data = base64_encode(payload.to_json().as_bytes());
        if data.len() > MAX_DATA_B64_BYTES {
            return Err(Error::Arg("message too large"));
        }
        self.checked_frame(encode_signal(to, &data))
    }

    /// 发送 offer 信令。
    pub fn send_offer(
        &mut self,
        to: &str,
        sdp: &str,
        candidates: &[IceCandidate],
    ) -> Result<Outcome> {
        self.send_signal(to, &offer_payload(sdp, candidates))
    }

    /// 发送 answer 信令。
    pub fn send_answer(
        &mut self,
        to: &str,
        sdp: &str,
        candidates: &[IceCandidate],
    ) -> Result<Outcome> {
        self.send_signal(to, &answer_payload(sdp, candidates))
    }

    /// 发送 trickle ICE 候选信令。
    pub fn send_ice(&mut self, to: &str, candidates: &[IceCandidate]) -> Result<Outcome> {
        self.send_signal(to, &ice_payload(candidates))
    }

    /// 发送配对应答(受邀方把 answer 引导包推回邀请方)。
    /// 加密优先用回退的 offer 原始令牌:邀请方此时还没把受邀方
    /// 入账,只能靠邀请令牌解密;无回退令牌时用已配对令牌。
    pub fn send_pair_answer(&mut self, to: &str, blob: &str) -> Result<Outcome> {
        self.require_up()?;
        self.check_recipient(to)?;
        if blob.is_empty() {
            return Err(Error::Arg("pair answer blob is empty"));
        }
        let token = match &self.fallback_token {
            Some(token) => token.clone(),
            None => self
                .peer_token(to)
                .ok_or(Error::Arg("unknown peer"))?
                .to_string(),
        };
        let payload = pair_answer_payload(blob);
        let data = self.seal_data(to, &token, payload.to_json().as_bytes())?;
        self.checked_frame(encode_signal(to, &data))
    }

    /// 投递离线信封(内部加密,AAD 绑定收发双方)。
    /// 未连接/未知对端返回 Err 由上层重试(Dart pushMailbox
    /// 内部等 2s 重试一次,sans-IO 下重试归上层调度)。
    pub fn push_mailbox(&mut self, to: &str, envelope_bytes: &[u8]) -> Result<Outcome> {
        self.require_up()?;
        self.check_recipient(to)?;
        let token = self
            .peer_token(to)
            .ok_or(Error::Arg("unknown peer"))?
            .to_string();
        let data = self.seal_data(to, &token, envelope_bytes)?;
        self.checked_frame(encode_mailbox_push(to, &data))
    }

    /// 拉取离线信封(mail 事件逐封到达;未上线静默无操作)。
    pub fn fetch_mailbox(&mut self) -> Outcome {
        let mut out = Outcome::default();
        if self.is_connected() {
            out.frames.push(encode_mailbox_fetch());
        }
        out
    }

    /// 确认已成功应用这些信封:通知服务端删除邮箱中的对应封。
    /// 经当前连接发送(服务端按本设备邮箱删信,不绑定投递代次);
    /// 未上线时静默放弃,等重投后再 ack(与 Dart RendezvousMail.ack
    /// 一致)。ids 超单帧上限自动分帧。
    pub fn ack_mail(&mut self, ids: &[u64]) -> Outcome {
        let mut out = Outcome::default();
        if !self.is_connected() || ids.is_empty() {
            return out;
        }
        for chunk in ids.chunks(MAX_ACK_IDS_PER_FRAME) {
            out.frames.push(encode_mailbox_ack(chunk));
        }
        out
    }

    /// 注册移动推送令牌(FCM;服务端收到发给本设备的离线信封时
    /// 代发唤醒通知,只含唤醒信号不含内容)。
    /// token 须 ≤4096B 可见 ASCII(服务端同校验);未上线静默无操作。
    pub fn register_push_token(&mut self, token: &str, platform: &str) -> Result<Outcome> {
        if token.is_empty()
            || token.len() > MAX_PUSH_TOKEN_BYTES
            || !token.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            return Err(Error::Arg("invalid push token"));
        }
        if platform.is_empty() || platform.len() > 64 {
            return Err(Error::Arg("invalid push platform"));
        }
        let mut out = Outcome::default();
        if self.is_connected() {
            out.frames.push(encode_push_register(token, platform));
        }
        Ok(out)
    }
}

fn normalize_endpoint(endpoint: Option<String>) -> Result<Option<String>> {
    match endpoint {
        None => Ok(None),
        Some(ep) if ep.is_empty() => Ok(None),
        Some(ep) if valid_endpoint(&ep) => Ok(Some(ep)),
        Some(_) => Err(Error::Arg("invalid endpoint")),
    }
}

// ------------------------------------------------------------ 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::key_pem_encode;

    fn identity(device_id: &str, scalar_last: u8) -> Identity {
        let mut scalar = [0u8; 32];
        scalar[31] = scalar_last;
        Identity {
            device_id: device_id.to_string(),
            device_name: "test".to_string(),
            device_model: String::new(),
            cert_pem: "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n".to_string(),
            key_pem: key_pem_encode(&scalar).unwrap(),
            fingerprint: "a".repeat(64),
        }
    }

    fn client(device_id: &str, peers: Vec<(String, String)>) -> RendezvousClient {
        let mut c =
            RendezvousClient::new(identity(device_id, 1), RendezvousConfig::default()).unwrap();
        c.set_peers(peers);
        c
    }

    /// start → challenge → hello_ok,返回当前 generation。
    fn connect_up(c: &mut RendezvousClient, now: i64) -> u64 {
        let out = c.start(now);
        let generation = match out.actions.as_slice() {
            [Action::Connect { generation }] => *generation,
            other => panic!("expected Connect, got {other:?}"),
        };
        let out = c.handle_frame(
            generation,
            br#"{"type":"challenge","nonce":"0123456789abcdef0123456789abcdef"}"#,
            now,
            0,
        );
        assert_eq!(out.frames.len(), 1, "challenge must produce hello");
        let out = c.handle_frame(
            generation,
            br#"{"type":"hello_ok","serverTime":1735689600000}"#,
            now,
            0,
        );
        assert!(c.is_connected());
        // hello_ok 后立即 subscribe + mailbox_fetch +
        // ice_servers 预取(无缓存时)。
        assert_eq!(out.frames.len(), 3);
        assert_eq!(
            frame_json(&out.frames[2]).get("type").and_then(|v| v.as_str()),
            Some("ice_servers")
        );
        assert_eq!(
            out.events,
            vec![Event::Connected {
                server_time_ms: Some(1735689600000)
            }]
        );
        generation
    }

    fn frame_json(frame: &[u8]) -> Value {
        json::parse(std::str::from_utf8(frame).unwrap()).unwrap()
    }

    /// 把出站 signal/mailbox_push 帧改写成服务端转发形态。
    fn as_server_frame(frame: &[u8], from: &str, mail_id: Option<u64>) -> Vec<u8> {
        let v = frame_json(frame);
        let data = v.get("data").and_then(|d| d.as_str()).unwrap();
        match mail_id {
            Some(id) => format!(
                r#"{{"type":"mailbox","items":[{{"id":{id},"from":"{from}","data":"{data}"}}]}}"#
            )
            .into_bytes(),
            None => format!(r#"{{"type":"signal","from":"{from}","data":"{data}"}}"#).into_bytes(),
        }
    }

    // ---- 帧编解码金标(按 Dart jsonEncode / Go struct 键序构造) ----

    #[test]
    fn encode_frames_golden() {
        let fp = "a".repeat(64);
        assert_eq!(
            String::from_utf8(encode_hello(
                "dev-a",
                &fp,
                "CERT",
                "abcd",
                Some("1.2.3.4:47600")
            ))
            .unwrap(),
            format!(
                r#"{{"type":"hello","deviceId":"dev-a","fingerprint":"{fp}","cert":"CERT","sig":"abcd","endpoint":"1.2.3.4:47600"}}"#
            )
        );
        // endpoint 为空省略键(Dart 条件键)。
        assert_eq!(
            String::from_utf8(encode_hello("dev-a", &fp, "CERT", "abcd", None)).unwrap(),
            format!(
                r#"{{"type":"hello","deviceId":"dev-a","fingerprint":"{fp}","cert":"CERT","sig":"abcd"}}"#
            )
        );
        assert_eq!(
            String::from_utf8(encode_subscribe(&["dev-b".into(), "dev-c".into()])).unwrap(),
            r#"{"type":"subscribe","ids":["dev-b","dev-c"]}"#
        );
        assert_eq!(
            String::from_utf8(encode_signal("dev-b", "AA==")).unwrap(),
            r#"{"type":"signal","to":"dev-b","data":"AA=="}"#
        );
        assert_eq!(
            String::from_utf8(encode_mailbox_push("dev-b", "AA==")).unwrap(),
            r#"{"type":"mailbox_push","to":"dev-b","data":"AA=="}"#
        );
        assert_eq!(
            String::from_utf8(encode_mailbox_fetch()).unwrap(),
            r#"{"type":"mailbox_fetch"}"#
        );
        assert_eq!(
            String::from_utf8(encode_mailbox_ack(&[1, 2])).unwrap(),
            r#"{"type":"mailbox_ack","ids":[1,2]}"#
        );
        assert_eq!(
            String::from_utf8(encode_push_register("tok", "android")).unwrap(),
            r#"{"type":"push_register","token":"tok","platform":"android"}"#
        );
    }

    #[test]
    fn auth_digest_golden() {
        let fp = "a".repeat(64);
        assert_eq!(
            auth_material("dev-a", &fp, "0123456789abcdef0123456789abcdef"),
            format!("littlelaw-hello-v1|5:dev-a64:{fp}32:0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            hex_encode(&auth_digest(
                "dev-a",
                &fp,
                "0123456789abcdef0123456789abcdef"
            )),
            "79fc7af83cbbc0d1b1811476a679651f9fcc73bd5ac04847e60b16790069c168"
        );
        assert_eq!(aad("dev-a", "dev-b"), b"ll-rc-v1|dev-a|dev-b");
    }

    #[test]
    fn decode_frames_golden() {
        assert_eq!(
            decode_inbound_frame(br#"{"type":"challenge","nonce":"abc"}"#).unwrap(),
            InboundFrame::Challenge {
                nonce: "abc".into()
            }
        );
        assert_eq!(
            decode_inbound_frame(br#"{"type":"hello_ok","serverTime":42}"#).unwrap(),
            InboundFrame::HelloOk {
                server_time_ms: Some(42)
            }
        );
        // presence 新旧格式混排 + 畸形条目跳过。
        assert_eq!(
            decode_inbound_frame(
                br#"{"type":"presence","online":[{"id":"dev-b","endpoint":"1.2.3.4:9"},"dev-c",123,{"id":""}],"offline":["dev-d",""]}"#
            )
            .unwrap(),
            InboundFrame::Presence {
                online: vec![
                    PeerOnline {
                        id: "dev-b".into(),
                        endpoint: Some("1.2.3.4:9".into())
                    },
                    PeerOnline {
                        id: "dev-c".into(),
                        endpoint: None
                    },
                ],
                offline: vec!["dev-d".into()],
            }
        );
        assert_eq!(
            decode_inbound_frame(br#"{"type":"peer_online","id":"dev-b"}"#).unwrap(),
            InboundFrame::PeerOnline(PeerOnline {
                id: "dev-b".into(),
                endpoint: None
            })
        );
        assert_eq!(
            decode_inbound_frame(br#"{"type":"peer_offline","id":"dev-b"}"#).unwrap(),
            InboundFrame::PeerOffline("dev-b".into())
        );
        assert_eq!(
            decode_inbound_frame(br#"{"type":"signal","from":"dev-b","data":"AA=="}"#).unwrap(),
            InboundFrame::Signal {
                from: "dev-b".into(),
                data: "AA==".into()
            }
        );
        assert_eq!(
            decode_inbound_frame(
                br#"{"type":"mailbox","items":[{"id":7,"from":"dev-b","data":"AA=="},{"id":"x"}]}"#
            )
            .unwrap(),
            InboundFrame::Mailbox {
                items: vec![
                    MailboxItemRaw {
                        id: 7,
                        from: "dev-b".into(),
                        data: "AA==".into()
                    },
                    MailboxItemRaw {
                        id: 0,
                        from: String::new(),
                        data: String::new()
                    },
                ]
            }
        );
        assert_eq!(
            decode_inbound_frame(br#"{"type":"error","message":"peer offline"}"#).unwrap(),
            InboundFrame::Error {
                message: "peer offline".into()
            }
        );
        assert_eq!(
            decode_inbound_frame(br#"{"type":"future_thing"}"#).unwrap(),
            InboundFrame::Unknown {
                kind: "future_thing".into()
            }
        );
        // 畸形帧报错(状态机丢弃),字段类型不对只降级不报错。
        assert!(decode_inbound_frame(b"not json").is_err());
        assert!(decode_inbound_frame(b"[1,2]").is_err());
        assert_eq!(
            decode_inbound_frame(br#"{"type":"signal","from":1,"data":null}"#).unwrap(),
            InboundFrame::Signal {
                from: String::new(),
                data: String::new()
            }
        );
    }

    #[test]
    fn signal_payload_golden() {
        let cand = IceCandidate {
            candidate: "candidate:1 1 udp 1 1.2.3.4 9 typ host".into(),
            sdp_mid: "0".into(),
            sdp_mline_index: 0,
        };
        assert_eq!(
            offer_payload("v=0\r\n", &[]).to_json(),
            r#"{"kind":"offer","sdp":"v=0\r\n","candidates":[]}"#
        );
        assert_eq!(
            answer_payload("v=0", std::slice::from_ref(&cand)).to_json(),
            r#"{"kind":"answer","sdp":"v=0","candidates":[["candidate:1 1 udp 1 1.2.3.4 9 typ host","0",0]]}"#
        );
        assert_eq!(
            ice_payload(std::slice::from_ref(&cand)).to_json(),
            r#"{"kind":"ice","candidates":[["candidate:1 1 udp 1 1.2.3.4 9 typ host","0",0]]}"#
        );
        assert_eq!(
            pair_answer_payload("blob").to_json(),
            r#"{"kind":"pair_answer","blob":"blob"}"#
        );
        let parsed = json::parse(r#"{"kind":"ice","candidates":[["c","1",2],[]]}"#).unwrap();
        assert_eq!(SignalKind::of_payload(&parsed), SignalKind::Ice);
        assert_eq!(
            payload_candidates(&parsed),
            vec![
                IceCandidate {
                    candidate: "c".into(),
                    sdp_mid: "1".into(),
                    sdp_mline_index: 2
                },
                IceCandidate {
                    candidate: String::new(),
                    sdp_mid: String::new(),
                    sdp_mline_index: 0
                },
            ]
        );
    }

    // ---- 握手 ----

    #[test]
    fn handshake_hello_signature_verifies() {
        let mut c = client("dev-a", vec![("dev-b".into(), "tok".into())]);
        c.set_endpoint(Some("1.2.3.4:47600".into())).unwrap();
        let out = c.start(1_000);
        let generation = c.generation();
        assert_eq!(out.actions, vec![Action::Connect { generation }]);
        let out = c.handle_frame(
            generation,
            br#"{"type":"challenge","nonce":"0123456789abcdef0123456789abcdef"}"#,
            1_100,
            0,
        );
        assert_eq!(c.phase(), Phase::Authenticating);
        let hello = frame_json(&out.frames[0]);
        assert_eq!(hello.get("type").and_then(|v| v.as_str()), Some("hello"));
        assert_eq!(
            hello.get("deviceId").and_then(|v| v.as_str()),
            Some("dev-a")
        );
        assert_eq!(
            hello.get("endpoint").and_then(|v| v.as_str()),
            Some("1.2.3.4:47600")
        );
        // sig 为对 auth_digest 的 ECDSA r||s,公钥可验(服务端同验法)。
        let sig_hex = hello.get("sig").and_then(|v| v.as_str()).unwrap();
        assert_eq!(sig_hex.len(), 128);
        let sig: [u8; 64] = crate::util::hex_decode(sig_hex)
            .unwrap()
            .try_into()
            .unwrap();
        let mut scalar = [0u8; 32];
        scalar[31] = 1;
        let pub65 = llcrypto::p256_public_from_scalar(&scalar).unwrap();
        let digest = auth_digest("dev-a", &"a".repeat(64), "0123456789abcdef0123456789abcdef");
        assert_eq!(
            llcrypto::p256_verify_digest(&pub65, &digest, &sig),
            Ok(true)
        );
        // hello_ok 后 subscribe ids 为对端表顺序 + 立即拉邮箱。
        let out = c.handle_frame(
            generation,
            br#"{"type":"hello_ok","serverTime":5}"#,
            1_200,
            0,
        );
        assert_eq!(
            String::from_utf8(out.frames[0].clone()).unwrap(),
            r#"{"type":"subscribe","ids":["dev-b"]}"#
        );
        assert_eq!(
            String::from_utf8(out.frames[1].clone()).unwrap(),
            r#"{"type":"mailbox_fetch"}"#
        );
        assert_eq!(c.backoff_ms(), BACKOFF_INITIAL_MS);
    }

    #[test]
    fn handshake_timeout_and_reconnect() {
        let mut c = client("dev-a", vec![]);
        c.start(0);
        let generation = c.generation();
        assert_eq!(c.next_deadline_ms(), Some(15_000));
        assert!(c.tick(14_999, 0).is_empty());
        let out = c.tick(15_000, 500); // rand 500 → 延迟恰 1000ms
        assert_eq!(
            out.actions,
            vec![
                Action::Close { generation },
                Action::ScheduleReconnect {
                    after_ms: 1_000,
                    generation: generation + 1
                },
            ]
        );
        assert_eq!(c.phase(), Phase::Backoff);
        assert!(c.tick(15_999, 0).is_empty());
        let out = c.tick(16_000, 0);
        assert_eq!(
            out.actions,
            vec![Action::Connect {
                generation: generation + 2
            }]
        );
        assert_eq!(c.phase(), Phase::AwaitingChallenge);
    }

    // ---- 退避 ----

    #[test]
    fn backoff_sequence_and_jitter() {
        let mut seq = vec![BACKOFF_INITIAL_MS];
        for _ in 0..7 {
            seq.push(next_backoff_ms(*seq.last().unwrap()));
        }
        assert_eq!(
            seq,
            vec![1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]
        );
        // 抖动区间 [backoff/2, backoff+backoff/2]。
        assert_eq!(backoff_delay_ms(1_000, 0), 500);
        assert_eq!(backoff_delay_ms(1_000, 500), 1_000);
        assert_eq!(backoff_delay_ms(1_000, 1_000), 1_500);
        assert_eq!(backoff_delay_ms(30_000, u32::MAX), {
            let offset = (u32::MAX as u64) % 30_001;
            30_000 + offset - 15_000
        });

        // 状态机层面:连续失败延迟档位 1s→2s→4s(rand 取中点=原值)。
        let mut c = client("dev-a", vec![]);
        let mut now = 0i64;
        c.start(now);
        for expected in [1_000u64, 2_000, 4_000] {
            let generation = c.generation();
            let out = c.handle_closed(generation, now, (expected / 2) as u32);
            assert_eq!(
                out.actions,
                vec![Action::ScheduleReconnect {
                    after_ms: expected,
                    generation: generation + 1
                }]
            );
            now += expected as i64;
            let out = c.tick(now, 0);
            assert!(matches!(out.actions.as_slice(), [Action::Connect { .. }]));
        }
        // hello_ok 复位退避(tick 已发出 Connect,直接走握手)。
        let generation = c.generation();
        c.handle_frame(
            generation,
            br#"{"type":"challenge","nonce":"0123456789abcdef0123456789abcdef"}"#,
            now,
            0,
        );
        c.handle_frame(
            generation,
            br#"{"type":"hello_ok","serverTime":1735689600000}"#,
            now,
            0,
        );
        assert!(c.is_connected());
        let out = c.handle_closed(generation, now, 500);
        assert!(matches!(
            out.actions.as_slice(),
            [Action::ScheduleReconnect {
                after_ms: 1_000,
                ..
            }]
        ));
        assert!(out.events.contains(&Event::Disconnected));
    }

    // ---- generation 防竞态 ----

    #[test]
    fn stale_generation_frames_dropped() {
        let mut c = client("dev-a", vec![("dev-b".into(), "tok".into())]);
        let gen1 = connect_up(&mut c, 0);
        c.handle_frame(
            gen1,
            br#"{"type":"peer_online","id":"dev-b","endpoint":"1.2.3.4:9"}"#,
            10,
            0,
        );
        assert_eq!(c.online_peers().len(), 1);

        // 重启:旧连接 Close + 新连接 Connect,在线快照清空。
        let out = c.start(100);
        let gen2 = c.generation();
        assert_ne!(gen1, gen2);
        assert_eq!(
            out.actions,
            vec![
                Action::Close { generation: gen1 },
                Action::Connect { generation: gen2 },
            ]
        );
        assert!(out.events.contains(&Event::Disconnected));
        assert!(c.online_peers().is_empty());

        // 旧代次迟到帧/关闭事件全部忽略,不动新连接状态。
        for frame in [
            &br#"{"type":"hello_ok","serverTime":1}"#[..],
            &br#"{"type":"peer_online","id":"dev-b"}"#[..],
            &br#"{"type":"error","message":"late"}"#[..],
        ] {
            assert!(c.handle_frame(gen1, frame, 110, 0).is_empty());
        }
        assert!(c.handle_closed(gen1, 110, 0).is_empty());
        assert_eq!(c.phase(), Phase::AwaitingChallenge);
        assert!(!c.is_connected());

        // 新代次正常推进。
        let out = c.handle_frame(gen2, br#"{"type":"challenge","nonce":"abc"}"#, 120, 0);
        assert_eq!(out.frames.len(), 1);

        // stop 后任何代次帧都丢弃,且不再重连。
        let out = c.stop();
        assert_eq!(out.actions, vec![Action::Close { generation: gen2 }]);
        assert!(c
            .handle_frame(gen2, br#"{"type":"hello_ok"}"#, 130, 0)
            .is_empty());
        assert!(c.tick(1_000_000, 0).is_empty());
        assert_eq!(c.phase(), Phase::Stopped);
    }

    #[test]
    fn stale_reconnect_timer_cancelled_by_start() {
        let mut c = client("dev-a", vec![]);
        c.start(0);
        let gen1 = c.generation();
        c.handle_closed(gen1, 0, 500); // 1s 后重连
        assert_eq!(c.phase(), Phase::Backoff);
        // 退避期间手动 start:旧重连令牌失效,tick 不再二次建连。
        c.start(100);
        assert_eq!(c.phase(), Phase::AwaitingChallenge);
        let out = c.tick(1_000, 0);
        assert!(out.is_empty());
    }

    // ---- 信令 / 邮箱加解密往返 ----

    #[test]
    fn envelope_seal_open_roundtrip_and_direction() {
        let packed = seal_envelope("tok", "dev-a", "dev-b", b"envelope-bytes").unwrap();
        assert_eq!(packed.len(), 12 + 14 + 16);
        assert_eq!(
            open_envelope("tok", "dev-a", "dev-b", &packed).unwrap(),
            b"envelope-bytes"
        );
        // 方向反射 / 换收件人 / 换令牌都认证失败。
        assert!(open_envelope("tok", "dev-b", "dev-a", &packed).is_err());
        assert!(open_envelope("tok", "dev-a", "dev-c", &packed).is_err());
        assert!(open_envelope("other", "dev-a", "dev-b", &packed).is_err());
    }

    #[test]
    fn signal_offer_answer_ice_roundtrip() {
        let mut a = client("dev-a", vec![("dev-b".into(), "tok".into())]);
        let mut b = client("dev-b", vec![("dev-a".into(), "tok".into())]);
        connect_up(&mut a, 0);
        let gen_b = connect_up(&mut b, 0);

        let cand = IceCandidate {
            candidate: "candidate:x".into(),
            sdp_mid: "0".into(),
            sdp_mline_index: 0,
        };
        for (frame, kind) in [
            (
                a.send_offer("dev-b", "v=0 offer", &[]).unwrap(),
                SignalKind::Offer,
            ),
            (
                a.send_answer("dev-b", "v=0 answer", &[]).unwrap(),
                SignalKind::Answer,
            ),
            (
                a.send_ice("dev-b", std::slice::from_ref(&cand)).unwrap(),
                SignalKind::Ice,
            ),
        ] {
            let server_frame = as_server_frame(&frame.frames[0], "dev-a", None);
            let out = b.handle_frame(gen_b, &server_frame, 10, 0);
            match out.events.as_slice() {
                [Event::Signal { from, payload }] => {
                    assert_eq!(from, "dev-a");
                    assert_eq!(SignalKind::of_payload(payload), kind);
                }
                other => panic!("expected Signal event, got {other:?}"),
            }
        }
        // 反射信令(声称来自自己)丢弃。
        let frame = a.send_offer("dev-b", "v=0", &[]).unwrap();
        let reflected = as_server_frame(&frame.frames[0], "dev-b", None);
        assert!(b.handle_frame(gen_b, &reflected, 10, 0).is_empty());
    }

    #[test]
    fn pair_answer_via_fallback_token() {
        // 邀请方 a 尚未入账受邀方 b,只能靠邀请令牌解密。
        let mut a = client("dev-a", vec![]);
        a.set_fallback_token(Some("offer-tok".into()));
        let gen_a = connect_up(&mut a, 0);
        let mut b = client("dev-b", vec![]);
        b.set_fallback_token(Some("offer-tok".into()));
        connect_up(&mut b, 0);

        let frame = b.send_pair_answer("dev-a", "answer-blob").unwrap();
        let server_frame = as_server_frame(&frame.frames[0], "dev-b", None);
        let out = a.handle_frame(gen_a, &server_frame, 10, 0);
        assert_eq!(
            out.events,
            vec![Event::PairAnswer {
                from: "dev-b".into(),
                blob: "answer-blob".into()
            }]
        );
    }

    #[test]
    fn mailbox_roundtrip_deferred_ack() {
        let mut a = client("dev-a", vec![("dev-b".into(), "tok".into())]);
        let mut b = client("dev-b", vec![("dev-a".into(), "tok".into())]);
        connect_up(&mut a, 0);
        let gen_b = connect_up(&mut b, 0);

        let frame = a.push_mailbox("dev-b", b"sealed-envelope").unwrap();
        assert_eq!(
            frame_json(&frame.frames[0])
                .get("type")
                .and_then(|v| v.as_str()),
            Some("mailbox_push")
        );
        let server_frame = as_server_frame(&frame.frames[0], "dev-a", Some(7));
        let out = b.handle_frame(gen_b, &server_frame, 10, 0);
        // 解密成功只投递,不自动 ack(ack 后置)。
        assert!(out.frames.is_empty());
        assert_eq!(
            out.events,
            vec![Event::Mail {
                id: 7,
                from: "dev-a".into(),
                envelope_bytes: b"sealed-envelope".to_vec()
            }]
        );
        // 应用落库后 ack,帧逐字节如 Dart ackMailbox。
        let out = b.ack_mail(&[7]);
        assert_eq!(
            String::from_utf8(out.frames[0].clone()).unwrap(),
            r#"{"type":"mailbox_ack","ids":[7]}"#
        );
    }

    #[test]
    fn mailbox_poison_unknown_reflection() {
        let mut b = client("dev-b", vec![("dev-a".into(), "tok".into())]);
        let gen_b = connect_up(&mut b, 0);

        // 已知对端毒丸(令牌不对):ack 丢弃 + 报错。
        let packed = seal_envelope("wrong", "dev-a", "dev-b", b"x").unwrap();
        let frame = format!(
            r#"{{"type":"mailbox","items":[{{"id":1,"from":"dev-a","data":"{}"}}]}}"#,
            base64_encode(&packed)
        );
        let out = b.handle_frame(gen_b, frame.as_bytes(), 10, 0);
        assert_eq!(
            String::from_utf8(out.frames[0].clone()).unwrap(),
            r#"{"type":"mailbox_ack","ids":[1]}"#
        );
        assert_eq!(
            out.events,
            vec![Event::Error("邮箱消息解密失败(来自 dev-a)".into())]
        );

        // 未知对端:不 ack、不投递,保留待入账后重试。
        let packed = seal_envelope("tok", "dev-x", "dev-b", b"x").unwrap();
        let frame = format!(
            r#"{{"type":"mailbox","items":[{{"id":2,"from":"dev-x","data":"{}"}}]}}"#,
            base64_encode(&packed)
        );
        assert!(b.handle_frame(gen_b, frame.as_bytes(), 10, 0).is_empty());

        // 反射 + 畸形 base64:立即 ack 丢弃,合并一帧。
        let frame = br#"{"type":"mailbox","items":[{"id":3,"from":"dev-b","data":"AA=="},{"id":4,"from":"dev-a","data":"!!!"}]}"#;
        let out = b.handle_frame(gen_b, frame, 10, 0);
        assert_eq!(
            String::from_utf8(out.frames[0].clone()).unwrap(),
            r#"{"type":"mailbox_ack","ids":[3,4]}"#
        );
        assert!(out.events.is_empty());
    }

    // ---- presence / 轮询看门狗 ----

    #[test]
    fn presence_events_and_snapshot() {
        let mut c = client("dev-a", vec![("dev-b".into(), "tok".into())]);
        let generation = connect_up(&mut c, 0);
        let out = c.handle_frame(
            generation,
            br#"{"type":"presence","online":[{"id":"dev-b","endpoint":"1.2.3.4:9"}],"offline":["dev-c"]}"#,
            10,
            0,
        );
        assert_eq!(
            out.events,
            vec![
                Event::PeerOnline(PeerOnline {
                    id: "dev-b".into(),
                    endpoint: Some("1.2.3.4:9".into())
                }),
                Event::PeerOffline("dev-c".into()),
            ]
        );
        assert_eq!(c.online_peers().len(), 1);
        let out = c.handle_frame(
            generation,
            br#"{"type":"peer_offline","id":"dev-b"}"#,
            20,
            0,
        );
        assert_eq!(out.events, vec![Event::PeerOffline("dev-b".into())]);
        assert!(c.online_peers().is_empty());
        // 服务端 error 帧上报,不改变连接状态。
        let out = c.handle_frame(
            generation,
            br#"{"type":"error","message":"mailbox of dev-b is full (recipient must come online)"}"#,
            30,
            0,
        );
        assert_eq!(
            out.events,
            vec![Event::ServerError(
                "mailbox of dev-b is full (recipient must come online)".into()
            )]
        );
        assert!(c.is_connected());
    }

    #[test]
    fn mail_poll_and_stale_watchdog() {
        let mut c = client("dev-a", vec![]);
        let generation = connect_up(&mut c, 0);
        // 15s 轮询拉邮箱。
        assert!(c.tick(14_999, 0).is_empty());
        let out = c.tick(15_000, 0);
        assert_eq!(out.frames, vec![encode_mailbox_fetch()]);
        // 20s 收到帧刷新看门狗;30s/45s 轮询照常(距上帧 10s/25s)。
        c.handle_frame(
            generation,
            br#"{"type":"presence","online":[],"offline":[]}"#,
            20_000,
            0,
        );
        assert_eq!(c.tick(30_000, 0).frames, vec![encode_mailbox_fetch()]);
        assert_eq!(c.tick(45_000, 0).frames, vec![encode_mailbox_fetch()]);
        // 60s 轮询时距上帧 40s,未超 45s;75s 时 55s > 45s 判死。
        // 60s 另带 ice_servers 重试(hello 预取后无下发,
        // 最小请求间隔 60s 到期)。
        assert_eq!(
            c.tick(60_000, 0).frames,
            vec![encode_ice_servers_request(), encode_mailbox_fetch()]
        );
        let out = c.tick(75_000, 500);
        assert_eq!(
            out.actions,
            vec![
                Action::Close { generation },
                Action::ScheduleReconnect {
                    after_ms: 1_000,
                    generation: generation + 1
                },
            ]
        );
        assert!(out.events.contains(&Event::Disconnected));
        assert_eq!(c.phase(), Phase::Backoff);
    }

    // ---- 配额 / 校验 ----

    #[test]
    fn quota_and_validation() {
        let mut a = client("dev-a", vec![("dev-b".into(), "tok".into())]);
        // 未连接发送报错(Dart StateError 对应);fetch/subscribe 静默。
        assert!(a.send_offer("dev-b", "v=0", &[]).is_err());
        assert!(a.push_mailbox("dev-b", b"x").is_err());
        assert!(a.fetch_mailbox().is_empty());
        assert!(a.subscribe_peers().is_empty());
        assert!(a.ack_mail(&[1]).is_empty());

        connect_up(&mut a, 0);
        // 未知对端 / 非法收件人 / 超配额明文。
        assert!(a.send_offer("dev-x", "v=0", &[]).is_err());
        assert!(a.send_offer("bad id!", "v=0", &[]).is_err());
        let huge_sdp = "x".repeat(300_000);
        assert!(a.send_offer("dev-b", &huge_sdp, &[]).is_err());
        assert!(a.push_mailbox("dev-b", &vec![0u8; 300_000]).is_err());
        // 恰在配额内的邮箱信封可发(data base64 ≤256KiB)。
        assert!(a.push_mailbox("dev-b", &vec![0u8; 196_000]).is_ok());

        // subscribe 超 512 截断。
        let ids: Vec<String> = (0..600).map(|i| format!("dev-{i}")).collect();
        let out = a.subscribe_ids(&ids);
        let v = frame_json(&out.frames[0]);
        assert_eq!(v.get("ids").and_then(|x| x.as_array()).unwrap().len(), 512);

        // ack 分帧。
        let ack_ids: Vec<u64> = (1..=600).collect();
        assert_eq!(a.ack_mail(&ack_ids).frames.len(), 2);

        // push token 校验 + 正常帧。
        assert!(a.register_push_token("has space", "android").is_err());
        assert!(a.register_push_token("", "android").is_err());
        let out = a.register_push_token("fcm-token", "ios").unwrap();
        assert_eq!(
            String::from_utf8(out.frames[0].clone()).unwrap(),
            r#"{"type":"push_register","token":"fcm-token","platform":"ios"}"#
        );

        // 入站超长帧丢弃且不毒化连接;畸形 JSON 同理。
        let generation = a.generation();
        let oversize = vec![b' '; MAX_INBOUND_FRAME_BYTES + 1];
        let out = a.handle_frame(generation, &oversize, 10, 0);
        assert_eq!(out.events, vec![Event::FrameDropped("frame too large")]);
        let out = a.handle_frame(generation, b"{bad", 10, 0);
        assert_eq!(out.events, vec![Event::FrameDropped("malformed frame")]);
        assert!(a.is_connected());
    }

    #[test]
    fn identity_and_endpoint_validation() {
        assert!(valid_device_id("dev-a-1"));
        assert!(!valid_device_id(""));
        assert!(!valid_device_id("bad id"));
        assert!(!valid_device_id(&"x".repeat(65)));
        assert!(valid_fingerprint(&"0123456789abcdef".repeat(4)));
        assert!(!valid_fingerprint(&"A".repeat(64)));
        assert!(valid_endpoint("1.2.3.4:47600"));
        assert!(valid_endpoint("[::1]:47600"));
        assert!(!valid_endpoint("no-port"));
        assert!(!valid_endpoint(":47600"));
        assert!(!valid_endpoint("host:"));
        assert!(!valid_endpoint(&format!("{}:1", "h".repeat(260))));

        let mut bad = identity("bad id!", 1);
        assert!(RendezvousClient::new(bad.clone(), RendezvousConfig::default()).is_err());
        bad.device_id = "dev-a".into();
        bad.fingerprint = "xyz".into();
        assert!(RendezvousClient::new(bad, RendezvousConfig::default()).is_err());
        assert!(RendezvousClient::new(
            identity("dev-a", 1),
            RendezvousConfig {
                endpoint: Some("no-port".into()),
                ..RendezvousConfig::default()
            }
        )
        .is_err());
    }

    #[test]
    fn ice_servers_frame_cached_and_refreshed() {
        let mut c = client("dev-a", vec![]);
        let now = 1_700_000_000_000i64;
        let generation = connect_up(&mut c, now);
        assert!(c.ice_servers().is_none());
        assert!(c.ice_servers_needs_refresh(now));

        // 服务端下发 STUN+TURN 临时凭据:缓存 + 事件。
        let frame = format!(
            r#"{{"type":"ice_servers","iceServers":[{{"urls":["stun:turn.example.com:3478"]}},{{"urls":["turn:turn.example.com:3478?transport=udp","turns:turn.example.com:5349?transport=tcp"],"username":"1700003600:dev-a","credential":"abc123="}}],"ttl":3600,"expiresAt":1700003600}}"#
        );
        let out = c.handle_frame(generation, frame.as_bytes(), now, 0);
        let ice = c.ice_servers().expect("cached").clone();
        assert!(ice.has_turn());
        assert_eq!(ice.servers.len(), 2);
        assert_eq!(ice.received_at_ms, now);
        assert!(matches!(out.events.as_slice(), [Event::IceServers(_)]));
        assert!(!c.ice_servers_needs_refresh(now));

        // 剩余寿命进入最后 1/4(900s):需要刷新,tick 发请求帧
        // 且最小间隔内不重复发。
        let later = now + 2_800_000;
        assert!(c.ice_servers_needs_refresh(later));
        // 保活帧:避免 tick 半开看门狗(45s 无帧)判死连接。
        c.handle_frame(
            generation,
            br#"{"type":"presence","online":[],"offline":[]}"#,
            later,
            0,
        );
        let out = c.tick(later, 0);
        assert!(
            out.frames
                .iter()
                .any(|f| frame_json(f).get("type").and_then(|v| v.as_str())
                    == Some("ice_servers")),
            "tick must refresh expiring TURN credential"
        );
        let out = c.request_ice_servers(later + 1_000, false);
        assert!(out.frames.is_empty(), "min interval must throttle");
        let out = c.request_ice_servers(later + 1_000, true);
        assert_eq!(out.frames.len(), 1, "force bypasses throttle");

        // 过期后 remaining ≤0。
        assert!(ice.remaining_secs(now + 3_700_000) <= 0);
    }

    #[test]
    fn ice_servers_unconfigured_reason_and_sanitizing() {
        let mut c = client("dev-a", vec![]);
        let now = 1_700_000_000_000i64;
        let generation = connect_up(&mut c, now);
        // 未配置:空 + reason;重试期(10min)内不判刷新。
        let out = c.handle_frame(
            generation,
            br#"{"type":"ice_servers","iceServers":[],"ttl":0,"expiresAt":0,"reason":"turn not configured on server"}"#,
            now,
            0,
        );
        assert!(matches!(out.events.as_slice(), [Event::IceServers(_)]));
        let ice = c.ice_servers().unwrap();
        assert!(!ice.has_turn());
        assert_eq!(ice.reason.as_deref(), Some("turn not configured on server"));
        assert!(!c.ice_servers_needs_refresh(now + 60_000));
        assert!(c.ice_servers_needs_refresh(now + ICE_RETRY_NO_TURN_MS));

        // 畸形条目丢弃:非 stun/turn scheme、空 urls。
        let frame = decode_inbound_frame(
            br#"{"type":"ice_servers","iceServers":[{"urls":["https://evil.example"]},{"urls":[]},{"urls":["stun:ok.example:3478","javascript:alert(1)"]}],"ttl":60,"expiresAt":1700000060}"#,
        )
        .unwrap();
        match frame {
            InboundFrame::IceServers(ice) => {
                assert_eq!(ice.servers.len(), 1);
                assert_eq!(ice.servers[0].urls, vec!["stun:ok.example:3478"]);
            }
            other => panic!("expected IceServers, got {other:?}"),
        }
    }
}
