//! WebRTC 信令桥(sans-IO):通话信令 + 远程 DataChannel 建链信令 +
//! DataChannel 信封分帧。媒体与 PeerConnection 本体在平台层
//! (libwebrtc / 浏览器 RTCPeerConnection),本模块只做状态机:
//! 输入用户意图、平台回调(本地 SDP/候选/ICE 状态/DC 开关与消息)、
//! 对端信令(sync 信封里的 Call*、rendezvous signal),产出
//! [`Outcome`]:待发信令([`Outgoing`])、要平台执行的动作
//! ([`Action`])、要通知 UI/上层的事件([`Event`])。
//! 时钟由调用方注入(`now_ms`,Unix 毫秒),平台层须以不大于
//! [`TRICKLE_FLUSH_MS`] 的粒度(或按 [`WebRtcBridge::next_deadline_ms`]
//! 设定时器)调用 [`WebRtcBridge::tick`] 驱动超时与 trickle 补发。
//! 平台层须按产出顺序执行 Action;每个 PC 会话带 generation,
//! 迟到回调按 generation 丢弃(对应 Dart 的 identical(pc) 校验)。
//!
//! # 与 Dart 现版的语义对齐
//!
//! 通话(对 `app/lib/call.dart` CallManager,全局单通话):
//! - 状态 idle/outgoing/incoming/connecting/active/ended;信令走已认证
//!   sync 信封([`crate::proto::CallOffer`] 等,Envelope 字段 15..18),
//!   不进离线邮箱(mailbox_safe=false),对端不在线时 start_call 直接
//!   拒绝(Dart `engine.isOnline` 前置检查,此处由调用方传 peer_online);
//! - 响铃超时 45s(主/被叫同值)发 CallEnd{reason:"timeout"};
//!   accept/收到 answer 后 connecting 超时 30s(ICE 未 connected)
//!   发 CallEnd{reason:"connect-timeout"};onTrack 式 active 不取消
//!   connecting 超时,只有 ICE connected 取消;
//! - end reason 取值与 Dart 一致:reject/hangup/busy/glare/timeout/
//!   connect-timeout;忙线(与第三方通话、或同对方另一通新呼叫)
//!   回 CallEnd{busy};同 callId 重复 offer 静默忽略(不回 busy,
//!   否则反杀正在响铃/已接通的主叫);answer 只处理一次(防重复 SRD);
//! - glare(双方同时拨打对方):deviceId 字典序**小的一方是 offerer**
//!   ——保持 outgoing 并静默忽略对方 offer(不回 busy);大的一方
//!   放弃自己的 outgoing(发 CallEnd{glare} 作废自己那通,对方按
//!   callId 校验忽略之),转 incoming 接对方的 offer;
//! - 被叫响铃期/主叫 SRD 前到达的 ICE 候选缓冲(上限 64),SRD 后补投。
//!
//! 远程链路(对 `app/lib/webrtc_link.dart` WebRtcLinkManager 的
//! rendezvous 路径;OOB 邀请包路径属 pairing,不在本模块):
//! - presence 触发:deviceId 小的一方发 offer,大的一方等 offer;
//!   收到 offer 时若自己更小则忽略(防眩光,同上胜负规则);
//! - 信令明文为 rendezvous signal JSON:`{"kind":"offer"|"answer",
//!   "sdp":...,"candidates":[]}`、`{"kind":"ice","candidates":[[c,mid,idx]]}`
//!   (复用 [`crate::rendezvous`] 的 payload 构造与紧凑候选三元组);
//!   SDP 剥离内联候选行([`strip_inline_candidates`]),候选 trickle:
//!   offer/answer 秒发,本地候选每 250ms 批量补发 ice 帧,收集完成
//!   立即补发;ice 帧先于 offer/answer 到达的候选缓冲(上限 256/对端),
//!   SRD 后补投;answer 到达后在途记录保留到 LinkAuth 通过,
//!   其间 ice 帧仍路由到该 PC;
//! - offerer 应答超时 30s、answerer 建连超时 30s 释放会话
//!   (防在途记录永久残留阻塞后续重连);DataChannel 标签 "littlelaw"、
//!   ordered=true;
//! - LinkAuth 首帧校验:DC 打开即发我方 LinkAuth 信封
//!   (id="auth-<微秒>");对端首帧必须是 LinkAuth 且 deviceId 与
//!   入账对端一致、token 常量时间相等,否则关通道拒绝;鉴权超时 10s;
//!   LinkAuth 通过才是链路权威建立时刻([`Event::LinkEstablished`]),
//!   此后信封经 [`Event::EnvelopeReceived`] 交 sync 引擎、
//!   出站经 [`WebRtcBridge::send_link_envelope`]。
//!
//! # DataChannel 分帧(64KiB 上限)
//!
//! Dart 现版无通用分帧:靠 transfer 层把 FileData 数据帧压到 48KiB,
//! 使整信封小于 WebRTC DataChannel 常见的 64KiB 消息上限;超限信封
//! 在部分平台会被静默丢弃甚至关通道。本模块把上限收进桥层:
//! 信封 ≤ [`MAX_FRAME_BYTES`] 原样一帧发出(与 Dart 逐字节兼容,
//! Dart 对端可直接收);超限切成带 [`FRAGMENT_MAGIC`] 头的分片帧
//! (每帧 ≤64KiB),接收侧 [`Reassembler`] 支持乱序/重复/多消息交错
//! 重组。注意:分片帧是新线格式,Dart 现版对端解不出会丢弃该信封
//! ——与现状(超限整帧被平台丢弃)同为丢失,不劣化;Rust 对端之间
//! 则可传任意 ≤[`MAX_ENVELOPE_BYTES`] 的信封。发送侧可关分片
//! ([`WebRtcBridge::set_fragmentation`],关时超限信封整帧发出,
//! 复刻 Dart 行为)。
//!
//! # ICE 重启(Dart 现版没有,本模块新增)
//!
//! Dart 现版 ICE failed/closed 直接 teardown 靠 presence 重连。
//! 本模块在已建立链路/已接通(或 connecting)通话上做 ICE 重启:
//! disconnected 先给 [`ICE_DISCONNECTED_GRACE_MS`] 宽限自愈,
//! failed 或宽限到期由原 offerer 发 restart offer(链路:signal
//! payload 多带 `"restart":true`,旧 Dart 端忽略未知键、按普通
//! offer 应答,大体兼容;通话:同 callId 的新 CallOffer,Dart 端
//! 按重复 offer 忽略,故通话重启仅 Rust 对端之间有效),answerer
//! 等 restart offer,单次重启 [`ICE_RESTART_TIMEOUT_MS`] 未连通
//! 重试,累计 [`MAX_ICE_RESTARTS`] 次失败才 teardown 并上报。
//! 未建立(协商期)ICE failed 仍按 Dart 直接 teardown。

use std::collections::{HashMap, HashSet, VecDeque};

use crate::error::{Error, Result};
use crate::json::Value;
use crate::proto::{CallAnswer, CallCandidate, CallEnd, CallOffer, Envelope, LinkAuth, Payload};
use crate::rendezvous::{answer_payload, ice_payload, offer_payload, IceCandidate};

/// 通话响铃超时(主叫等 answer / 被叫未接听),Dart 同值 45s。
pub const CALL_RING_TIMEOUT_MS: i64 = 45_000;
/// 通话 connecting 超时(accept/answer 后 ICE 未连通),Dart 同值 30s。
pub const CALL_CONNECT_TIMEOUT_MS: i64 = 30_000;
/// 链路 offerer 等 answer 超时,Dart 同值 30s。
pub const LINK_OFFER_TIMEOUT_MS: i64 = 30_000;
/// 链路 answerer 等 DC 打开超时,Dart 同值 30s。
pub const LINK_ANSWER_TIMEOUT_MS: i64 = 30_000;
/// LinkAuth 鉴权超时(DC 打开起算),Dart 同值 10s。
pub const LINK_AUTH_TIMEOUT_MS: i64 = 10_000;
/// Trickle ICE 批量补发间隔,Dart 同值 250ms。
pub const TRICKLE_FLUSH_MS: i64 = 250;
/// 通话早到候选缓冲上限,Dart 同值 64。
pub const MAX_EARLY_CALL_CANDIDATES: usize = 64;
/// 链路早到候选缓冲上限(每对端),Dart 同值 256。
pub const MAX_EARLY_LINK_CANDIDATES: usize = 256;
/// DataChannel 标签与有序性,Dart 同值。
pub const DATA_CHANNEL_LABEL: &str = "littlelaw";
/// DataChannel 单帧上限:WebRTC 常见 64KiB 消息上限(Dart
/// transfer.envelopeChunkSize=48KiB 即为给整帧留余量守此上限)。
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
/// 单信封重组上限(防畸形/恶意分片撑爆内存;已配对对端才过得了
/// LinkAuth,此为纵深防御)。
pub const MAX_ENVELOPE_BYTES: usize = 16 * 1024 * 1024;
/// 同时重组的消息数上限(超限淘汰最旧未完成者)。
pub const MAX_CONCURRENT_ASSEMBLIES: usize = 8;
/// 未完成重组的存活上限,tick 到期丢弃。
pub const REASSEMBLY_TIMEOUT_MS: i64 = 30_000;
/// ICE disconnected 自愈宽限,到期未恢复才重启。
pub const ICE_DISCONNECTED_GRACE_MS: i64 = 5_000;
/// 单次 ICE 重启等待连通上限。
pub const ICE_RESTART_TIMEOUT_MS: i64 = 30_000;
/// ICE 重启累计尝试上限,超限 teardown。
pub const MAX_ICE_RESTARTS: u32 = 3;

/// 分片帧魔数。首字节 0x4C 在 protobuf 里是字段 9 wire-type 4
/// (end-group),合法 Envelope 编码不会以此开头;发送侧另有兜底:
/// 原样帧恰以魔数开头时强制分片,避免接收侧误判。
pub const FRAGMENT_MAGIC: &[u8; 4] = b"LLF1";
/// 分片头长:magic4 + msg_id u32 + index u16 + count u16 + total u32(LE)。
const FRAGMENT_HEADER_BYTES: usize = 16;
/// 单分片载荷上限。
const FRAGMENT_PAYLOAD_BYTES: usize = MAX_FRAME_BYTES - FRAGMENT_HEADER_BYTES;

// ------------------------------------------------------------ 基础类型

/// PC 会话用途:通话媒体 PC 与链路 DataChannel PC 是两个独立
/// PeerConnection(Dart 同构),动作/回调靠此区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Call,
    Link,
}

/// 本地描述种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Answer,
}

/// 平台上报的 ICE/连接状态(合并 RTCIceConnectionState 与
/// RTCPeerConnectionState 的相关取值)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IceState {
    New,
    Checking,
    Connected,
    Completed,
    Disconnected,
    Failed,
    Closed,
}

/// 通话状态,与 Dart CallState 一一对应(Ended 为瞬时事件态,
/// 发出后内部即回 Idle)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallState {
    Idle,
    Outgoing,
    Incoming,
    Connecting,
    Active,
    Ended,
}

/// 链路阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPhase {
    /// 我方已发/将发 offer,等 answer。
    Offering,
    /// 已收到 offer 并应答中,等 DC 打开。
    Answering,
    /// DC 已打开,LinkAuth 未通过。
    Authenticating,
    /// LinkAuth 通过,信封可收发(权威建立)。
    Established,
}

/// LinkAuth 首帧拒绝原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRejectReason {
    /// 首帧不是 LinkAuth 信封。
    NotLinkAuth,
    /// LinkAuth.deviceId 与入账对端不一致。
    DeviceMismatch,
    /// token 不一致(常量时间比较)。
    TokenMismatch,
    /// 首帧解码失败/是分片帧。
    Malformed,
}

/// 要平台层执行的动作(按产出顺序执行)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    CreatePeerConnection {
        peer_id: String,
        purpose: Purpose,
        generation: u64,
    },
    ClosePeerConnection {
        peer_id: String,
        purpose: Purpose,
        generation: u64,
    },
    /// 仅链路 offerer:建 ordered DataChannel(标签固定)。
    CreateDataChannel {
        peer_id: String,
        generation: u64,
        label: &'static str,
        ordered: bool,
    },
    CloseDataChannel {
        peer_id: String,
        generation: u64,
    },
    SetRemoteDescription {
        peer_id: String,
        purpose: Purpose,
        generation: u64,
        kind: SdpKind,
        sdp: String,
    },
    /// 平台 createOffer(ice_restart=true 时带 ICE 重启选项)后
    /// 经 local_*_offer_ready 回报 SDP。
    CreateOffer {
        peer_id: String,
        purpose: Purpose,
        generation: u64,
        ice_restart: bool,
    },
    /// 平台 createAnswer 后经 local_*_answer_ready 回报 SDP。
    CreateAnswer {
        peer_id: String,
        purpose: Purpose,
        generation: u64,
    },
    AddIceCandidate {
        peer_id: String,
        purpose: Purpose,
        generation: u64,
        candidate: IceCandidate,
    },
}

/// 待发信令(平台层负责实际投递)。
#[derive(Debug, Clone, PartialEq)]
pub enum Outgoing {
    /// 通话信令:经已认证 sync 通道直发(不进离线邮箱)。
    SyncEnvelope { peer_id: String, envelope: Envelope },
    /// 链路建链信令:经 rendezvous signal 发出(payload 为明文
    /// JSON 对象,加密由 rendezvous 客户端负责)。
    RendezvousSignal { peer_id: String, payload: Value },
    /// DataChannel 二进制帧(LinkAuth 首帧或分帧后的信封帧)。
    DataChannelFrame {
        peer_id: String,
        generation: u64,
        frame: Vec<u8>,
    },
}

/// 状态机事件(UI/上层)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// 通话状态变化(Dart CallStateChange;Ended 时 reason 为
    /// 结束原因:reject/hangup/busy/glare/timeout/connect-timeout/
    /// ice-failed/connection failed 等)。
    CallStateChanged {
        state: CallState,
        peer_id: Option<String>,
        video: bool,
        reason: Option<String>,
    },
    /// glare 消解(诊断事件,Dart 静默;kept_outgoing=true 为我方
    /// 更小保持主叫,false 为我方更大放弃转被叫)。
    CallGlare {
        peer_id: String,
        kept_outgoing: bool,
    },
    /// 通话 ICE 重启已发起/已收到对方重启 offer(attempt 从 1 起)。
    CallIceRestarting { peer_id: String, attempt: u32 },
    /// 链路 LinkAuth 通过,权威建立(Dart WebRtcLinkEvent connected)。
    LinkEstablished { peer_id: String },
    /// 链路拆除/协商失败(Dart WebRtcLinkEvent disconnected)。
    LinkDown { peer_id: String, reason: String },
    /// LinkAuth 首帧校验拒绝,通道已关。
    LinkAuthRejected {
        peer_id: String,
        reason: AuthRejectReason,
    },
    /// 链路 ICE 重启已发起/已收到对方重启 offer(attempt 从 1 起)。
    LinkIceRestarting { peer_id: String, attempt: u32 },
    /// 已鉴权链路收到完整信封字节,交 sync 引擎处理。
    EnvelopeReceived { peer_id: String, bytes: Vec<u8> },
    /// 畸形帧被丢弃(连接不受影响;Dart 静默,此处可观测)。
    FrameDropped {
        peer_id: String,
        reason: &'static str,
    },
}

/// 一次状态机推进的全部产出。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    pub outgoing: Vec<Outgoing>,
    pub actions: Vec<Action>,
    pub events: Vec<Event>,
}

impl Outcome {
    pub fn is_empty(&self) -> bool {
        self.outgoing.is_empty() && self.actions.is_empty() && self.events.is_empty()
    }

    pub(crate) fn extend(&mut self, other: Outcome) {
        self.outgoing.extend(other.outgoing);
        self.actions.extend(other.actions);
        self.events.extend(other.events);
    }
}

// ------------------------------------------------------------ 分帧

/// 常量时间相等(令牌比对,与 Dart Auth.constantTimeEquals 同口径:
/// 长度不等直接 false,等长逐字节异或累积)。
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// 剥离 SDP 内联候选行(候选另走 candidates/ice 帧携带),
/// 与 Dart `_stripInlineCandidates` 逐行同口径(CRLF 分行)。
pub fn strip_inline_candidates(sdp: &str) -> String {
    sdp.split("\r\n")
        .filter(|line| !line.starts_with("a=candidate") && !line.starts_with("a=end-of-candidates"))
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// 把信封字节切成 ≤[`MAX_FRAME_BYTES`] 的 DataChannel 帧:
/// 不超限且不以分片魔数开头时原样一帧(Dart 兼容);超限分片。
/// msg_id 由发送方每信封递增,供接收侧区分交错消息。
pub fn fragment_envelope(bytes: &[u8], msg_id: u32) -> Result<Vec<Vec<u8>>> {
    if bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(Error::Arg("envelope too large for data channel"));
    }
    if bytes.len() <= MAX_FRAME_BYTES && !bytes.starts_with(FRAGMENT_MAGIC) {
        return Ok(vec![bytes.to_vec()]);
    }
    let count = bytes.len().div_ceil(FRAGMENT_PAYLOAD_BYTES).max(1);
    if count > u16::MAX as usize {
        return Err(Error::Arg("envelope too large for data channel"));
    }
    let mut frames = Vec::with_capacity(count);
    for index in 0..count {
        let start = index * FRAGMENT_PAYLOAD_BYTES;
        let end = (start + FRAGMENT_PAYLOAD_BYTES).min(bytes.len());
        let mut frame = Vec::with_capacity(FRAGMENT_HEADER_BYTES + (end - start));
        frame.extend_from_slice(FRAGMENT_MAGIC);
        frame.extend_from_slice(&msg_id.to_le_bytes());
        frame.extend_from_slice(&(index as u16).to_le_bytes());
        frame.extend_from_slice(&(count as u16).to_le_bytes());
        frame.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        frame.extend_from_slice(&bytes[start..end]);
        frames.push(frame);
    }
    Ok(frames)
}

struct Assembly {
    count: u16,
    total: usize,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    started_ms: i64,
}

/// DataChannel 帧重组器(每条已鉴权链路一个)。原样帧直接透传
/// (含旧 Dart 端超限整帧,平台能送达就不拦);分片帧按
/// msg_id/index 重组,支持乱序、重复、交错。
#[derive(Default)]
pub struct Reassembler {
    assemblies: HashMap<u32, Assembly>,
    order: VecDeque<u32>,
    /// 最近完成的 msg_id(迟到重复片直接丢弃,不开僵尸重组)。
    completed: VecDeque<u32>,
}

impl Reassembler {
    pub fn new() -> Reassembler {
        Reassembler::default()
    }

    /// 喂一帧;凑齐完整信封返回 Some(bytes),分片未齐返回 None,
    /// 畸形分片返回 Err(调用方丢弃该帧,连接不受影响)。
    pub fn push(&mut self, frame: &[u8], now_ms: i64) -> Result<Option<Vec<u8>>> {
        if !frame.starts_with(FRAGMENT_MAGIC) {
            return Ok(Some(frame.to_vec()));
        }
        if frame.len() < FRAGMENT_HEADER_BYTES {
            return Err(Error::Format("fragment frame too short"));
        }
        let msg_id = u32::from_le_bytes(frame[4..8].try_into().unwrap());
        let index = u16::from_le_bytes(frame[8..10].try_into().unwrap());
        let count = u16::from_le_bytes(frame[10..12].try_into().unwrap());
        let total = u32::from_le_bytes(frame[12..16].try_into().unwrap()) as usize;
        let payload = &frame[FRAGMENT_HEADER_BYTES..];
        if count == 0 || index >= count {
            return Err(Error::Format("fragment index out of range"));
        }
        if total > MAX_ENVELOPE_BYTES {
            return Err(Error::Format("fragment total too large"));
        }
        // count 必须与 total 推导一致,每片长度必须与位置一致:
        // 防伪造头让重组缓冲与声明脱节。
        let expected_count = total.div_ceil(FRAGMENT_PAYLOAD_BYTES).max(1);
        if count as usize != expected_count {
            return Err(Error::Format("fragment count mismatch"));
        }
        let expected_len = if (index as usize) + 1 == count as usize {
            total - index as usize * FRAGMENT_PAYLOAD_BYTES
        } else {
            FRAGMENT_PAYLOAD_BYTES
        };
        if payload.len() != expected_len {
            return Err(Error::Format("fragment length mismatch"));
        }

        if self.completed.contains(&msg_id) {
            return Ok(None);
        }
        if !self.assemblies.contains_key(&msg_id) {
            while self.assemblies.len() >= MAX_CONCURRENT_ASSEMBLIES {
                match self.order.pop_front() {
                    Some(old) => {
                        self.assemblies.remove(&old);
                    }
                    None => break,
                }
            }
            self.assemblies.insert(
                msg_id,
                Assembly {
                    count,
                    total,
                    parts: vec![None; count as usize],
                    received: 0,
                    started_ms: now_ms,
                },
            );
            self.order.push_back(msg_id);
        }
        let asm = self.assemblies.get_mut(&msg_id).unwrap();
        if asm.count != count || asm.total != total {
            return Err(Error::Format("fragment header changed mid-message"));
        }
        if asm.parts[index as usize].is_none() {
            asm.parts[index as usize] = Some(payload.to_vec());
            asm.received += 1;
        }
        if asm.received < asm.count as usize {
            return Ok(None);
        }
        let asm = self.assemblies.remove(&msg_id).unwrap();
        self.order.retain(|id| *id != msg_id);
        self.completed.push_back(msg_id);
        while self.completed.len() > 32 {
            self.completed.pop_front();
        }
        let mut out = Vec::with_capacity(asm.total);
        for part in asm.parts {
            out.extend_from_slice(&part.unwrap());
        }
        debug_assert_eq!(out.len(), asm.total);
        Ok(Some(out))
    }

    /// 丢弃超龄未完成重组,返回丢弃数。
    pub fn expire(&mut self, now_ms: i64) -> usize {
        let stale: Vec<u32> = self
            .assemblies
            .iter()
            .filter(|(_, a)| now_ms - a.started_ms >= REASSEMBLY_TIMEOUT_MS)
            .map(|(id, _)| *id)
            .collect();
        for id in &stale {
            self.assemblies.remove(id);
        }
        if !stale.is_empty() {
            self.order.retain(|id| !stale.contains(id));
        }
        stale.len()
    }

    pub fn pending(&self) -> usize {
        self.assemblies.len()
    }
}

// ------------------------------------------------------------ 内部会话

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Offerer,
    Answerer,
}

struct CallSession {
    peer_id: String,
    call_id: String,
    video: bool,
    role: Role,
    phase: CallState,
    generation: u64,
    /// 被叫待接听的 offer SDP;主叫记录自己发出的 offer SDP。
    /// 空串 = 占位响铃信令(壳无 PC 时门面先发空 SDP 让对方
    /// 响铃),之后真实 SDP 可替换重发一次。
    local_offer_sdp: Option<String>,
    remote_offer_sdp: Option<String>,
    /// 我方已发 answer SDP(空串为占位接听信令,同上可替换)。
    local_answer_sdp: Option<String>,
    /// 对方 answer SDP(空串为占位,真实 SDP 到达时补 SRD)。
    remote_answer_sdp: Option<String>,
    remote_desc_set: bool,
    ice_connected: bool,
    /// answer 已处理(防重复 SRD;ICE 重启 answer 除外)。
    answered: bool,
    early_candidates: Vec<IceCandidate>,
    ring_deadline_ms: Option<i64>,
    connect_deadline_ms: Option<i64>,
    restarts: u32,
    /// 我方 restart offer 已发,等对方 answer。
    awaiting_restart_answer: bool,
    /// 我方 restart offer 尚未生成(等平台回报 SDP)。
    restart_offer_pending: bool,
    /// 被叫:等对方 restart offer / 已收到等平台生成 answer。
    awaiting_restart_offer: bool,
    restart_answer_pending: bool,
    restart_deadline_ms: Option<i64>,
    disconnected_deadline_ms: Option<i64>,
}

struct LinkSession {
    role: Role,
    phase: LinkPhase,
    generation: u64,
    /// 协商截止:offerer 等 answer+鉴权全程;answerer 到 DC 打开。
    negotiation_deadline_ms: Option<i64>,
    auth_deadline_ms: Option<i64>,
    local_desc_sent: bool,
    trickle: Vec<IceCandidate>,
    last_flush_ms: i64,
    gathering_complete: bool,
    remote_desc_set: bool,
    answer_received: bool,
    dc_open: bool,
    authed: bool,
    ice_connected: bool,
    restarts: u32,
    awaiting_restart_answer: bool,
    restart_offer_pending: bool,
    awaiting_restart_offer: bool,
    restart_answer_pending: bool,
    restart_deadline_ms: Option<i64>,
    disconnected_deadline_ms: Option<i64>,
    reassembler: Reassembler,
    next_msg_id: u32,
}

fn present_mask(fields: &[u64]) -> u64 {
    let mut m = 0u64;
    for f in fields {
        m |= 1u64 << f;
    }
    m
}

fn uuid_v4() -> Result<String> {
    let mut b = [0u8; 16];
    if !llcrypto::random_bytes(&mut b) {
        return Err(Error::Io("random source failed".into()));
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = crate::util::hex_encode(&b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

fn call_envelope(payload: Payload) -> Result<Envelope> {
    Ok(Envelope {
        id: uuid_v4()?,
        payload: Some(payload),
        present: present_mask(&[1]),
        unknown: Vec::new(),
    })
}

fn call_end_outgoing(peer_id: &str, call_id: &str, reason: &str) -> Result<Outgoing> {
    Ok(Outgoing::SyncEnvelope {
        peer_id: peer_id.to_string(),
        envelope: call_envelope(Payload::CallEnd(CallEnd {
            call_id: call_id.to_string(),
            reason: reason.to_string(),
            present: present_mask(&[1, 2]),
            unknown: Vec::new(),
        }))?,
    })
}

/// WebRTC 信令桥:单通话状态机 + 每对端一条远程链路状态机。
/// 对端表(peer_id → 配对 token)由上层从 store 同步进来,
/// 未知对端的信令一律忽略(Dart peerById==null 同口径)。
pub struct WebRtcBridge {
    my_device_id: String,
    peers: HashMap<String, String>,
    call: Option<CallSession>,
    links: HashMap<String, LinkSession>,
    /// 无会话时先到的链路 ICE 候选(每对端,上限 256)。
    early_link_ice: HashMap<String, Vec<IceCandidate>>,
    next_generation: u64,
    fragmentation: bool,
}

impl WebRtcBridge {
    pub fn new(my_device_id: impl Into<String>) -> WebRtcBridge {
        WebRtcBridge {
            my_device_id: my_device_id.into(),
            peers: HashMap::new(),
            call: None,
            links: HashMap::new(),
            early_link_ice: HashMap::new(),
            next_generation: 1,
            fragmentation: true,
        }
    }

    pub fn device_id(&self) -> &str {
        &self.my_device_id
    }

    /// 登记/更新已配对对端及其 token(LinkAuth 校验与信令路由依据)。
    pub fn set_peer(&mut self, peer_id: impl Into<String>, token: impl Into<String>) {
        self.peers.insert(peer_id.into(), token.into());
    }

    /// 取消配对:拆除该对端链路;若正与该对端通话一并结束。
    pub fn remove_peer(&mut self, peer_id: &str) -> Outcome {
        self.peers.remove(peer_id);
        self.early_link_ice.remove(peer_id);
        let mut out = self.teardown_link(peer_id, "unpaired");
        if self.call.as_ref().map(|c| c.peer_id.as_str()) == Some(peer_id) {
            out.extend(self.teardown_call("unpaired"));
        }
        out
    }

    /// 分片开关(默认开;关时超限信封整帧发出,复刻 Dart 现版)。
    pub fn set_fragmentation(&mut self, enabled: bool) {
        self.fragmentation = enabled;
    }

    pub fn call_state(&self) -> CallState {
        self.call
            .as_ref()
            .map(|c| c.phase)
            .unwrap_or(CallState::Idle)
    }

    pub fn link_phase(&self, peer_id: &str) -> Option<LinkPhase> {
        self.links.get(peer_id).map(|l| l.phase)
    }

    /// 链路是否已权威建立(LinkAuth 通过),Dart isLinked 同口径。
    pub fn is_linked(&self, peer_id: &str) -> bool {
        self.links
            .get(peer_id)
            .map(|l| l.phase == LinkPhase::Established)
            .unwrap_or(false)
    }

    fn alloc_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation += 1;
        g
    }

    /// glare 胜负:deviceId 字典序小的一方是 offerer。
    /// 相等(同设备两端)按 Dart compareTo<0 字面口径双方都非小。
    fn i_am_offerer(&self, peer_id: &str) -> bool {
        self.my_device_id.as_str() < peer_id
    }

    // -------------------------------------------------------- 通话:发起

    /// 发起通话。peer_online 为调用方核查的活链路状态(Dart:
    /// 无活链路 callOffer 会被丢弃不进邮箱,提前失败)。
    /// 产出 CreatePeerConnection+CreateOffer 动作;平台生成 offer
    /// SDP 后调 [`Self::local_call_offer_ready`] 才真正发信令并
    /// 起响铃计时(Dart 在媒体/PC 就绪后才发 offer)。
    pub fn start_call(
        &mut self,
        peer_id: &str,
        video: bool,
        call_id: &str,
        peer_online: bool,
    ) -> Result<Outcome> {
        if self.call.is_some() {
            return Err(Error::Arg("call already in progress"));
        }
        if !peer_online {
            return Err(Error::Arg("peer not online"));
        }
        if call_id.is_empty() {
            return Err(Error::Arg("empty call_id"));
        }
        let generation = self.alloc_generation();
        self.call = Some(CallSession {
            peer_id: peer_id.to_string(),
            call_id: call_id.to_string(),
            video,
            role: Role::Offerer,
            phase: CallState::Outgoing,
            generation,
            local_offer_sdp: None,
            remote_offer_sdp: None,
            local_answer_sdp: None,
            remote_answer_sdp: None,
            remote_desc_set: false,
            ice_connected: false,
            answered: false,
            early_candidates: Vec::new(),
            ring_deadline_ms: None,
            connect_deadline_ms: None,
            restarts: 0,
            awaiting_restart_answer: false,
            restart_offer_pending: false,
            awaiting_restart_offer: false,
            restart_answer_pending: false,
            restart_deadline_ms: None,
            disconnected_deadline_ms: None,
        });
        Ok(Outcome {
            outgoing: Vec::new(),
            actions: vec![
                Action::CreatePeerConnection {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Call,
                    generation,
                },
                Action::CreateOffer {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Call,
                    generation,
                    ice_restart: false,
                },
            ],
            events: vec![Event::CallStateChanged {
                state: CallState::Outgoing,
                peer_id: Some(peer_id.to_string()),
                video,
                reason: None,
            }],
        })
    }

    /// 平台回报本地通话 offer SDP(首呼或 ICE 重启):发 CallOffer
    /// 信令;首呼起响铃计时,重启起重启计时。
    pub fn local_call_offer_ready(
        &mut self,
        generation: u64,
        sdp: &str,
        now_ms: i64,
    ) -> Result<Outcome> {
        let Some(call) = self.call.as_mut() else {
            return Ok(Outcome::default());
        };
        if call.generation != generation || call.role != Role::Offerer {
            return Ok(Outcome::default());
        }
        let is_restart = call.restart_offer_pending;
        if !is_restart && call.phase != CallState::Outgoing {
            return Ok(Outcome::default());
        }
        // 已发真实 SDP 不重发;占位空 SDP 可被真实 SDP 替换
        // 重发一次(对方响铃期更新 remote offer)。
        let replacing_placeholder = matches!(&call.local_offer_sdp, Some(s) if s.is_empty())
            && !sdp.is_empty();
        if call.local_offer_sdp.is_some() && !is_restart && !replacing_placeholder {
            return Ok(Outcome::default());
        }
        call.local_offer_sdp = Some(sdp.to_string());
        if is_restart {
            call.restart_offer_pending = false;
            call.awaiting_restart_answer = true;
            call.restart_deadline_ms = Some(now_ms + ICE_RESTART_TIMEOUT_MS);
        } else if !replacing_placeholder {
            call.ring_deadline_ms = Some(now_ms + CALL_RING_TIMEOUT_MS);
        }
        let (peer_id, call_id, video) = (call.peer_id.clone(), call.call_id.clone(), call.video);
        Ok(Outcome {
            outgoing: vec![Outgoing::SyncEnvelope {
                peer_id,
                envelope: call_envelope(Payload::CallOffer(CallOffer {
                    call_id,
                    sdp: sdp.to_string(),
                    video,
                    present: present_mask(&[1, 2, 3]),
                    unknown: Vec::new(),
                }))?,
            }],
            actions: Vec::new(),
            events: Vec::new(),
        })
    }

    /// 接听来电:产出建 PC/SRD/补投早到候选/CreateAnswer 动作,
    /// 平台回报 answer SDP 后调 [`Self::local_call_answer_ready`]。
    pub fn accept_call(&mut self, now_ms: i64) -> Outcome {
        let Some(call) = self.call.as_mut() else {
            return Outcome::default();
        };
        if call.phase != CallState::Incoming {
            return Outcome::default();
        }
        call.phase = CallState::Connecting;
        call.ring_deadline_ms = None;
        call.connect_deadline_ms = Some(now_ms + CALL_CONNECT_TIMEOUT_MS);
        let (peer_id, generation, video) = (call.peer_id.clone(), call.generation, call.video);
        let sdp = call.remote_offer_sdp.clone().unwrap_or_default();
        // 占位空 SDP:只建 PC,不发 SRD/CreateAnswer(真实
        // offer 到达时补,见 on_call_offer);早到候选继续缓冲。
        call.remote_desc_set = !sdp.is_empty();
        let mut actions = vec![Action::CreatePeerConnection {
            peer_id: peer_id.clone(),
            purpose: Purpose::Call,
            generation,
        }];
        if !sdp.is_empty() {
            actions.push(Action::SetRemoteDescription {
                peer_id: peer_id.clone(),
                purpose: Purpose::Call,
                generation,
                kind: SdpKind::Offer,
                sdp,
            });
            for candidate in std::mem::take(&mut call.early_candidates) {
                actions.push(Action::AddIceCandidate {
                    peer_id: peer_id.clone(),
                    purpose: Purpose::Call,
                    generation,
                    candidate,
                });
            }
            actions.push(Action::CreateAnswer {
                peer_id: peer_id.clone(),
                purpose: Purpose::Call,
                generation,
            });
        }
        Outcome {
            outgoing: Vec::new(),
            actions,
            events: vec![Event::CallStateChanged {
                state: CallState::Connecting,
                peer_id: Some(peer_id),
                video,
                reason: None,
            }],
        }
    }

    /// 平台回报本地通话 answer SDP(接听或 ICE 重启应答):发
    /// CallAnswer{accepted:true}。
    pub fn local_call_answer_ready(&mut self, generation: u64, sdp: &str) -> Result<Outcome> {
        let Some(call) = self.call.as_mut() else {
            return Ok(Outcome::default());
        };
        if call.generation != generation || call.role != Role::Answerer {
            return Ok(Outcome::default());
        }
        if call.phase != CallState::Connecting && !call.restart_answer_pending {
            return Ok(Outcome::default());
        }
        // 已发真实 answer SDP 不重发;占位空 SDP 可替换重发。
        let replacing_placeholder = matches!(&call.local_answer_sdp, Some(s) if s.is_empty())
            && !sdp.is_empty();
        if call.local_answer_sdp.is_some()
            && !call.restart_answer_pending
            && !replacing_placeholder
        {
            return Ok(Outcome::default());
        }
        call.local_answer_sdp = Some(sdp.to_string());
        call.restart_answer_pending = false;
        let (peer_id, call_id) = (call.peer_id.clone(), call.call_id.clone());
        Ok(Outcome {
            outgoing: vec![Outgoing::SyncEnvelope {
                peer_id,
                envelope: call_envelope(Payload::CallAnswer(CallAnswer {
                    call_id,
                    sdp: sdp.to_string(),
                    accepted: true,
                    present: present_mask(&[1, 2, 3]),
                    unknown: Vec::new(),
                }))?,
            }],
            actions: Vec::new(),
            events: Vec::new(),
        })
    }

    /// 拒绝来电(Dart reject:发 CallEnd{reject})。
    pub fn reject_call(&mut self) -> Result<Outcome> {
        self.end_call("reject")
    }

    /// 挂断(Dart hangUp:发 CallEnd{hangup})。
    pub fn hang_up(&mut self) -> Result<Outcome> {
        self.end_call("hangup")
    }

    fn end_call(&mut self, reason: &str) -> Result<Outcome> {
        let Some(call) = self.call.as_ref() else {
            return Ok(Outcome::default());
        };
        let outgoing = vec![call_end_outgoing(&call.peer_id, &call.call_id, reason)?];
        let mut out = self.teardown_call(reason);
        out.outgoing.splice(0..0, outgoing);
        Ok(out)
    }

    /// 平台层失败(媒体打不开/建 PC 失败等):本地 teardown,
    /// 不发信令(Dart startCall/accept 异常路径同口径)。
    pub fn fail_call(&mut self, generation: u64, reason: &str) -> Outcome {
        match self.call.as_ref() {
            Some(c) if c.generation == generation => self.teardown_call(reason),
            _ => Outcome::default(),
        }
    }

    fn teardown_call(&mut self, reason: &str) -> Outcome {
        let Some(call) = self.call.take() else {
            return Outcome::default();
        };
        Outcome {
            outgoing: Vec::new(),
            actions: vec![Action::ClosePeerConnection {
                peer_id: call.peer_id.clone(),
                purpose: Purpose::Call,
                generation: call.generation,
            }],
            events: vec![Event::CallStateChanged {
                state: CallState::Ended,
                peer_id: Some(call.peer_id),
                video: call.video,
                reason: Some(reason.to_string()),
            }],
        }
    }

    /// 平台回报本地通话 ICE 候选:发 CallCandidate 信令
    /// (空候选丢弃,与 Dart onIceCandidate 同口径)。
    pub fn local_call_candidate(
        &mut self,
        generation: u64,
        candidate: IceCandidate,
    ) -> Result<Outcome> {
        let Some(call) = self.call.as_ref() else {
            return Ok(Outcome::default());
        };
        if call.generation != generation || candidate.candidate.is_empty() {
            return Ok(Outcome::default());
        }
        Ok(Outcome {
            outgoing: vec![Outgoing::SyncEnvelope {
                peer_id: call.peer_id.clone(),
                envelope: call_envelope(Payload::CallCandidate(CallCandidate {
                    call_id: call.call_id.clone(),
                    candidate: candidate.candidate,
                    sdp_mid: candidate.sdp_mid,
                    sdp_mline_index: candidate.sdp_mline_index as i32,
                    present: present_mask(&[1, 2, 3, 4]),
                    unknown: Vec::new(),
                }))?,
            }],
            actions: Vec::new(),
            events: Vec::new(),
        })
    }

    // -------------------------------------------------------- 通话:入向信令

    /// sync 引擎转交的对端信封:只处理 Call* 载荷,其余忽略。
    pub fn on_call_envelope(
        &mut self,
        peer_id: &str,
        envelope: &Envelope,
        now_ms: i64,
    ) -> Result<Outcome> {
        match &envelope.payload {
            Some(Payload::CallOffer(offer)) => self.on_call_offer(peer_id, offer, now_ms),
            Some(Payload::CallAnswer(answer)) => self.on_call_answer(peer_id, answer, now_ms),
            Some(Payload::CallCandidate(candidate)) => {
                Ok(self.on_call_candidate(peer_id, candidate))
            }
            Some(Payload::CallEnd(end)) => Ok(self.on_call_end(peer_id, end)),
            _ => Ok(Outcome::default()),
        }
    }

    fn adopt_incoming_call(&mut self, peer_id: &str, offer: &CallOffer, now_ms: i64) -> Outcome {
        let generation = self.alloc_generation();
        self.call = Some(CallSession {
            peer_id: peer_id.to_string(),
            call_id: offer.call_id.clone(),
            video: offer.video,
            role: Role::Answerer,
            phase: CallState::Incoming,
            generation,
            local_offer_sdp: None,
            remote_offer_sdp: Some(offer.sdp.clone()),
            local_answer_sdp: None,
            remote_answer_sdp: None,
            remote_desc_set: false,
            ice_connected: false,
            answered: false,
            early_candidates: Vec::new(),
            ring_deadline_ms: Some(now_ms + CALL_RING_TIMEOUT_MS),
            connect_deadline_ms: None,
            restarts: 0,
            awaiting_restart_answer: false,
            restart_offer_pending: false,
            awaiting_restart_offer: false,
            restart_answer_pending: false,
            restart_deadline_ms: None,
            disconnected_deadline_ms: None,
        });
        Outcome {
            outgoing: Vec::new(),
            actions: Vec::new(),
            events: vec![Event::CallStateChanged {
                state: CallState::Incoming,
                peer_id: Some(peer_id.to_string()),
                video: offer.video,
                reason: None,
            }],
        }
    }

    fn on_call_offer(&mut self, peer_id: &str, offer: &CallOffer, now_ms: i64) -> Result<Outcome> {
        if let Some(call) = self.call.as_mut() {
            if peer_id == call.peer_id && offer.call_id == call.call_id {
                // 响铃期 SDP 更新:占位空 SDP 先响铃、真实 SDP
                // 后到(或主叫重协商),更新待接听 offer,不
                // 重复响铃事件;接听时 SRD 用最新 SDP。
                if call.role == Role::Answerer
                    && call.phase == CallState::Incoming
                    && call.remote_offer_sdp.as_deref() != Some(offer.sdp.as_str())
                {
                    call.remote_offer_sdp = Some(offer.sdp.clone());
                    call.video = offer.video;
                    return Ok(Outcome::default());
                }
                // 已接听但此前只有占位空 SDP:真实 offer 到达
                // 补 SRD+早到候选+CreateAnswer(非 ICE 重启,
                // 不计重启次数)。
                if call.role == Role::Answerer
                    && call.phase == CallState::Connecting
                    && matches!(&call.remote_offer_sdp, Some(s) if s.is_empty())
                    && !offer.sdp.is_empty()
                {
                    call.remote_offer_sdp = Some(offer.sdp.clone());
                    call.remote_desc_set = true;
                    let generation = call.generation;
                    let mut actions = vec![Action::SetRemoteDescription {
                        peer_id: peer_id.to_string(),
                        purpose: Purpose::Call,
                        generation,
                        kind: SdpKind::Offer,
                        sdp: offer.sdp.clone(),
                    }];
                    for candidate in std::mem::take(&mut call.early_candidates) {
                        actions.push(Action::AddIceCandidate {
                            peer_id: peer_id.to_string(),
                            purpose: Purpose::Call,
                            generation,
                            candidate,
                        });
                    }
                    actions.push(Action::CreateAnswer {
                        peer_id: peer_id.to_string(),
                        purpose: Purpose::Call,
                        generation,
                    });
                    return Ok(Outcome {
                        outgoing: Vec::new(),
                        actions,
                        events: Vec::new(),
                    });
                }
                // 同通话的 offer:被叫侧且 SDP 已变且处于
                // connecting/active = 对方 ICE 重启 offer;
                // 其余为重复投递,静默忽略(Dart 同口径)。
                let is_restart = call.role == Role::Answerer
                    && matches!(call.phase, CallState::Connecting | CallState::Active)
                    && call.remote_offer_sdp.as_deref() != Some(offer.sdp.as_str());
                if !is_restart {
                    return Ok(Outcome::default());
                }
                call.remote_offer_sdp = Some(offer.sdp.clone());
                call.awaiting_restart_offer = false;
                call.restart_answer_pending = true;
                call.ice_connected = false;
                call.restart_deadline_ms = Some(now_ms + ICE_RESTART_TIMEOUT_MS);
                call.disconnected_deadline_ms = None;
                call.restarts += 1;
                let attempt = call.restarts;
                let generation = call.generation;
                return Ok(Outcome {
                    outgoing: Vec::new(),
                    actions: vec![
                        Action::SetRemoteDescription {
                            peer_id: peer_id.to_string(),
                            purpose: Purpose::Call,
                            generation,
                            kind: SdpKind::Offer,
                            sdp: offer.sdp.clone(),
                        },
                        Action::CreateAnswer {
                            peer_id: peer_id.to_string(),
                            purpose: Purpose::Call,
                            generation,
                        },
                    ],
                    events: vec![Event::CallIceRestarting {
                        peer_id: peer_id.to_string(),
                        attempt,
                    }],
                });
            }
            if call.phase == CallState::Outgoing && peer_id == call.peer_id {
                // glare:小的一方保持主叫静默忽略;大的一方放弃
                // 自己的 outgoing 转被叫(Dart _onOffer 同规则)。
                if self.i_am_offerer(peer_id) {
                    return Ok(Outcome {
                        outgoing: Vec::new(),
                        actions: Vec::new(),
                        events: vec![Event::CallGlare {
                            peer_id: peer_id.to_string(),
                            kept_outgoing: true,
                        }],
                    });
                }
                let abandoned = self.call.take().unwrap();
                let mut out = Outcome {
                    outgoing: vec![call_end_outgoing(peer_id, &abandoned.call_id, "glare")?],
                    actions: vec![Action::ClosePeerConnection {
                        peer_id: peer_id.to_string(),
                        purpose: Purpose::Call,
                        generation: abandoned.generation,
                    }],
                    events: vec![Event::CallGlare {
                        peer_id: peer_id.to_string(),
                        kept_outgoing: false,
                    }],
                };
                // 不发 Ended:通话页原地转来电界面(Dart 同口径)。
                out.extend(self.adopt_incoming_call(peer_id, offer, now_ms));
                return Ok(out);
            }
            // 忙线:与第三方通话中,或同一对方的另一通新呼叫。
            return Ok(Outcome {
                outgoing: vec![call_end_outgoing(peer_id, &offer.call_id, "busy")?],
                actions: Vec::new(),
                events: Vec::new(),
            });
        }
        Ok(self.adopt_incoming_call(peer_id, offer, now_ms))
    }

    fn on_call_answer(
        &mut self,
        peer_id: &str,
        answer: &CallAnswer,
        now_ms: i64,
    ) -> Result<Outcome> {
        let Some(call) = self.call.as_mut() else {
            return Ok(Outcome::default());
        };
        if peer_id != call.peer_id || answer.call_id != call.call_id {
            return Ok(Outcome::default());
        }
        // ICE 重启 answer:已接通/连接中且在等重启应答。
        if call.awaiting_restart_answer
            && matches!(call.phase, CallState::Connecting | CallState::Active)
        {
            if !answer.accepted {
                return Ok(self.teardown_call("reject"));
            }
            call.awaiting_restart_answer = false;
            let generation = call.generation;
            return Ok(Outcome {
                outgoing: Vec::new(),
                actions: vec![Action::SetRemoteDescription {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Call,
                    generation,
                    kind: SdpKind::Answer,
                    sdp: answer.sdp.clone(),
                }],
                events: Vec::new(),
            });
        }
        // 占位接听(空 SDP)后真实 answer SDP 到达:补 SRD
        // 动作,不重复状态事件。
        if call.phase == CallState::Connecting
            && call.answered
            && answer.accepted
            && matches!(&call.remote_answer_sdp, Some(s) if s.is_empty())
            && !answer.sdp.is_empty()
        {
            call.remote_answer_sdp = Some(answer.sdp.clone());
            call.remote_desc_set = true;
            let generation = call.generation;
            let early = std::mem::take(&mut call.early_candidates);
            let mut actions = vec![Action::SetRemoteDescription {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Call,
                generation,
                kind: SdpKind::Answer,
                sdp: answer.sdp.clone(),
            }];
            for candidate in early {
                actions.push(Action::AddIceCandidate {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Call,
                    generation,
                    candidate,
                });
            }
            return Ok(Outcome {
                outgoing: Vec::new(),
                actions,
                events: Vec::new(),
            });
        }
        if call.phase != CallState::Outgoing || call.answered {
            return Ok(Outcome::default());
        }
        call.answered = true;
        call.remote_answer_sdp = Some(answer.sdp.clone());
        call.ring_deadline_ms = None;
        if !answer.accepted {
            return Ok(self.teardown_call("reject"));
        }
        call.phase = CallState::Connecting;
        call.connect_deadline_ms = Some(now_ms + CALL_CONNECT_TIMEOUT_MS);
        // 占位空 SDP 不发 SRD(PC 会拒空描述),真实 SDP
        // 到达时在上方分支补 SRD+早到候选。
        call.remote_desc_set = !answer.sdp.is_empty();
        let (generation, video) = (call.generation, call.video);
        let mut actions = Vec::new();
        if !answer.sdp.is_empty() {
            actions.push(Action::SetRemoteDescription {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Call,
                generation,
                kind: SdpKind::Answer,
                sdp: answer.sdp.clone(),
            });
            for candidate in std::mem::take(&mut call.early_candidates) {
                actions.push(Action::AddIceCandidate {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Call,
                    generation,
                    candidate,
                });
            }
        }
        Ok(Outcome {
            outgoing: Vec::new(),
            actions,
            events: vec![Event::CallStateChanged {
                state: CallState::Connecting,
                peer_id: Some(peer_id.to_string()),
                video,
                reason: None,
            }],
        })
    }

    fn on_call_candidate(&mut self, peer_id: &str, candidate: &CallCandidate) -> Outcome {
        let Some(call) = self.call.as_mut() else {
            return Outcome::default();
        };
        if peer_id != call.peer_id || candidate.call_id != call.call_id {
            return Outcome::default();
        }
        let cand = IceCandidate {
            candidate: candidate.candidate.clone(),
            sdp_mid: candidate.sdp_mid.clone(),
            sdp_mline_index: candidate.sdp_mline_index as i64,
        };
        if !call.remote_desc_set {
            // 响铃期 PC 未建/SRD 未完成:缓冲等 SRD 后补投。
            if call.early_candidates.len() < MAX_EARLY_CALL_CANDIDATES {
                call.early_candidates.push(cand);
            }
            return Outcome::default();
        }
        Outcome {
            outgoing: Vec::new(),
            actions: vec![Action::AddIceCandidate {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Call,
                generation: call.generation,
                candidate: cand,
            }],
            events: Vec::new(),
        }
    }

    fn on_call_end(&mut self, peer_id: &str, end: &CallEnd) -> Outcome {
        match self.call.as_ref() {
            Some(c) if c.peer_id == peer_id && c.call_id == end.call_id => {
                self.teardown_call(&end.reason)
            }
            _ => Outcome::default(),
        }
    }

    /// 平台上报通话 PC 的 ICE/连接状态。
    pub fn on_call_ice_state(
        &mut self,
        generation: u64,
        state: IceState,
        now_ms: i64,
    ) -> Result<Outcome> {
        let Some(call) = self.call.as_mut() else {
            return Ok(Outcome::default());
        };
        if call.generation != generation {
            return Ok(Outcome::default());
        }
        match state {
            IceState::Connected | IceState::Completed => {
                call.ice_connected = true;
                call.connect_deadline_ms = None;
                call.restart_deadline_ms = None;
                call.disconnected_deadline_ms = None;
                call.awaiting_restart_offer = false;
                call.restarts = 0;
                if matches!(
                    call.phase,
                    CallState::Connecting | CallState::Outgoing | CallState::Incoming
                ) {
                    call.phase = CallState::Active;
                    call.ring_deadline_ms = None;
                    return Ok(Outcome {
                        outgoing: Vec::new(),
                        actions: Vec::new(),
                        events: vec![Event::CallStateChanged {
                            state: CallState::Active,
                            peer_id: Some(call.peer_id.clone()),
                            video: call.video,
                            reason: None,
                        }],
                    });
                }
                Ok(Outcome::default())
            }
            IceState::Disconnected => {
                if matches!(call.phase, CallState::Connecting | CallState::Active)
                    && call.disconnected_deadline_ms.is_none()
                {
                    call.disconnected_deadline_ms = Some(now_ms + ICE_DISCONNECTED_GRACE_MS);
                }
                Ok(Outcome::default())
            }
            IceState::Failed => self.begin_call_ice_restart(now_ms, "connection failed"),
            IceState::Closed => Ok(self.teardown_call("connection closed")),
            IceState::New | IceState::Checking => Ok(Outcome::default()),
        }
    }

    /// ICE 失败/宽限到期:可重启则重启,否则 teardown。
    fn begin_call_ice_restart(&mut self, now_ms: i64, fail_reason: &str) -> Result<Outcome> {
        let Some(call) = self.call.as_mut() else {
            return Ok(Outcome::default());
        };
        let restartable = matches!(call.phase, CallState::Connecting | CallState::Active)
            && call.restarts < MAX_ICE_RESTARTS
            && !call.restart_offer_pending
            && !call.awaiting_restart_answer;
        if !restartable {
            return Ok(self.teardown_call(fail_reason));
        }
        call.ice_connected = false;
        call.disconnected_deadline_ms = None;
        call.restarts += 1;
        let attempt = call.restarts;
        let (peer_id, generation) = (call.peer_id.clone(), call.generation);
        let mut actions = Vec::new();
        if call.role == Role::Offerer {
            call.restart_offer_pending = true;
            actions.push(Action::CreateOffer {
                peer_id: peer_id.clone(),
                purpose: Purpose::Call,
                generation,
                ice_restart: true,
            });
        } else {
            call.awaiting_restart_offer = true;
            call.restart_deadline_ms = Some(now_ms + ICE_RESTART_TIMEOUT_MS);
        }
        Ok(Outcome {
            outgoing: Vec::new(),
            actions,
            events: vec![Event::CallIceRestarting { peer_id, attempt }],
        })
    }

    // -------------------------------------------------------- 链路:发起

    /// presence:对端上线。already_connected 为调用方核查的既有
    /// 活链路(gRPC 直连等,Dart `engine.isOnline||isLinked` 前置);
    /// 已有本桥会话(协商中/已建立)或我方更大(等对方 offer)时
    /// 不动作;我方更小则发起 offer 协商。
    pub fn on_peer_online(
        &mut self,
        peer_id: &str,
        already_connected: bool,
        now_ms: i64,
    ) -> Outcome {
        if already_connected || !self.peers.contains_key(peer_id) {
            return Outcome::default();
        }
        if self.links.contains_key(peer_id) || !self.i_am_offerer(peer_id) {
            return Outcome::default();
        }
        self.start_link_offer(peer_id, now_ms)
    }

    /// rendezvous 重连兜底:对已配对、未连接且我方更小的对端
    /// 补一轮 offer(Dart `_retryOffersAfterReconnect`;2s 等待
    /// presence 快照落地由调用方计时)。
    pub fn retry_link_offers(
        &mut self,
        already_connected: &HashSet<String>,
        now_ms: i64,
    ) -> Outcome {
        let targets: Vec<String> = self
            .peers
            .keys()
            .filter(|id| {
                !already_connected.contains(*id)
                    && !self.links.contains_key(*id)
                    && self.i_am_offerer(id)
            })
            .cloned()
            .collect();
        let mut out = Outcome::default();
        for peer_id in targets {
            out.extend(self.start_link_offer(&peer_id, now_ms));
        }
        out
    }

    fn start_link_offer(&mut self, peer_id: &str, now_ms: i64) -> Outcome {
        let generation = self.alloc_generation();
        self.links.insert(
            peer_id.to_string(),
            LinkSession {
                role: Role::Offerer,
                phase: LinkPhase::Offering,
                generation,
                negotiation_deadline_ms: Some(now_ms + LINK_OFFER_TIMEOUT_MS),
                auth_deadline_ms: None,
                local_desc_sent: false,
                trickle: Vec::new(),
                last_flush_ms: now_ms,
                gathering_complete: false,
                remote_desc_set: false,
                answer_received: false,
                dc_open: false,
                authed: false,
                ice_connected: false,
                restarts: 0,
                awaiting_restart_answer: false,
                restart_offer_pending: false,
                awaiting_restart_offer: false,
                restart_answer_pending: false,
                restart_deadline_ms: None,
                disconnected_deadline_ms: None,
                reassembler: Reassembler::new(),
                next_msg_id: 1,
            },
        );
        Outcome {
            outgoing: Vec::new(),
            actions: vec![
                Action::CreatePeerConnection {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                },
                Action::CreateDataChannel {
                    peer_id: peer_id.to_string(),
                    generation,
                    label: DATA_CHANNEL_LABEL,
                    ordered: true,
                },
                Action::CreateOffer {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                    ice_restart: false,
                },
            ],
            events: Vec::new(),
        }
    }

    /// 主动断开某对端链路(Dart disconnect)。
    pub fn disconnect_link(&mut self, peer_id: &str) -> Outcome {
        self.teardown_link(peer_id, "local disconnect")
    }

    fn teardown_link(&mut self, peer_id: &str, reason: &str) -> Outcome {
        self.early_link_ice.remove(peer_id);
        let Some(link) = self.links.remove(peer_id) else {
            return Outcome::default();
        };
        Outcome {
            outgoing: Vec::new(),
            actions: vec![
                Action::CloseDataChannel {
                    peer_id: peer_id.to_string(),
                    generation: link.generation,
                },
                Action::ClosePeerConnection {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation: link.generation,
                },
            ],
            events: vec![Event::LinkDown {
                peer_id: peer_id.to_string(),
                reason: reason.to_string(),
            }],
        }
    }

    /// 平台层失败(建 PC/DC 失败等):拆除该链路会话。
    pub fn fail_link(&mut self, peer_id: &str, generation: u64, reason: &str) -> Outcome {
        match self.links.get(peer_id) {
            Some(l) if l.generation == generation => self.teardown_link(peer_id, reason),
            _ => Outcome::default(),
        }
    }

    // -------------------------------------------------------- 链路:本地 SDP/候选

    /// 平台回报本地链路 offer SDP(首呼或 ICE 重启):剥离内联
    /// 候选后经 rendezvous signal 发出(candidates 为空,候选走
    /// ice 帧 trickle,与 Dart 一致;重启多带 "restart":true)。
    pub fn local_link_offer_ready(
        &mut self,
        peer_id: &str,
        generation: u64,
        sdp: &str,
        now_ms: i64,
    ) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.generation != generation || link.role != Role::Offerer {
            return Outcome::default();
        }
        let is_restart = link.restart_offer_pending;
        if !is_restart && (link.phase != LinkPhase::Offering || link.local_desc_sent) {
            return Outcome::default();
        }
        link.local_desc_sent = true;
        link.last_flush_ms = now_ms;
        if is_restart {
            link.restart_offer_pending = false;
            link.awaiting_restart_answer = true;
            link.restart_deadline_ms = Some(now_ms + ICE_RESTART_TIMEOUT_MS);
        }
        let mut payload = offer_payload(&strip_inline_candidates(sdp), &[]);
        if is_restart {
            if let Value::Object(fields) = &mut payload {
                fields.push(("restart".into(), Value::Bool(true)));
            }
        }
        Outcome {
            outgoing: vec![Outgoing::RendezvousSignal {
                peer_id: peer_id.to_string(),
                payload,
            }],
            actions: Vec::new(),
            events: Vec::new(),
        }
    }

    /// 平台回报本地链路 answer SDP(应答或 ICE 重启应答)。
    pub fn local_link_answer_ready(
        &mut self,
        peer_id: &str,
        generation: u64,
        sdp: &str,
        now_ms: i64,
    ) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.generation != generation || link.role != Role::Answerer {
            return Outcome::default();
        }
        let is_restart = link.restart_answer_pending;
        if !is_restart && (link.phase != LinkPhase::Answering || link.local_desc_sent) {
            return Outcome::default();
        }
        link.local_desc_sent = true;
        link.last_flush_ms = now_ms;
        link.restart_answer_pending = false;
        let mut payload = answer_payload(&strip_inline_candidates(sdp), &[]);
        if is_restart {
            if let Value::Object(fields) = &mut payload {
                fields.push(("restart".into(), Value::Bool(true)));
            }
        }
        Outcome {
            outgoing: vec![Outgoing::RendezvousSignal {
                peer_id: peer_id.to_string(),
                payload,
            }],
            actions: Vec::new(),
            events: Vec::new(),
        }
    }

    /// 平台回报本地链路 ICE 候选:进 trickle 缓冲,由 tick 每
    /// 250ms 批量补发(本地描述发出后才补发,防 ice 帧先于
    /// offer/answer 到达对端被丢)。
    pub fn local_link_candidate(
        &mut self,
        peer_id: &str,
        generation: u64,
        candidate: IceCandidate,
    ) -> Outcome {
        if candidate.candidate.is_empty() {
            return Outcome::default();
        }
        if let Some(link) = self.links.get_mut(peer_id) {
            if link.generation == generation {
                link.trickle.push(candidate);
            }
        }
        Outcome::default()
    }

    /// 平台回报 ICE 收集完成:立即补发剩余候选并停 trickle 计时。
    pub fn on_link_gathering_complete(
        &mut self,
        peer_id: &str,
        generation: u64,
        now_ms: i64,
    ) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.generation != generation {
            return Outcome::default();
        }
        link.gathering_complete = true;
        self.flush_trickle(peer_id, now_ms)
    }

    fn flush_trickle(&mut self, peer_id: &str, now_ms: i64) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if !link.local_desc_sent || link.trickle.is_empty() {
            return Outcome::default();
        }
        let batch = std::mem::take(&mut link.trickle);
        link.last_flush_ms = now_ms;
        Outcome {
            outgoing: vec![Outgoing::RendezvousSignal {
                peer_id: peer_id.to_string(),
                payload: ice_payload(&batch),
            }],
            actions: Vec::new(),
            events: Vec::new(),
        }
    }

    // -------------------------------------------------------- 链路:入向信令

    /// rendezvous 转交的已解密信令明文(payload JSON 对象)。
    pub fn on_rendezvous_signal(
        &mut self,
        from_peer_id: &str,
        payload: &Value,
        now_ms: i64,
    ) -> Outcome {
        if !self.peers.contains_key(from_peer_id) {
            return Outcome::default();
        }
        let kind = payload.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let sdp = crate::rendezvous::payload_sdp(payload).to_string();
        let candidates = crate::rendezvous::payload_candidates(payload);
        let restart = matches!(payload.get("restart"), Some(Value::Bool(true)));
        match kind {
            "offer" => self.on_link_offer(from_peer_id, &sdp, candidates, restart, now_ms),
            "answer" => self.on_link_answer(from_peer_id, &sdp, candidates, restart),
            "ice" => self.on_link_ice(from_peer_id, candidates),
            _ => Outcome::default(),
        }
    }

    fn on_link_offer(
        &mut self,
        peer_id: &str,
        sdp: &str,
        candidates: Vec<IceCandidate>,
        restart: bool,
        now_ms: i64,
    ) -> Outcome {
        // glare:我更小应由我发 offer,对方 offer 忽略(Dart 同口径)。
        if self.i_am_offerer(peer_id) {
            return Outcome::default();
        }
        let mut out = Outcome::default();
        if let Some(link) = self.links.get_mut(peer_id) {
            if restart && link.phase == LinkPhase::Established {
                // ICE 重启 offer:DC 不断、不重跑 LinkAuth。
                link.awaiting_restart_offer = false;
                link.restart_answer_pending = true;
                link.ice_connected = false;
                link.restart_deadline_ms = Some(now_ms + ICE_RESTART_TIMEOUT_MS);
                link.disconnected_deadline_ms = None;
                link.restarts += 1;
                let attempt = link.restarts;
                let generation = link.generation;
                let mut actions = vec![Action::SetRemoteDescription {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                    kind: SdpKind::Offer,
                    sdp: sdp.to_string(),
                }];
                for candidate in candidates {
                    actions.push(Action::AddIceCandidate {
                        peer_id: peer_id.to_string(),
                        purpose: Purpose::Link,
                        generation,
                        candidate,
                    });
                }
                actions.push(Action::CreateAnswer {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                });
                out.actions = actions;
                out.events.push(Event::LinkIceRestarting {
                    peer_id: peer_id.to_string(),
                    attempt,
                });
                return out;
            }
            match link.phase {
                // 对端重发 offer(其应用重启/旧会话已死):替换旧
                // 会话重新应答,避免双方各执一会话僵死。Dart 是
                // 直接覆盖 answerer 记录;此处显式关旧 PC 并上报。
                LinkPhase::Answering | LinkPhase::Established => {
                    out.extend(self.teardown_link(peer_id, "replaced by new offer"));
                }
                // 协商将成/我方 offer 中:忽略重复 offer。
                LinkPhase::Offering | LinkPhase::Authenticating => {
                    return Outcome::default();
                }
            }
        }
        let generation = self.alloc_generation();
        self.links.insert(
            peer_id.to_string(),
            LinkSession {
                role: Role::Answerer,
                phase: LinkPhase::Answering,
                generation,
                negotiation_deadline_ms: Some(now_ms + LINK_ANSWER_TIMEOUT_MS),
                auth_deadline_ms: None,
                local_desc_sent: false,
                trickle: Vec::new(),
                last_flush_ms: now_ms,
                gathering_complete: false,
                remote_desc_set: true,
                answer_received: false,
                dc_open: false,
                authed: false,
                ice_connected: false,
                restarts: 0,
                awaiting_restart_answer: false,
                restart_offer_pending: false,
                awaiting_restart_offer: false,
                restart_answer_pending: false,
                restart_deadline_ms: None,
                disconnected_deadline_ms: None,
                reassembler: Reassembler::new(),
                next_msg_id: 1,
            },
        );
        let mut actions = vec![
            Action::CreatePeerConnection {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Link,
                generation,
            },
            Action::SetRemoteDescription {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Link,
                generation,
                kind: SdpKind::Offer,
                sdp: sdp.to_string(),
            },
        ];
        for candidate in candidates {
            actions.push(Action::AddIceCandidate {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Link,
                generation,
                candidate,
            });
        }
        // 早到候选补投(SRD 动作在前,平台顺序执行)。
        if let Some(early) = self.early_link_ice.remove(peer_id) {
            for candidate in early {
                actions.push(Action::AddIceCandidate {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                    candidate,
                });
            }
        }
        actions.push(Action::CreateAnswer {
            peer_id: peer_id.to_string(),
            purpose: Purpose::Link,
            generation,
        });
        out.actions.extend(actions);
        out
    }

    fn on_link_answer(
        &mut self,
        peer_id: &str,
        sdp: &str,
        candidates: Vec<IceCandidate>,
        restart: bool,
    ) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.role != Role::Offerer {
            return Outcome::default();
        }
        if restart || link.awaiting_restart_answer {
            if link.phase != LinkPhase::Established || !link.awaiting_restart_answer {
                return Outcome::default();
            }
            link.awaiting_restart_answer = false;
            let generation = link.generation;
            let mut actions = vec![Action::SetRemoteDescription {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Link,
                generation,
                kind: SdpKind::Answer,
                sdp: sdp.to_string(),
            }];
            for candidate in candidates {
                actions.push(Action::AddIceCandidate {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                    candidate,
                });
            }
            return Outcome {
                outgoing: Vec::new(),
                actions,
                events: Vec::new(),
            };
        }
        if link.answer_received {
            return Outcome::default();
        }
        link.answer_received = true;
        link.remote_desc_set = true;
        if link.phase == LinkPhase::Offering {
            link.phase = LinkPhase::Authenticating;
        }
        let generation = link.generation;
        let mut actions = vec![Action::SetRemoteDescription {
            peer_id: peer_id.to_string(),
            purpose: Purpose::Link,
            generation,
            kind: SdpKind::Answer,
            sdp: sdp.to_string(),
        }];
        for candidate in candidates {
            actions.push(Action::AddIceCandidate {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Link,
                generation,
                candidate,
            });
        }
        // offerer 侧早到候选:SRD(answer)后补投。
        if let Some(early) = self.early_link_ice.remove(peer_id) {
            for candidate in early {
                actions.push(Action::AddIceCandidate {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                    candidate,
                });
            }
        }
        Outcome {
            outgoing: Vec::new(),
            actions,
            events: Vec::new(),
        }
    }

    fn on_link_ice(&mut self, peer_id: &str, candidates: Vec<IceCandidate>) -> Outcome {
        // 候选落点按生命周期:在途会话(SRD 已完成)→ 直投;
        // 无会话/SRD 未完成 → 缓冲等 SRD(Dart 三级路由同口径)。
        let target = self
            .links
            .get(peer_id)
            .filter(|l| l.remote_desc_set)
            .map(|l| l.generation);
        match target {
            Some(generation) => Outcome {
                outgoing: Vec::new(),
                actions: candidates
                    .into_iter()
                    .map(|candidate| Action::AddIceCandidate {
                        peer_id: peer_id.to_string(),
                        purpose: Purpose::Link,
                        generation,
                        candidate,
                    })
                    .collect(),
                events: Vec::new(),
            },
            None => {
                let buf = self.early_link_ice.entry(peer_id.to_string()).or_default();
                for candidate in candidates {
                    if buf.len() < MAX_EARLY_LINK_CANDIDATES {
                        buf.push(candidate);
                    }
                }
                Outcome::default()
            }
        }
    }

    // -------------------------------------------------------- 链路:DataChannel

    /// 平台回报 DataChannel 打开(answerer 侧为对端创建的通道
    /// 到达并打开):发我方 LinkAuth 首帧,起鉴权计时。
    /// 注册回调前通道已打开的快速路径由平台立即调用本方法。
    pub fn on_data_channel_open(&mut self, peer_id: &str, generation: u64, now_ms: i64) -> Outcome {
        let Some(token) = self.peers.get(peer_id).cloned() else {
            return Outcome::default();
        };
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.generation != generation || link.dc_open {
            return Outcome::default();
        }
        link.dc_open = true;
        link.phase = LinkPhase::Authenticating;
        link.auth_deadline_ms = Some(now_ms + LINK_AUTH_TIMEOUT_MS);
        if link.role == Role::Answerer {
            // answerer 建连计时到 DC 打开为止(Dart 同口径);
            // offerer 的协商计时保留到 LinkAuth 通过。
            link.negotiation_deadline_ms = None;
        }
        let envelope = Envelope {
            id: format!("auth-{}", now_ms.saturating_mul(1000)),
            payload: Some(Payload::LinkAuth(LinkAuth {
                device_id: self.my_device_id.clone(),
                token,
                present: present_mask(&[1, 2]),
                unknown: Vec::new(),
            })),
            present: present_mask(&[1]),
            unknown: Vec::new(),
        };
        Outcome {
            outgoing: vec![Outgoing::DataChannelFrame {
                peer_id: peer_id.to_string(),
                generation,
                frame: envelope.encode(),
            }],
            actions: Vec::new(),
            events: Vec::new(),
        }
    }

    /// 平台回报 DataChannel 二进制消息:未鉴权时做 LinkAuth
    /// 首帧校验;已鉴权时分帧重组后交上层。
    pub fn on_data_channel_message(
        &mut self,
        peer_id: &str,
        generation: u64,
        frame: &[u8],
        now_ms: i64,
    ) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.generation != generation {
            return Outcome::default();
        }
        if !link.authed {
            return self.verify_link_auth(peer_id, frame);
        }
        match link.reassembler.push(frame, now_ms) {
            Ok(Some(bytes)) => Outcome {
                outgoing: Vec::new(),
                actions: Vec::new(),
                events: vec![Event::EnvelopeReceived {
                    peer_id: peer_id.to_string(),
                    bytes,
                }],
            },
            Ok(None) => Outcome::default(),
            Err(_) => Outcome {
                outgoing: Vec::new(),
                actions: Vec::new(),
                events: vec![Event::FrameDropped {
                    peer_id: peer_id.to_string(),
                    reason: "malformed fragment",
                }],
            },
        }
    }

    fn verify_link_auth(&mut self, peer_id: &str, frame: &[u8]) -> Outcome {
        let expected_token = self.peers.get(peer_id).cloned().unwrap_or_default();
        let reject = |bridge: &mut Self, reason: AuthRejectReason| {
            let mut out = bridge.teardown_link(peer_id, "link auth rejected");
            out.events.insert(
                0,
                Event::LinkAuthRejected {
                    peer_id: peer_id.to_string(),
                    reason,
                },
            );
            out
        };
        if frame.starts_with(FRAGMENT_MAGIC) {
            return reject(self, AuthRejectReason::Malformed);
        }
        let envelope = match Envelope::decode(frame) {
            Ok(env) => env,
            Err(_) => return reject(self, AuthRejectReason::Malformed),
        };
        let Some(Payload::LinkAuth(auth)) = envelope.payload else {
            return reject(self, AuthRejectReason::NotLinkAuth);
        };
        if auth.device_id != peer_id {
            return reject(self, AuthRejectReason::DeviceMismatch);
        }
        if !constant_time_eq(&auth.token, &expected_token) {
            return reject(self, AuthRejectReason::TokenMismatch);
        }
        let link = self.links.get_mut(peer_id).unwrap();
        link.authed = true;
        link.phase = LinkPhase::Established;
        link.negotiation_deadline_ms = None;
        link.auth_deadline_ms = None;
        let generation = link.generation;
        let mut out = Outcome {
            outgoing: Vec::new(),
            actions: Vec::new(),
            events: vec![Event::LinkEstablished {
                peer_id: peer_id.to_string(),
            }],
        };
        // 兜底补投仍在缓冲的候选(Dart _flushEarlyIce 同口径)。
        if let Some(early) = self.early_link_ice.remove(peer_id) {
            for candidate in early {
                out.actions.push(Action::AddIceCandidate {
                    peer_id: peer_id.to_string(),
                    purpose: Purpose::Link,
                    generation,
                    candidate,
                });
            }
        }
        out
    }

    /// 平台回报 DataChannel 关闭/关闭中:拆除链路(Dart teardown)。
    pub fn on_data_channel_closed(&mut self, peer_id: &str, generation: u64) -> Outcome {
        match self.links.get(peer_id) {
            Some(l) if l.generation == generation => {
                self.teardown_link(peer_id, "data channel closed")
            }
            _ => Outcome::default(),
        }
    }

    /// 经已建立链路发送信封字节(自动分帧,每帧 ≤64KiB)。
    /// 未建立返回 Err(平台应改走 gRPC/邮箱等其他通道)。
    pub fn send_link_envelope(&mut self, peer_id: &str, bytes: &[u8]) -> Result<Outcome> {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Err(Error::Arg("link not established"));
        };
        if link.phase != LinkPhase::Established {
            return Err(Error::Arg("link not established"));
        }
        let generation = link.generation;
        let frames = if self.fragmentation {
            let msg_id = link.next_msg_id;
            link.next_msg_id = link.next_msg_id.wrapping_add(1);
            fragment_envelope(bytes, msg_id)?
        } else {
            if bytes.len() > MAX_ENVELOPE_BYTES {
                return Err(Error::Arg("envelope too large for data channel"));
            }
            vec![bytes.to_vec()]
        };
        Ok(Outcome {
            outgoing: frames
                .into_iter()
                .map(|frame| Outgoing::DataChannelFrame {
                    peer_id: peer_id.to_string(),
                    generation,
                    frame,
                })
                .collect(),
            actions: Vec::new(),
            events: Vec::new(),
        })
    }

    /// 平台回报链路 PC 的 ICE/连接状态。
    pub fn on_link_ice_state(
        &mut self,
        peer_id: &str,
        generation: u64,
        state: IceState,
        now_ms: i64,
    ) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.generation != generation {
            return Outcome::default();
        }
        match state {
            IceState::Connected | IceState::Completed => {
                link.ice_connected = true;
                link.restart_deadline_ms = None;
                link.disconnected_deadline_ms = None;
                link.awaiting_restart_offer = false;
                link.restarts = 0;
                Outcome::default()
            }
            IceState::Disconnected => {
                if link.phase == LinkPhase::Established && link.disconnected_deadline_ms.is_none() {
                    link.disconnected_deadline_ms = Some(now_ms + ICE_DISCONNECTED_GRACE_MS);
                }
                Outcome::default()
            }
            IceState::Failed => {
                if link.phase == LinkPhase::Established {
                    self.begin_link_ice_restart(peer_id, now_ms)
                } else {
                    // 协商期失败按 Dart 直接拆除,靠 presence 重连。
                    self.teardown_link(peer_id, "connection failed")
                }
            }
            IceState::Closed => self.teardown_link(peer_id, "connection closed"),
            IceState::New | IceState::Checking => Outcome::default(),
        }
    }

    fn begin_link_ice_restart(&mut self, peer_id: &str, now_ms: i64) -> Outcome {
        let Some(link) = self.links.get_mut(peer_id) else {
            return Outcome::default();
        };
        if link.restarts >= MAX_ICE_RESTARTS
            || link.restart_offer_pending
            || link.awaiting_restart_answer
        {
            if link.restarts >= MAX_ICE_RESTARTS {
                return self.teardown_link(peer_id, "ice restart exhausted");
            }
            return Outcome::default();
        }
        link.ice_connected = false;
        link.disconnected_deadline_ms = None;
        link.restarts += 1;
        let attempt = link.restarts;
        let generation = link.generation;
        let mut actions = Vec::new();
        if link.role == Role::Offerer {
            link.restart_offer_pending = true;
            // 重启后候选重新收集,trickle 重新武装。
            link.gathering_complete = false;
            link.trickle.clear();
            actions.push(Action::CreateOffer {
                peer_id: peer_id.to_string(),
                purpose: Purpose::Link,
                generation,
                ice_restart: true,
            });
        } else {
            link.awaiting_restart_offer = true;
            link.restart_deadline_ms = Some(now_ms + ICE_RESTART_TIMEOUT_MS);
        }
        Outcome {
            outgoing: Vec::new(),
            actions,
            events: vec![Event::LinkIceRestarting {
                peer_id: peer_id.to_string(),
                attempt,
            }],
        }
    }

    // -------------------------------------------------------- tick

    /// 驱动全部超时与 trickle 补发。平台层周期调用(粒度
    /// ≤[`TRICKLE_FLUSH_MS`])或按 [`Self::next_deadline_ms`] 设
    /// 定时器后调用。
    pub fn tick(&mut self, now_ms: i64) -> Result<Outcome> {
        let mut out = Outcome::default();
        out.extend(self.tick_call(now_ms)?);
        let peer_ids: Vec<String> = self.links.keys().cloned().collect();
        for peer_id in peer_ids {
            out.extend(self.tick_link(&peer_id, now_ms));
        }
        Ok(out)
    }

    fn tick_call(&mut self, now_ms: i64) -> Result<Outcome> {
        enum Due {
            None,
            RingTimeout,
            ConnectTimeout,
            DisconnectedGrace,
            RestartTimeout,
        }
        let due = match self.call.as_ref() {
            None => Due::None,
            Some(c) => {
                if matches!(c.phase, CallState::Outgoing | CallState::Incoming)
                    && c.ring_deadline_ms.map(|d| now_ms >= d).unwrap_or(false)
                {
                    Due::RingTimeout
                } else if matches!(c.phase, CallState::Connecting | CallState::Active)
                    && !c.ice_connected
                    && c.connect_deadline_ms.map(|d| now_ms >= d).unwrap_or(false)
                {
                    Due::ConnectTimeout
                } else if c.restart_deadline_ms.map(|d| now_ms >= d).unwrap_or(false)
                    && (c.awaiting_restart_answer || c.awaiting_restart_offer)
                {
                    Due::RestartTimeout
                } else if c
                    .disconnected_deadline_ms
                    .map(|d| now_ms >= d)
                    .unwrap_or(false)
                {
                    Due::DisconnectedGrace
                } else {
                    Due::None
                }
            }
        };
        match due {
            Due::None => Ok(Outcome::default()),
            Due::RingTimeout => self.end_call("timeout"),
            Due::ConnectTimeout => self.end_call("connect-timeout"),
            Due::DisconnectedGrace => {
                if let Some(c) = self.call.as_mut() {
                    c.disconnected_deadline_ms = None;
                }
                self.begin_call_ice_restart(now_ms, "connection failed")
            }
            Due::RestartTimeout => {
                let exhausted = self
                    .call
                    .as_ref()
                    .map(|c| c.restarts >= MAX_ICE_RESTARTS)
                    .unwrap_or(true);
                if exhausted {
                    self.end_call("ice-failed")
                } else {
                    if let Some(c) = self.call.as_mut() {
                        c.awaiting_restart_answer = false;
                        c.awaiting_restart_offer = false;
                        c.restart_deadline_ms = None;
                    }
                    self.begin_call_ice_restart(now_ms, "ice-failed")
                }
            }
        }
    }

    fn tick_link(&mut self, peer_id: &str, now_ms: i64) -> Outcome {
        enum Due {
            None,
            NegotiationTimeout,
            AuthTimeout,
            DisconnectedGrace,
            RestartTimeout,
        }
        let due = match self.links.get(peer_id) {
            None => return Outcome::default(),
            Some(l) => {
                if l.negotiation_deadline_ms
                    .map(|d| now_ms >= d)
                    .unwrap_or(false)
                {
                    Due::NegotiationTimeout
                } else if l.auth_deadline_ms.map(|d| now_ms >= d).unwrap_or(false) {
                    Due::AuthTimeout
                } else if l.restart_deadline_ms.map(|d| now_ms >= d).unwrap_or(false)
                    && (l.awaiting_restart_answer || l.awaiting_restart_offer)
                {
                    Due::RestartTimeout
                } else if l
                    .disconnected_deadline_ms
                    .map(|d| now_ms >= d)
                    .unwrap_or(false)
                {
                    Due::DisconnectedGrace
                } else {
                    Due::None
                }
            }
        };
        match due {
            Due::NegotiationTimeout => {
                let reason = match self.links.get(peer_id).map(|l| l.role) {
                    Some(Role::Offerer) => "offer timeout",
                    _ => "answer timeout",
                };
                self.teardown_link(peer_id, reason)
            }
            Due::AuthTimeout => self.teardown_link(peer_id, "link auth timeout"),
            Due::DisconnectedGrace => {
                if let Some(l) = self.links.get_mut(peer_id) {
                    l.disconnected_deadline_ms = None;
                }
                self.begin_link_ice_restart(peer_id, now_ms)
            }
            Due::RestartTimeout => {
                let exhausted = self
                    .links
                    .get(peer_id)
                    .map(|l| l.restarts >= MAX_ICE_RESTARTS)
                    .unwrap_or(true);
                if exhausted {
                    self.teardown_link(peer_id, "ice restart exhausted")
                } else {
                    if let Some(l) = self.links.get_mut(peer_id) {
                        l.awaiting_restart_answer = false;
                        l.awaiting_restart_offer = false;
                        l.restart_deadline_ms = None;
                    }
                    self.begin_link_ice_restart(peer_id, now_ms)
                }
            }
            Due::None => {
                let mut out = Outcome::default();
                let flush_due = self
                    .links
                    .get(peer_id)
                    .map(|l| {
                        l.local_desc_sent
                            && !l.trickle.is_empty()
                            && (l.gathering_complete
                                || now_ms - l.last_flush_ms >= TRICKLE_FLUSH_MS)
                    })
                    .unwrap_or(false);
                if flush_due {
                    out.extend(self.flush_trickle(peer_id, now_ms));
                }
                if let Some(l) = self.links.get_mut(peer_id) {
                    l.reassembler.expire(now_ms);
                }
                out
            }
        }
    }

    /// 下一个需要 tick 的时刻(全部截止与 trickle 补发时刻的
    /// 最小值);None 表示无待办,平台可停定时器。
    pub fn next_deadline_ms(&self) -> Option<i64> {
        let mut best: Option<i64> = None;
        let mut consider = |d: Option<i64>| {
            if let Some(d) = d {
                best = Some(best.map(|b| b.min(d)).unwrap_or(d));
            }
        };
        if let Some(c) = self.call.as_ref() {
            consider(c.ring_deadline_ms);
            consider(c.connect_deadline_ms);
            consider(c.restart_deadline_ms);
            consider(c.disconnected_deadline_ms);
        }
        for l in self.links.values() {
            consider(l.negotiation_deadline_ms);
            consider(l.auth_deadline_ms);
            consider(l.restart_deadline_ms);
            consider(l.disconnected_deadline_ms);
            if l.local_desc_sent && !l.trickle.is_empty() {
                consider(Some(if l.gathering_complete {
                    l.last_flush_ms
                } else {
                    l.last_flush_ms + TRICKLE_FLUSH_MS
                }));
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc_generation(out: &Outcome, purpose: Purpose) -> u64 {
        out.actions
            .iter()
            .find_map(|a| match a {
                Action::CreatePeerConnection {
                    purpose: p,
                    generation,
                    ..
                } if *p == purpose => Some(*generation),
                _ => None,
            })
            .expect("CreatePeerConnection action")
    }

    fn sync_envelope(out: &Outcome) -> Envelope {
        out.outgoing
            .iter()
            .find_map(|o| match o {
                Outgoing::SyncEnvelope { envelope, .. } => Some(envelope.clone()),
                _ => None,
            })
            .expect("SyncEnvelope outgoing")
    }

    fn signal_payload(out: &Outcome) -> Value {
        out.outgoing
            .iter()
            .find_map(|o| match o {
                Outgoing::RendezvousSignal { payload, .. } => Some(payload.clone()),
                _ => None,
            })
            .expect("RendezvousSignal outgoing")
    }

    fn dc_frames(out: &Outcome) -> Vec<Vec<u8>> {
        out.outgoing
            .iter()
            .filter_map(|o| match o {
                Outgoing::DataChannelFrame { frame, .. } => Some(frame.clone()),
                _ => None,
            })
            .collect()
    }

    fn pair() -> (WebRtcBridge, WebRtcBridge) {
        let mut a = WebRtcBridge::new("dev-a");
        let mut b = WebRtcBridge::new("dev-b");
        a.set_peer("dev-b", "tok-shared");
        b.set_peer("dev-a", "tok-shared");
        (a, b)
    }

    /// 驱动一对桥完成链路协商+LinkAuth,返回双方 generation。
    fn establish_link(a: &mut WebRtcBridge, b: &mut WebRtcBridge) -> (u64, u64) {
        let out = a.on_peer_online("dev-b", false, 0);
        let gen_a = pc_generation(&out, Purpose::Link);
        let offer = a.local_link_offer_ready("dev-b", gen_a, "v=0 offer-sdp", 0);
        let out = b.on_rendezvous_signal("dev-a", &signal_payload(&offer), 0);
        let gen_b = pc_generation(&out, Purpose::Link);
        let answer = b.local_link_answer_ready("dev-a", gen_b, "v=0 answer-sdp", 0);
        a.on_rendezvous_signal("dev-b", &signal_payload(&answer), 0);
        let auth_a = a.on_data_channel_open("dev-b", gen_a, 0);
        let auth_b = b.on_data_channel_open("dev-a", gen_b, 0);
        let out_b = b.on_data_channel_message("dev-a", gen_b, &dc_frames(&auth_a)[0], 0);
        assert!(out_b.events.contains(&Event::LinkEstablished {
            peer_id: "dev-a".into()
        }));
        let out_a = a.on_data_channel_message("dev-b", gen_a, &dc_frames(&auth_b)[0], 0);
        assert!(out_a.events.contains(&Event::LinkEstablished {
            peer_id: "dev-b".into()
        }));
        assert!(a.is_linked("dev-b") && b.is_linked("dev-a"));
        (gen_a, gen_b)
    }

    /// 驱动一对桥完成通话接通(A 主叫),返回双方 generation。
    fn active_call(a: &mut WebRtcBridge, b: &mut WebRtcBridge) -> (u64, u64) {
        let out = a.start_call("dev-b", true, "call-1", true).unwrap();
        let gen_a = pc_generation(&out, Purpose::Call);
        let offer = a
            .local_call_offer_ready(gen_a, "v=0 call-offer", 0)
            .unwrap();
        let out = b
            .on_call_envelope("dev-a", &sync_envelope(&offer), 0)
            .unwrap();
        assert_eq!(b.call_state(), CallState::Incoming);
        let _ = out;
        let accept = b.accept_call(0);
        let gen_b = pc_generation(&accept, Purpose::Call);
        let answer = b.local_call_answer_ready(gen_b, "v=0 call-answer").unwrap();
        a.on_call_envelope("dev-b", &sync_envelope(&answer), 0)
            .unwrap();
        assert_eq!(a.call_state(), CallState::Connecting);
        a.on_call_ice_state(gen_a, IceState::Connected, 0).unwrap();
        b.on_call_ice_state(gen_b, IceState::Connected, 0).unwrap();
        assert_eq!(a.call_state(), CallState::Active);
        assert_eq!(b.call_state(), CallState::Active);
        (gen_a, gen_b)
    }

    // -------------------------------------------------------- 分帧

    #[test]
    fn fragment_boundary_raw_vs_split() {
        let exact = vec![7u8; MAX_FRAME_BYTES];
        let frames = fragment_envelope(&exact, 1).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], exact);

        let over = vec![7u8; MAX_FRAME_BYTES + 1];
        let frames = fragment_envelope(&over, 2).unwrap();
        assert_eq!(frames.len(), 2);
        assert!(frames.iter().all(|f| f.len() <= MAX_FRAME_BYTES));
        let mut r = Reassembler::new();
        assert_eq!(r.push(&frames[0], 0).unwrap(), None);
        assert_eq!(r.push(&frames[1], 0).unwrap(), Some(over));

        assert!(fragment_envelope(&vec![0u8; MAX_ENVELOPE_BYTES + 1], 3).is_err());
    }

    #[test]
    fn fragment_reassembly_out_of_order_duplicate_interleaved() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let other: Vec<u8> = (0..150_000u32).map(|i| (i % 241) as u8).collect();
        let f1 = fragment_envelope(&big, 10).unwrap();
        let f2 = fragment_envelope(&other, 11).unwrap();
        assert!(f1.len() > 3 && f2.len() > 2);
        let mut r = Reassembler::new();
        // 乱序 + 交错 + 重复片。
        let mut got = Vec::new();
        let mut seq: Vec<&Vec<u8>> = Vec::new();
        seq.extend(f1.iter().rev());
        seq.extend(f2.iter());
        seq.push(&f1[0]);
        for frame in seq {
            if let Some(bytes) = r.push(frame, 0).unwrap() {
                got.push(bytes);
            }
        }
        assert_eq!(got.len(), 2);
        assert!(got.contains(&big) && got.contains(&other));
        assert_eq!(r.pending(), 0);
    }

    #[test]
    fn fragment_malformed_rejected_and_expire() {
        let big = vec![9u8; MAX_FRAME_BYTES * 2];
        let frames = fragment_envelope(&big, 5).unwrap();
        let mut r = Reassembler::new();
        // 截断头。
        assert!(r.push(&frames[0][..8], 0).is_err());
        // 篡改 count。
        let mut bad = frames[0].clone();
        bad[10] = 99;
        assert!(r.push(&bad, 0).is_err());
        // 篡改 total 超上限。
        let mut bad = frames[0].clone();
        bad[12..16].copy_from_slice(&((MAX_ENVELOPE_BYTES as u32 + 1).to_le_bytes()));
        assert!(r.push(&bad, 0).is_err());
        // 正常首片后同 msg_id 头变更。
        assert_eq!(r.push(&frames[0], 0).unwrap(), None);
        let mut bad = frames[1].clone();
        bad[12..16].copy_from_slice(&((MAX_FRAME_BYTES as u32).to_le_bytes()));
        assert!(r.push(&bad, 0).is_err());
        // 超龄淘汰。
        assert_eq!(r.expire(REASSEMBLY_TIMEOUT_MS), 1);
        assert_eq!(r.pending(), 0);
        // 原样帧透传(含空帧)。
        assert_eq!(r.push(b"raw", 0).unwrap(), Some(b"raw".to_vec()));
        assert_eq!(r.push(b"", 0).unwrap(), Some(Vec::new()));
    }

    #[test]
    fn fragment_magic_prefix_forced_split() {
        let mut small = FRAGMENT_MAGIC.to_vec();
        small.extend_from_slice(b"not really a fragment");
        let frames = fragment_envelope(&small, 7).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].starts_with(FRAGMENT_MAGIC));
        let mut r = Reassembler::new();
        assert_eq!(r.push(&frames[0], 0).unwrap(), Some(small));
    }

    #[test]
    fn strip_candidates_and_constant_time_eq() {
        let sdp = "v=0\r\na=candidate:1 1 udp 1 10.0.0.1 9 typ host\r\nm=application 9\r\na=end-of-candidates\r\n";
        assert_eq!(strip_inline_candidates(sdp), "v=0\r\nm=application 9\r\n");
        assert!(constant_time_eq("tok", "tok"));
        assert!(!constant_time_eq("tok", "toK"));
        assert!(!constant_time_eq("tok", "tok2"));
    }

    // -------------------------------------------------------- 通话 glare/忙线

    #[test]
    fn call_glare_smaller_keeps_outgoing_larger_yields() {
        let (mut a, mut b) = pair();
        // 双方同时拨打对方。
        let out_a = a.start_call("dev-b", false, "call-a", true).unwrap();
        let gen_a = pc_generation(&out_a, Purpose::Call);
        let offer_a = a.local_call_offer_ready(gen_a, "sdp-a", 0).unwrap();
        let out_b = b.start_call("dev-a", false, "call-b", true).unwrap();
        let gen_b = pc_generation(&out_b, Purpose::Call);
        let offer_b = b.local_call_offer_ready(gen_b, "sdp-b", 0).unwrap();

        // A 更小:忽略 B 的 offer,保持主叫,不回 busy。
        let out = a
            .on_call_envelope("dev-b", &sync_envelope(&offer_b), 0)
            .unwrap();
        assert_eq!(a.call_state(), CallState::Outgoing);
        assert!(out.outgoing.is_empty());
        assert!(out.events.contains(&Event::CallGlare {
            peer_id: "dev-b".into(),
            kept_outgoing: true
        }));

        // B 更大:放弃自己的 outgoing(发 glare end),转被叫。
        let out = b
            .on_call_envelope("dev-a", &sync_envelope(&offer_a), 0)
            .unwrap();
        assert_eq!(b.call_state(), CallState::Incoming);
        let glare_end = sync_envelope(&out);
        match &glare_end.payload {
            Some(Payload::CallEnd(end)) => {
                assert_eq!(end.call_id, "call-b");
                assert_eq!(end.reason, "glare");
            }
            other => panic!("expected glare CallEnd, got {other:?}"),
        }
        // glare end 到达 A:按 callId 不匹配忽略,不误杀主叫。
        let out = a.on_call_envelope("dev-b", &glare_end, 0).unwrap();
        assert!(out.is_empty());
        assert_eq!(a.call_state(), CallState::Outgoing);

        // B 接听,A 收到 answer 后接通。
        let accept = b.accept_call(0);
        let gen_b2 = pc_generation(&accept, Purpose::Call);
        let answer = b.local_call_answer_ready(gen_b2, "sdp-answer").unwrap();
        a.on_call_envelope("dev-b", &sync_envelope(&answer), 0)
            .unwrap();
        assert_eq!(a.call_state(), CallState::Connecting);
        a.on_call_ice_state(gen_a, IceState::Connected, 0).unwrap();
        b.on_call_ice_state(gen_b2, IceState::Connected, 0).unwrap();
        assert_eq!(a.call_state(), CallState::Active);
        assert_eq!(b.call_state(), CallState::Active);
        let _ = gen_b;
    }

    #[test]
    fn call_busy_and_duplicate_offer() {
        let (mut a, mut b) = pair();
        a.set_peer("dev-c", "tok-c");
        let out = a.start_call("dev-b", false, "call-1", true).unwrap();
        let gen_a = pc_generation(&out, Purpose::Call);
        let offer = a.local_call_offer_ready(gen_a, "sdp", 0).unwrap();
        b.on_call_envelope("dev-a", &sync_envelope(&offer), 0)
            .unwrap();
        assert_eq!(b.call_state(), CallState::Incoming);
        // 重复投递同 offer:静默忽略,不回 busy。
        let out = b
            .on_call_envelope("dev-a", &sync_envelope(&offer), 0)
            .unwrap();
        assert!(out.is_empty());
        assert_eq!(b.call_state(), CallState::Incoming);
        // 第三方来电:忙线。
        let third = Envelope {
            id: "x".into(),
            payload: Some(Payload::CallOffer(CallOffer {
                call_id: "call-c".into(),
                sdp: "sdp-c".into(),
                video: false,
                present: present_mask(&[1, 2, 3]),
                unknown: Vec::new(),
            })),
            present: present_mask(&[1]),
            unknown: Vec::new(),
        };
        let out = b.on_call_envelope("dev-c", &third, 0).unwrap();
        match sync_envelope(&out).payload {
            Some(Payload::CallEnd(end)) => {
                assert_eq!(end.call_id, "call-c");
                assert_eq!(end.reason, "busy");
            }
            other => panic!("expected busy CallEnd, got {other:?}"),
        }
        // 离线/重复发起拒绝。
        let (mut c, _) = pair();
        assert!(c.start_call("dev-b", false, "x", false).is_err());
        assert!(a.start_call("dev-b", false, "y", true).is_err());
    }

    #[test]
    fn call_early_candidates_buffered_until_srd() {
        let (mut a, mut b) = pair();
        let out = a.start_call("dev-b", false, "call-1", true).unwrap();
        let gen_a = pc_generation(&out, Purpose::Call);
        let offer = a.local_call_offer_ready(gen_a, "sdp-offer", 0).unwrap();
        b.on_call_envelope("dev-a", &sync_envelope(&offer), 0)
            .unwrap();
        // 主叫候选在被叫响铃期到达:缓冲,接听时 SRD 后补投。
        let cand = a
            .local_call_candidate(
                gen_a,
                IceCandidate {
                    candidate: "candidate:1".into(),
                    sdp_mid: "0".into(),
                    sdp_mline_index: 0,
                },
            )
            .unwrap();
        let out = b
            .on_call_envelope("dev-a", &sync_envelope(&cand), 0)
            .unwrap();
        assert!(out.is_empty());
        let accept = b.accept_call(0);
        let kinds: Vec<&str> = accept
            .actions
            .iter()
            .map(|x| match x {
                Action::CreatePeerConnection { .. } => "pc",
                Action::SetRemoteDescription { .. } => "srd",
                Action::AddIceCandidate { .. } => "ice",
                Action::CreateAnswer { .. } => "answer",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, vec!["pc", "srd", "ice", "answer"]);
    }

    // -------------------------------------------------------- 通话超时/重启

    #[test]
    fn call_ring_and_connect_timeouts() {
        // 主叫响铃超时 45s。
        let (mut a, mut b) = pair();
        let out = a.start_call("dev-b", false, "call-1", true).unwrap();
        let gen_a = pc_generation(&out, Purpose::Call);
        a.local_call_offer_ready(gen_a, "sdp", 0).unwrap();
        assert!(a.tick(CALL_RING_TIMEOUT_MS - 1).unwrap().is_empty());
        let out = a.tick(CALL_RING_TIMEOUT_MS).unwrap();
        match sync_envelope(&out).payload {
            Some(Payload::CallEnd(end)) => assert_eq!(end.reason, "timeout"),
            other => panic!("expected timeout CallEnd, got {other:?}"),
        }
        assert_eq!(a.call_state(), CallState::Idle);

        // 被叫响铃超时同样发 timeout。
        let out = a.start_call("dev-b", false, "call-2", true).unwrap();
        let gen_a = pc_generation(&out, Purpose::Call);
        let offer = a.local_call_offer_ready(gen_a, "sdp", 0).unwrap();
        b.on_call_envelope("dev-a", &sync_envelope(&offer), 0)
            .unwrap();
        let out = b.tick(CALL_RING_TIMEOUT_MS).unwrap();
        match sync_envelope(&out).payload {
            Some(Payload::CallEnd(end)) => assert_eq!(end.reason, "timeout"),
            other => panic!("expected timeout CallEnd, got {other:?}"),
        }

        // connecting 超时 30s(ICE 未连通);connected 后取消。
        let (mut a, mut b) = pair();
        let out = a.start_call("dev-b", false, "call-3", true).unwrap();
        let gen_a = pc_generation(&out, Purpose::Call);
        let offer = a.local_call_offer_ready(gen_a, "sdp", 0).unwrap();
        b.on_call_envelope("dev-a", &sync_envelope(&offer), 0)
            .unwrap();
        let accept = b.accept_call(0);
        let gen_b = pc_generation(&accept, Purpose::Call);
        let answer = b.local_call_answer_ready(gen_b, "sdp-ans").unwrap();
        a.on_call_envelope("dev-b", &sync_envelope(&answer), 0)
            .unwrap();
        let out = a.tick(CALL_CONNECT_TIMEOUT_MS).unwrap();
        match sync_envelope(&out).payload {
            Some(Payload::CallEnd(end)) => assert_eq!(end.reason, "connect-timeout"),
            other => panic!("expected connect-timeout, got {other:?}"),
        }
        assert_eq!(a.call_state(), CallState::Idle);
        // B 侧 ICE 连通后 connecting 超时取消。
        b.on_call_ice_state(gen_b, IceState::Connected, 0).unwrap();
        assert!(b.tick(CALL_CONNECT_TIMEOUT_MS + 1).unwrap().is_empty());
        assert_eq!(b.call_state(), CallState::Active);
    }

    #[test]
    fn call_ice_restart_round_trip() {
        let (mut a, mut b) = pair();
        let (gen_a, gen_b) = active_call(&mut a, &mut b);
        // 主叫 ICE failed:发起重启 offer(同 callId、新 SDP)。
        let out = a.on_call_ice_state(gen_a, IceState::Failed, 1000).unwrap();
        assert!(out.actions.iter().any(|x| matches!(
            x,
            Action::CreateOffer {
                ice_restart: true,
                ..
            }
        )));
        let offer = a
            .local_call_offer_ready(gen_a, "sdp-restart-offer", 1000)
            .unwrap();
        // 被叫识别为重启 offer:SRD + CreateAnswer,不当重复投递。
        let out = b
            .on_call_envelope("dev-a", &sync_envelope(&offer), 1000)
            .unwrap();
        assert!(out
            .events
            .iter()
            .any(|e| matches!(e, Event::CallIceRestarting { attempt: 1, .. })));
        assert!(out
            .actions
            .iter()
            .any(|x| matches!(x, Action::CreateAnswer { .. })));
        let answer = b
            .local_call_answer_ready(gen_b, "sdp-restart-answer")
            .unwrap();
        let out = a
            .on_call_envelope("dev-b", &sync_envelope(&answer), 1000)
            .unwrap();
        assert!(out.actions.iter().any(|x| matches!(
            x,
            Action::SetRemoteDescription {
                kind: SdpKind::Answer,
                ..
            }
        )));
        a.on_call_ice_state(gen_a, IceState::Connected, 2000)
            .unwrap();
        b.on_call_ice_state(gen_b, IceState::Connected, 2000)
            .unwrap();
        assert_eq!(a.call_state(), CallState::Active);
        // 重启预算在连通后复位:再次 failed 仍可重启。
        let out = a.on_call_ice_state(gen_a, IceState::Failed, 3000).unwrap();
        assert!(out
            .events
            .iter()
            .any(|e| matches!(e, Event::CallIceRestarting { attempt: 1, .. })));
    }

    // -------------------------------------------------------- 链路

    #[test]
    fn link_glare_smaller_offers_larger_waits() {
        let (mut a, mut b) = pair();
        // 大的一方 presence 不发 offer。
        assert!(b.on_peer_online("dev-a", false, 0).is_empty());
        assert_eq!(b.link_phase("dev-a"), None);
        // 小的一方发 offer。
        let out = a.on_peer_online("dev-b", false, 0);
        assert_eq!(a.link_phase("dev-b"), Some(LinkPhase::Offering));
        let gen_a = pc_generation(&out, Purpose::Link);
        // 已有会话时 presence 不重复发起。
        assert!(a.on_peer_online("dev-b", false, 0).is_empty());
        // 大的一方若误发 offer,小的一方忽略(防眩光)。
        let fake_offer = offer_payload("sdp-from-b", &[]);
        assert!(a.on_rendezvous_signal("dev-b", &fake_offer, 0).is_empty());
        assert_eq!(a.link_phase("dev-b"), Some(LinkPhase::Offering));
        // 未知对端信令忽略。
        assert!(a.on_rendezvous_signal("dev-x", &fake_offer, 0).is_empty());
        let _ = gen_a;
    }

    #[test]
    fn link_happy_path_trickle_and_fragmented_envelope() {
        let (mut a, mut b) = pair();
        // 早到 ice:offer 之前先到,缓冲后在 SRD 后补投。
        let early = ice_payload(&[IceCandidate {
            candidate: "candidate:early".into(),
            sdp_mid: "0".into(),
            sdp_mline_index: 0,
        }]);
        assert!(b.on_rendezvous_signal("dev-a", &early, 0).is_empty());

        let out = a.on_peer_online("dev-b", false, 0);
        let gen_a = pc_generation(&out, Purpose::Link);
        // 本地候选在 offer 发出前收集:offer 后 250ms tick 补发。
        a.local_link_candidate(
            "dev-b",
            gen_a,
            IceCandidate {
                candidate: "candidate:host".into(),
                sdp_mid: "0".into(),
                sdp_mline_index: 0,
            },
        );
        let offer = a.local_link_offer_ready(
            "dev-b",
            gen_a,
            "v=0\r\na=candidate:inline\r\nm=application",
            0,
        );
        // SDP 内联候选已剥离,candidates 为空数组。
        let payload = signal_payload(&offer);
        assert_eq!(
            crate::rendezvous::payload_sdp(&payload),
            "v=0\r\nm=application"
        );
        assert!(crate::rendezvous::payload_candidates(&payload).is_empty());
        assert!(a.tick(TRICKLE_FLUSH_MS - 1).unwrap().is_empty());
        let flushed = a.tick(TRICKLE_FLUSH_MS).unwrap();
        let ice = signal_payload(&flushed);
        assert_eq!(crate::rendezvous::payload_candidates(&ice).len(), 1);

        let out = b.on_rendezvous_signal("dev-a", &payload, 0);
        // 早到候选在 SRD 动作之后补投。
        assert!(out.actions.iter().any(|x| matches!(
            x,
            Action::AddIceCandidate { candidate, .. } if candidate.candidate == "candidate:early"
        )));
        let gen_b = pc_generation(&out, Purpose::Link);
        let answer = b.local_link_answer_ready("dev-a", gen_b, "v=0 answer", 0);
        let out = a.on_rendezvous_signal("dev-b", &signal_payload(&answer), 0);
        assert!(out.actions.iter().any(|x| matches!(
            x,
            Action::SetRemoteDescription {
                kind: SdpKind::Answer,
                ..
            }
        )));
        // 重复 answer 忽略。
        assert!(a
            .on_rendezvous_signal("dev-b", &signal_payload(&answer), 0)
            .is_empty());

        let auth_a = a.on_data_channel_open("dev-b", gen_a, 0);
        let auth_b = b.on_data_channel_open("dev-a", gen_b, 0);
        // 鉴权完成前不能发信封。
        assert!(a.send_link_envelope("dev-b", b"x").is_err());
        b.on_data_channel_message("dev-a", gen_b, &dc_frames(&auth_a)[0], 0);
        a.on_data_channel_message("dev-b", gen_a, &dc_frames(&auth_b)[0], 0);
        assert!(a.is_linked("dev-b") && b.is_linked("dev-a"));

        // 小信封原样一帧;大信封分片,对方重组完整。
        let small = a.send_link_envelope("dev-b", b"hello-envelope").unwrap();
        assert_eq!(dc_frames(&small), vec![b"hello-envelope".to_vec()]);
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 253) as u8).collect();
        let sent = a.send_link_envelope("dev-b", &big).unwrap();
        let frames = dc_frames(&sent);
        assert!(frames.len() > 1 && frames.iter().all(|f| f.len() <= MAX_FRAME_BYTES));
        let mut received = None;
        for frame in &frames {
            let out = b.on_data_channel_message("dev-a", gen_b, frame, 0);
            for event in out.events {
                if let Event::EnvelopeReceived { bytes, .. } = event {
                    received = Some(bytes);
                }
            }
        }
        assert_eq!(received, Some(big));
    }

    #[test]
    fn link_auth_rejection_variants() {
        // token 不符。
        let (mut a, mut b) = pair();
        b.set_peer("dev-a", "tok-other");
        let out = a.on_peer_online("dev-b", false, 0);
        let gen_a = pc_generation(&out, Purpose::Link);
        let offer = a.local_link_offer_ready("dev-b", gen_a, "sdp", 0);
        let out = b.on_rendezvous_signal("dev-a", &signal_payload(&offer), 0);
        let gen_b = pc_generation(&out, Purpose::Link);
        let auth_a = a.on_data_channel_open("dev-b", gen_a, 0);
        let out = b.on_data_channel_message("dev-a", gen_b, &dc_frames(&auth_a)[0], 0);
        assert!(out.events.contains(&Event::LinkAuthRejected {
            peer_id: "dev-a".into(),
            reason: AuthRejectReason::TokenMismatch
        }));
        assert_eq!(b.link_phase("dev-a"), None);
        assert!(out
            .actions
            .iter()
            .any(|x| matches!(x, Action::ClosePeerConnection { .. })));

        // 首帧非 LinkAuth / 畸形 / deviceId 不符。
        for (frame, reason) in [
            (
                Envelope {
                    id: "x".into(),
                    payload: Some(Payload::Noop(crate::proto::Noop::default())),
                    present: present_mask(&[1]),
                    unknown: Vec::new(),
                }
                .encode(),
                AuthRejectReason::NotLinkAuth,
            ),
            (vec![0xff, 0xff, 0xff], AuthRejectReason::Malformed),
            (
                Envelope {
                    id: "auth-0".into(),
                    payload: Some(Payload::LinkAuth(LinkAuth {
                        device_id: "dev-x".into(),
                        token: "tok-shared".into(),
                        present: present_mask(&[1, 2]),
                        unknown: Vec::new(),
                    })),
                    present: present_mask(&[1]),
                    unknown: Vec::new(),
                }
                .encode(),
                AuthRejectReason::DeviceMismatch,
            ),
        ] {
            let (mut a, mut b) = pair();
            let out = a.on_peer_online("dev-b", false, 0);
            let gen_a = pc_generation(&out, Purpose::Link);
            let offer = a.local_link_offer_ready("dev-b", gen_a, "sdp", 0);
            let out = b.on_rendezvous_signal("dev-a", &signal_payload(&offer), 0);
            let gen_b = pc_generation(&out, Purpose::Link);
            b.on_data_channel_open("dev-a", gen_b, 0);
            let out = b.on_data_channel_message("dev-a", gen_b, &frame, 0);
            assert!(
                out.events.contains(&Event::LinkAuthRejected {
                    peer_id: "dev-a".into(),
                    reason
                }),
                "expected {reason:?}, got {:?}",
                out.events
            );
            assert!(!b.is_linked("dev-a"));
        }
    }

    #[test]
    fn link_timeouts_offer_answer_auth() {
        // offerer 30s 无 answer:释放会话,之后可重新发起。
        let (mut a, _b) = pair();
        a.on_peer_online("dev-b", false, 0);
        assert!(a.tick(LINK_OFFER_TIMEOUT_MS - 1).unwrap().is_empty());
        let out = a.tick(LINK_OFFER_TIMEOUT_MS).unwrap();
        assert!(out.events.contains(&Event::LinkDown {
            peer_id: "dev-b".into(),
            reason: "offer timeout".into()
        }));
        assert_eq!(a.link_phase("dev-b"), None);
        assert!(!a
            .on_peer_online("dev-b", false, LINK_OFFER_TIMEOUT_MS)
            .is_empty());

        // answerer 30s DC 未打开:释放。
        let (mut a, mut b) = pair();
        let out = a.on_peer_online("dev-b", false, 0);
        let gen_a = pc_generation(&out, Purpose::Link);
        let offer = a.local_link_offer_ready("dev-b", gen_a, "sdp", 0);
        b.on_rendezvous_signal("dev-a", &signal_payload(&offer), 0);
        let out = b.tick(LINK_ANSWER_TIMEOUT_MS).unwrap();
        assert!(out.events.contains(&Event::LinkDown {
            peer_id: "dev-a".into(),
            reason: "answer timeout".into()
        }));

        // DC 打开后 10s 无 LinkAuth:拆除。
        let (mut a, mut b) = pair();
        let out = a.on_peer_online("dev-b", false, 0);
        let gen_a = pc_generation(&out, Purpose::Link);
        let offer = a.local_link_offer_ready("dev-b", gen_a, "sdp", 0);
        let out = b.on_rendezvous_signal("dev-a", &signal_payload(&offer), 0);
        let gen_b = pc_generation(&out, Purpose::Link);
        b.on_data_channel_open("dev-a", gen_b, 0);
        let out = b.tick(LINK_AUTH_TIMEOUT_MS).unwrap();
        assert!(out.events.contains(&Event::LinkDown {
            peer_id: "dev-a".into(),
            reason: "link auth timeout".into()
        }));
        assert_eq!(b.link_phase("dev-a"), None);
    }

    #[test]
    fn link_ice_restart_and_exhaustion() {
        let (mut a, mut b) = pair();
        let (gen_a, gen_b) = establish_link(&mut a, &mut b);
        // offerer ICE failed:restart offer 带 restart:true。
        let out = a.on_link_ice_state("dev-b", gen_a, IceState::Failed, 1000);
        assert!(out.actions.iter().any(|x| matches!(
            x,
            Action::CreateOffer {
                ice_restart: true,
                ..
            }
        )));
        let offer = a.local_link_offer_ready("dev-b", gen_a, "sdp-restart", 1000);
        let payload = signal_payload(&offer);
        assert!(matches!(payload.get("restart"), Some(Value::Bool(true))));
        // answerer 应答重启,链路保持 Established 不重跑鉴权。
        let out = b.on_rendezvous_signal("dev-a", &payload, 1000);
        assert!(out
            .events
            .iter()
            .any(|e| matches!(e, Event::LinkIceRestarting { attempt: 1, .. })));
        assert_eq!(b.link_phase("dev-a"), Some(LinkPhase::Established));
        let answer = b.local_link_answer_ready("dev-a", gen_b, "sdp-restart-ans", 1000);
        let out = a.on_rendezvous_signal("dev-b", &signal_payload(&answer), 1000);
        assert!(out.actions.iter().any(|x| matches!(
            x,
            Action::SetRemoteDescription {
                kind: SdpKind::Answer,
                ..
            }
        )));
        a.on_link_ice_state("dev-b", gen_a, IceState::Connected, 2000);
        b.on_link_ice_state("dev-a", gen_b, IceState::Connected, 2000);
        assert!(a.is_linked("dev-b"));

        // 重启反复超时:3 次后拆除。
        let mut now = 10_000;
        a.on_link_ice_state("dev-b", gen_a, IceState::Failed, now);
        for attempt in 1..=MAX_ICE_RESTARTS {
            let offer = a.local_link_offer_ready("dev-b", gen_a, "sdp-r", now);
            assert!(!offer.outgoing.is_empty(), "attempt {attempt}");
            now += ICE_RESTART_TIMEOUT_MS;
            let out = a.tick(now).unwrap();
            if attempt < MAX_ICE_RESTARTS {
                assert!(out.actions.iter().any(|x| matches!(
                    x,
                    Action::CreateOffer {
                        ice_restart: true,
                        ..
                    }
                )));
            } else {
                assert!(out.events.contains(&Event::LinkDown {
                    peer_id: "dev-b".into(),
                    reason: "ice restart exhausted".into()
                }));
            }
        }
        assert_eq!(a.link_phase("dev-b"), None);
    }

    #[test]
    fn link_disconnected_grace_then_restart() {
        let (mut a, mut b) = pair();
        let (gen_a, _gen_b) = establish_link(&mut a, &mut b);
        a.on_link_ice_state("dev-b", gen_a, IceState::Disconnected, 0);
        // 宽限内恢复:不重启。
        a.on_link_ice_state("dev-b", gen_a, IceState::Connected, 1000);
        assert!(a.tick(ICE_DISCONNECTED_GRACE_MS + 1000).unwrap().is_empty());
        // 宽限到期未恢复:重启。
        a.on_link_ice_state("dev-b", gen_a, IceState::Disconnected, 10_000);
        let out = a.tick(10_000 + ICE_DISCONNECTED_GRACE_MS).unwrap();
        assert!(out.actions.iter().any(|x| matches!(
            x,
            Action::CreateOffer {
                ice_restart: true,
                ..
            }
        )));
    }
}
