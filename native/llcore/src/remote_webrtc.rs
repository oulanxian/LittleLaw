//! 远控 WebRTC 真媒体轨信令载体(SDP/ICE 交换,sans-IO)。
//!
//! 背景:远控画面现走 JPEG 静图帧信令通道(remote_media 分片),
//! 帧率/延迟/带宽都受限。真媒体轨(RTP 视频轨 + DataChannel
//! 输入,见独立 crate llwebrtc / 平台 WebRTC 栈)需要一条
//! SDP offer/answer + trickle ICE 的交换通道。本模块就是这条
//! 通道的载体定义与校验,本身不建 PeerConnection、不碰媒体:
//! 壳拿到事件后喂自己的 PC(Qt/桌面 llwebrtc、Apple/Android
//! 平台栈),本地 SDP/candidate 经 facade 方法回注。
//!
//! 载体形状(与 kind=remote / remote_media 同一条已认证通道:
//! rendezvous signal 令牌密封或局域网直连 DirectSignal,壳不
//! 需要新连接):
//!   {kind:"remote_webrtc", v:1, sessionId:"<u64 十进制>",
//!    signal:{type:"offer"|"answer", sdp:"v=0..."}}
//!   {kind:"remote_webrtc", v:1, sessionId:"...",
//!    signal:{type:"ice", candidate:"candidate:...",
//!            sdpMid:"0"|null, sdpMLineIndex:0|null}}
//!   {kind:"remote_webrtc", v:1, sessionId:"...",
//!    signal:{type:"iceComplete"|"bye", reason?:"..."}}
//!
//! 兼容口径:
//! - sessionId 用字符串:会话 id 是随机 u64,JSON number 经
//!   JS/Swift Double 会丢精度,字符串逐字保真。
//! - 旧版内核 route_signal_payload 对未知 kind 返回空、按原始
//!   signal 事件上报,旧壳忽略未知事件,会话与 JPEG 帧不受影响;
//!   新版发 offer 给旧版得不到 answer,壳须超时回退 JPEG
//!   (见评估文档),不得把无 answer 当会话失败。
//! - 未知 signal.type / 未知字段:解析层报 Format,facade 转
//!   remoteWebRtcDropped 事件丢弃,不影响会话(前向兼容靠
//!   新 type 只增不改语义)。
//!
//! 方向口径(借鉴 BilldDesk 的被控发 offer 思路,未抄代码):
//! 被控端持有屏幕轨,由被控发 offer、主控 answer,天然无
//! glare;ICE 双向 trickle;ICE restart 仍由被控重发 offer。
//! facade 层按会话角色强制此方向,本模块只管载体合法性。
//!
//! 安全:SDP/candidate 只在已授权远控会话内交换(facade 以
//! 活动 session_id + 已配对对端双重门控),载体本身不携带
//! 凭据;TURN 凭据不进信令,由壳本地配置注入 PC。

use crate::error::{Error, Result};
use crate::json::Value;

/// 信令 kind(与 remote / remote_media / call 并列)。
pub const SIGNAL_KIND: &str = "remote_webrtc";
/// 载体版本。
pub const SIGNAL_VERSION: i64 = 1;
/// SDP 上限:含多轨/多 candidate 的真实 SDP 通常 <16KiB,
/// 64KiB 给足余量同时挡住信令通道滥用。
pub const MAX_SDP_BYTES: usize = 64 * 1024;
/// 单条 ICE candidate 上限(真实值 <300 字节)。
pub const MAX_CANDIDATE_BYTES: usize = 2048;
/// sdpMid 上限。
pub const MAX_SDP_MID_BYTES: usize = 64;
/// bye reason 上限。
pub const MAX_REASON_BYTES: usize = 256;

/// 一条远控 WebRTC 信令(已校验)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteWebRtcSignal {
    /// 被控 → 主控:含视频轨(+可选 DataChannel)的 offer。
    Offer { session_id: u64, sdp: String },
    /// 主控 → 被控。
    Answer { session_id: u64, sdp: String },
    /// 双向 trickle ICE candidate。
    Ice {
        session_id: u64,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    /// 双向:本地 candidate 收集完成(trickle 结束标记)。
    IceComplete { session_id: u64 },
    /// 双向:媒体轨拆除(会话本身可继续走 JPEG 回退)。
    Bye {
        session_id: u64,
        reason: Option<String>,
    },
}

impl RemoteWebRtcSignal {
    pub fn session_id(&self) -> u64 {
        match self {
            RemoteWebRtcSignal::Offer { session_id, .. }
            | RemoteWebRtcSignal::Answer { session_id, .. }
            | RemoteWebRtcSignal::Ice { session_id, .. }
            | RemoteWebRtcSignal::IceComplete { session_id }
            | RemoteWebRtcSignal::Bye { session_id, .. } => *session_id,
        }
    }

    /// signal.type 字面值(事件/状态上报共用)。
    pub fn type_name(&self) -> &'static str {
        match self {
            RemoteWebRtcSignal::Offer { .. } => "offer",
            RemoteWebRtcSignal::Answer { .. } => "answer",
            RemoteWebRtcSignal::Ice { .. } => "ice",
            RemoteWebRtcSignal::IceComplete { .. } => "iceComplete",
            RemoteWebRtcSignal::Bye { .. } => "bye",
        }
    }

    fn validate(&self) -> Result<()> {
        if self.session_id() == 0 {
            return Err(Error::Arg("webrtc session_id must be nonzero"));
        }
        match self {
            RemoteWebRtcSignal::Offer { sdp, .. } | RemoteWebRtcSignal::Answer { sdp, .. } => {
                validate_sdp(sdp)
            }
            RemoteWebRtcSignal::Ice {
                candidate, sdp_mid, ..
            } => {
                if candidate.is_empty() || candidate.len() > MAX_CANDIDATE_BYTES {
                    return Err(Error::Arg("ice candidate length out of range"));
                }
                if candidate.chars().any(|c| c.is_control()) {
                    return Err(Error::Arg("control character in ice candidate"));
                }
                if let Some(mid) = sdp_mid {
                    if mid.len() > MAX_SDP_MID_BYTES || mid.chars().any(|c| c.is_control()) {
                        return Err(Error::Arg("sdpMid out of range"));
                    }
                }
                Ok(())
            }
            RemoteWebRtcSignal::IceComplete { .. } => Ok(()),
            RemoteWebRtcSignal::Bye { reason, .. } => match reason {
                Some(r) if r.len() > MAX_REASON_BYTES => Err(Error::Arg("bye reason too long")),
                _ => Ok(()),
            },
        }
    }

    /// 编码为 signal 载荷 Value(进 facade outbox,经现有
    /// 已认证直连/中转通道投递)。
    pub fn to_payload(&self) -> Result<Value> {
        self.validate()?;
        let signal = match self {
            RemoteWebRtcSignal::Offer { sdp, .. } => {
                obj(vec![("type", sv("offer")), ("sdp", sv(sdp))])
            }
            RemoteWebRtcSignal::Answer { sdp, .. } => {
                obj(vec![("type", sv("answer")), ("sdp", sv(sdp))])
            }
            RemoteWebRtcSignal::Ice {
                candidate,
                sdp_mid,
                sdp_mline_index,
                ..
            } => obj(vec![
                ("type", sv("ice")),
                ("candidate", sv(candidate)),
                ("sdpMid", sdp_mid.as_deref().map(sv).unwrap_or(Value::Null)),
                (
                    "sdpMLineIndex",
                    sdp_mline_index
                        .map(|i| Value::int(i as i64))
                        .unwrap_or(Value::Null),
                ),
            ]),
            RemoteWebRtcSignal::IceComplete { .. } => obj(vec![("type", sv("iceComplete"))]),
            RemoteWebRtcSignal::Bye { reason, .. } => {
                let mut pairs = vec![("type", sv("bye"))];
                if let Some(r) = reason {
                    pairs.push(("reason", sv(r)));
                }
                obj(pairs)
            }
        };
        Ok(obj(vec![
            ("kind", sv(SIGNAL_KIND)),
            ("v", Value::int(SIGNAL_VERSION)),
            ("sessionId", sv(&self.session_id().to_string())),
            ("signal", signal),
        ]))
    }

    /// 从 signal 载荷解析。kind 不符/版本不支持/字段非法
    /// 一律 Format,调用方丢弃并上报,不影响会话。
    pub fn from_payload(payload: &Value) -> Result<RemoteWebRtcSignal> {
        if payload.get("kind").and_then(|k| k.as_str()) != Some(SIGNAL_KIND) {
            return Err(Error::Format("not a remote_webrtc signal"));
        }
        match payload.get("v").and_then(|v| v.as_i64()) {
            Some(SIGNAL_VERSION) => {}
            _ => return Err(Error::Format("unsupported remote_webrtc version")),
        }
        let session_id = payload
            .get("sessionId")
            .and_then(|s| s.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|id| *id != 0)
            .ok_or(Error::Format("bad remote_webrtc sessionId"))?;
        let signal = payload
            .get("signal")
            .filter(|s| s.is_object())
            .ok_or(Error::Format("remote_webrtc missing signal"))?;
        let ty = signal
            .get("type")
            .and_then(|t| t.as_str())
            .ok_or(Error::Format("remote_webrtc missing signal type"))?;
        let msg = match ty {
            "offer" => RemoteWebRtcSignal::Offer {
                session_id,
                sdp: req_str(signal, "sdp")?.to_string(),
            },
            "answer" => RemoteWebRtcSignal::Answer {
                session_id,
                sdp: req_str(signal, "sdp")?.to_string(),
            },
            "ice" => RemoteWebRtcSignal::Ice {
                session_id,
                candidate: req_str(signal, "candidate")?.to_string(),
                sdp_mid: signal
                    .get("sdpMid")
                    .and_then(|m| m.as_str())
                    .map(|m| m.to_string()),
                sdp_mline_index: match signal.get("sdpMLineIndex") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_i64()
                            .and_then(|i| u16::try_from(i).ok())
                            .ok_or(Error::Format("bad sdpMLineIndex"))?,
                    ),
                },
            },
            "iceComplete" => RemoteWebRtcSignal::IceComplete { session_id },
            "bye" => RemoteWebRtcSignal::Bye {
                session_id,
                reason: signal
                    .get("reason")
                    .and_then(|r| r.as_str())
                    .map(|r| r.to_string()),
            },
            _ => return Err(Error::Format("unknown remote_webrtc signal type")),
        };
        // 线上非法值统一归 Format(与 RemoteMessage::decode 同口径)。
        msg.validate()
            .map_err(|_| Error::Format("remote_webrtc field out of range"))?;
        Ok(msg)
    }
}

fn validate_sdp(sdp: &str) -> Result<()> {
    if sdp.is_empty() || sdp.len() > MAX_SDP_BYTES {
        return Err(Error::Arg("sdp length out of range"));
    }
    // SDP 必以 v=0 开头(RFC 8866);只做这道廉价门控,
    // 完整解析归壳的 PeerConnection,内核不重复实现 SDP 栈。
    if !sdp.starts_with("v=0") {
        return Err(Error::Arg("sdp must start with v=0"));
    }
    if sdp
        .chars()
        .any(|c| c.is_control() && c != '\r' && c != '\n' && c != '\t')
    {
        return Err(Error::Arg("control character in sdp"));
    }
    Ok(())
}

fn req_str<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(|x| x.as_str())
        .ok_or(Error::Format("remote_webrtc missing string field"))
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn sv(x: &str) -> Value {
    Value::str(x.to_string())
}

/// 媒体轨协商阶段(facade 状态上报;壳据此决定 JPEG 回退
/// 与 PC 生命周期)。状态推进只由信令进出驱动,ICE 真连通
/// 与否由壳的 PC 事件决定,内核不假装知道。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebRtcPhase {
    /// 未协商(默认走 JPEG 静图帧)。
    #[default]
    Idle,
    /// 已发/已收 offer,等 answer。
    Offered,
    /// offer/answer 已交换,ICE trickle 中。
    Negotiating,
    /// 已收到 bye 或会话结束,回退 JPEG。
    Closed,
}

impl WebRtcPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            WebRtcPhase::Idle => "idle",
            WebRtcPhase::Offered => "offered",
            WebRtcPhase::Negotiating => "negotiating",
            WebRtcPhase::Closed => "closed",
        }
    }

    /// 信令进出后的阶段推进(outgoing=true 为本机发出)。
    pub fn advance(&mut self, signal: &RemoteWebRtcSignal) {
        *self = match signal {
            RemoteWebRtcSignal::Offer { .. } => WebRtcPhase::Offered,
            RemoteWebRtcSignal::Answer { .. } => WebRtcPhase::Negotiating,
            RemoteWebRtcSignal::Ice { .. } | RemoteWebRtcSignal::IceComplete { .. } => {
                if *self == WebRtcPhase::Idle {
                    // 未见 offer/answer 的 ICE 多半是乱序/残留,
                    // 阶段不乱跳;facade 仍把 candidate 交壳,
                    // PC 侧自行决定缓冲或丢弃。
                    WebRtcPhase::Idle
                } else {
                    *self
                }
            }
            RemoteWebRtcSignal::Bye { .. } => WebRtcPhase::Closed,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    const SDP: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n";

    #[test]
    fn payload_roundtrip_all_types() {
        let cases = vec![
            RemoteWebRtcSignal::Offer {
                session_id: u64::MAX - 1,
                sdp: SDP.into(),
            },
            RemoteWebRtcSignal::Answer {
                session_id: 42,
                sdp: SDP.into(),
            },
            RemoteWebRtcSignal::Ice {
                session_id: 42,
                candidate: "candidate:1 1 udp 2130706431 127.0.0.1 9 typ host".into(),
                sdp_mid: Some("0".into()),
                sdp_mline_index: Some(0),
            },
            RemoteWebRtcSignal::Ice {
                session_id: 42,
                candidate: "candidate:2 1 tcp 1518280447 127.0.0.1 9 typ host".into(),
                sdp_mid: None,
                sdp_mline_index: None,
            },
            RemoteWebRtcSignal::IceComplete { session_id: 42 },
            RemoteWebRtcSignal::Bye {
                session_id: 42,
                reason: Some("ice-failed".into()),
            },
        ];
        for case in cases {
            let payload = case.to_payload().unwrap();
            // 经 JSON 文本往返(模拟 rendezvous/DirectSignal 通道)。
            let text = payload.to_json();
            let parsed = json::parse(&text).unwrap();
            assert_eq!(RemoteWebRtcSignal::from_payload(&parsed).unwrap(), case);
        }
        // sessionId 字符串保真:u64 大值不经 Double。
        let payload = RemoteWebRtcSignal::IceComplete {
            session_id: u64::MAX - 1,
        }
        .to_payload()
        .unwrap();
        assert_eq!(
            payload.get("sessionId").and_then(|s| s.as_str()),
            Some("18446744073709551614")
        );
    }

    #[test]
    fn rejects_bad_payloads() {
        let bad = [
            r#"{"kind":"remote","v":1,"sessionId":"1","signal":{"type":"offer","sdp":"v=0"}}"#,
            r#"{"kind":"remote_webrtc","v":2,"sessionId":"1","signal":{"type":"offer","sdp":"v=0"}}"#,
            r#"{"kind":"remote_webrtc","v":1,"sessionId":"0","signal":{"type":"offer","sdp":"v=0"}}"#,
            r#"{"kind":"remote_webrtc","v":1,"sessionId":1,"signal":{"type":"offer","sdp":"v=0"}}"#,
            r#"{"kind":"remote_webrtc","v":1,"sessionId":"1","signal":{"type":"offer","sdp":"not-sdp"}}"#,
            r#"{"kind":"remote_webrtc","v":1,"sessionId":"1","signal":{"type":"futureType"}}"#,
            r#"{"kind":"remote_webrtc","v":1,"sessionId":"1","signal":{"type":"ice","candidate":""}}"#,
            r#"{"kind":"remote_webrtc","v":1,"sessionId":"1"}"#,
        ];
        for text in bad {
            let parsed = json::parse(text).unwrap();
            assert!(
                RemoteWebRtcSignal::from_payload(&parsed).is_err(),
                "should reject: {text}"
            );
        }
        // 编码侧同样门控。
        assert!(RemoteWebRtcSignal::Offer {
            session_id: 0,
            sdp: SDP.into()
        }
        .to_payload()
        .is_err());
        assert!(RemoteWebRtcSignal::Offer {
            session_id: 1,
            sdp: "x".repeat(MAX_SDP_BYTES + 1)
        }
        .to_payload()
        .is_err());
    }

    #[test]
    fn phase_advance() {
        let mut phase = WebRtcPhase::Idle;
        phase.advance(&RemoteWebRtcSignal::Ice {
            session_id: 1,
            candidate: "candidate:x".into(),
            sdp_mid: None,
            sdp_mline_index: None,
        });
        assert_eq!(phase, WebRtcPhase::Idle);
        phase.advance(&RemoteWebRtcSignal::Offer {
            session_id: 1,
            sdp: SDP.into(),
        });
        assert_eq!(phase, WebRtcPhase::Offered);
        phase.advance(&RemoteWebRtcSignal::Answer {
            session_id: 1,
            sdp: SDP.into(),
        });
        assert_eq!(phase, WebRtcPhase::Negotiating);
        phase.advance(&RemoteWebRtcSignal::Bye {
            session_id: 1,
            reason: None,
        });
        assert_eq!(phase, WebRtcPhase::Closed);
    }
}
