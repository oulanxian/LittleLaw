//! llrtc C ABI:四端壳经 `include/llrtc.h` 接入的真
//! WebRTC PeerConnection 门面(3.1.0)。契约签名以头文件
//! 为准,本模块是其唯一实现。
//!
//! 结构(借鉴 BilldDesk/CrossDesk 的分层思路,代码自写):
//! - 信令不归本层:SDP/ICE candidate 经返回值与事件 JSON
//!   交壳,由壳走 LittleLaw 既有信令通道搬运(trickle)。
//!   `create_offer`/`create_answer` 内部同时
//!   set_local_description(契约无单独的 set_local)。
//! - 媒体:发送视频轨按 config 的 sendVideoCodec 建轨,
//!   SDP codec 偏好把该 codec 排第一(h264/vp8/vp9 全列,
//!   允许两端发送 codec 不同);音频轨恒 PCMU(PT 0,
//!   8kHz),PCM16 ↔ mu-law 与重采样在本层做。接收侧
//!   RTP depacketize(H264 FU-A/STAP-A/单 NAL 重组
//!   Annex-B、VP8/VP9 剥描述符重组)后经 media 回调交
//!   编码样本;decodeVp8=true 且对端为 VP8/VP9 时再用
//!   libvpx 软解出 I420 原始帧(kind=2)。
//! - DataChannel:config dataChannels=true 时,offerer 在
//!   create_offer 时建 `ll-input`(可靠有序)+
//!   `ll-pointer`(无序,maxRetransmits=0);answerer 接收
//!   对端通道。入站消息经事件 JSON(dataBase64)上交。
//! - 回调线程:每 peer 一条专用回调线程串行派发事件与
//!   媒体回调,不在 tokio 工作线程上调用壳代码——壳在
//!   回调里可安全调用本 ABI 的其它函数(如把 candidate
//!   转发给另一 peer 的 add_ice_candidate)。例外:不要在
//!   回调里对同一 peer 调 close/free(会等回调线程自己)。
//!
//! 诚实边界:
//! - 无 RTCP PLI/FIR 事件(契约未定义):对端请求关键帧
//!   时本层不通知壳,壳应周期发关键帧或在
//!   connectionState=connected/track 事件时发关键帧;
//!   i420 软编路径编码器自带约 4 秒关键帧兜底。
//! - 音频只协商 PCMU:对端只 offer Opus 时音频 m-line
//!   会被拒绝(视频/通道不受影响)。
//! - decodeVp8 依赖运行时 libvpx(见 [`crate::vpx`]);
//!   缺库时只交编码样本(kind=0)并经 error 事件说明,
//!   不假装解码。send_video_i420 缺库直接返回
//!   LLRTC_ERR_UNSUPPORTED。
//! - ICE restart、simulcast、Insertable Streams 未做。

use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use llcore::json::Value;
use llcore::remote_media::{QosPolicy, VideoCodec, VideoQos};
use llcore::remote_pipeline::{CapturedFrame, PayloadKind, PixelFormat};
use llcore::util::base64_encode;
use rtc::data_channel::RTCDataChannelInit;
use rtc::media::Sample;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use webrtc::data_channel::{DataChannel as WrtcDataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    register_default_interceptors, MediaEngine, PeerConnection, PeerConnectionBuilder,
    PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceCandidateInit, RTCIceGatheringState,
    RTCIceServer, RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription,
    Registry,
};
use webrtc::rtp_transceiver::RtpSender;

use crate::runtime::WebRtcRuntime;
use crate::video_track::{
    make_audio_track, make_video_track, Depacketizer, H264Depacketizer, RtpPacket, Vp8Depacketizer,
    Vp9Depacketizer,
};
use crate::vpx::{VpxDecoder, VpxEncoder};

/// 成功。
pub const LLRTC_OK: c_int = 0;
/// 空指针/长度/参数无效。
pub const LLRTC_ERR_ARG: c_int = -1;
/// 状态不允许(未协商、通道不存在、已关闭等)。
pub const LLRTC_ERR_STATE: c_int = -2;
/// WebRTC/IO 层失败,明细见 llrtc_last_error。
pub const LLRTC_ERR_IO: c_int = -3;
/// 不支持(codec 不符、libvpx 缺失等)。
pub const LLRTC_ERR_UNSUPPORTED: c_int = -4;
/// config JSON 等格式无效。
pub const LLRTC_ERR_FORMAT: c_int = -5;

type FfiResult<T> = std::result::Result<T, (c_int, String)>;

fn err<T>(code: c_int, msg: impl Into<String>) -> FfiResult<T> {
    Err((code, msg.into()))
}

thread_local! {
    static LAST_ERROR: std::cell::RefCell<CString> =
        std::cell::RefCell::new(CString::new("").unwrap());
}

fn set_last_error(msg: &str) {
    // 明细里若含 NUL(不应发生)截断到 NUL 前。
    let clean = msg.split('\0').next().unwrap_or("");
    LAST_ERROR.with(|e| {
        *e.borrow_mut() = CString::new(clean).unwrap_or_else(|_| CString::new("").unwrap());
    });
}

/// 把内部结果转成 C 返回码,失败时写 thread-local 明细。
fn finish<T>(r: FfiResult<T>) -> FfiResult<T> {
    if let Err((_, msg)) = &r {
        set_last_error(msg);
    }
    r
}

fn finish_code(r: FfiResult<()>) -> c_int {
    match finish(r) {
        Ok(()) => LLRTC_OK,
        Err((code, _)) => code,
    }
}

/// 全进程共享运行时(所有 FFI peer 共用)。
fn runtime() -> WebRtcRuntime {
    static RT: OnceLock<WebRtcRuntime> = OnceLock::new();
    RT.get_or_init(|| WebRtcRuntime::with_worker_threads(4).expect("llwebrtc runtime must start"))
        .clone()
}

// ---------------------------------------------------------------------
// 配置
// ---------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PeerConfig {
    ice_servers: Vec<RTCIceServer>,
    send_video_codec: Option<VideoCodec>,
    recv_video: bool,
    send_audio: bool,
    recv_audio: bool,
    data_channels: bool,
    decode_vp8: bool,
    udp_addr: Option<String>,
    tcp_addr: Option<String>,
    video_bitrate_bps: Option<u32>,
}

impl Default for PeerConfig {
    fn default() -> Self {
        PeerConfig {
            ice_servers: Vec::new(),
            send_video_codec: None,
            recv_video: false,
            send_audio: false,
            recv_audio: false,
            data_channels: false,
            decode_vp8: false,
            // 默认 UDP+ICE-TCP 双开:UDP 为主,TCP 兜底
            // 受限网络;壳可用 udpAddr/tcpAddr 覆盖(null 关)。
            udp_addr: Some("0.0.0.0:0".to_string()),
            tcp_addr: Some("0.0.0.0:0".to_string()),
            video_bitrate_bps: None,
        }
    }
}

fn parse_config(text: &str) -> FfiResult<PeerConfig> {
    let value = llcore::json::parse(text)
        .map_err(|e| (LLRTC_ERR_FORMAT, format!("config_json parse failed: {e:?}")))?;
    if !value.is_object() {
        return err(LLRTC_ERR_FORMAT, "config_json must be a JSON object");
    }
    let mut cfg = PeerConfig::default();
    let get_bool = |key: &str| -> FfiResult<Option<bool>> {
        match value.get(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => err(LLRTC_ERR_FORMAT, format!("config {key} must be a boolean")),
        }
    };
    if let Some(b) = get_bool("recvVideo")? {
        cfg.recv_video = b;
    }
    if let Some(b) = get_bool("sendAudio")? {
        cfg.send_audio = b;
    }
    if let Some(b) = get_bool("recvAudio")? {
        cfg.recv_audio = b;
    }
    if let Some(b) = get_bool("dataChannels")? {
        cfg.data_channels = b;
    }
    if let Some(b) = get_bool("decodeVp8")? {
        cfg.decode_vp8 = b;
    }
    if let Some(v) = value.get("sendVideoCodec") {
        let s = v.as_str().ok_or((
            LLRTC_ERR_FORMAT,
            "config sendVideoCodec must be a string".into(),
        ))?;
        cfg.send_video_codec = match s.to_ascii_lowercase().as_str() {
            "h264" => Some(VideoCodec::H264),
            "vp8" => Some(VideoCodec::Vp8),
            "vp9" => Some(VideoCodec::Vp9),
            "none" => None,
            other => {
                return err(
                    LLRTC_ERR_FORMAT,
                    format!("config sendVideoCodec unsupported: {other} (h264|vp8|vp9|none)"),
                )
            }
        };
    }
    if let Some(v) = value.get("iceServers") {
        let arr = v.as_array().ok_or((
            LLRTC_ERR_FORMAT,
            "config iceServers must be an array".into(),
        ))?;
        for entry in arr {
            if !entry.is_object() {
                return err(
                    LLRTC_ERR_FORMAT,
                    "config iceServers entry must be an object",
                );
            }
            let mut urls = Vec::new();
            match entry.get("urls") {
                Some(Value::Str(s)) => urls.push(s.clone()),
                Some(Value::Array(items)) => {
                    for item in items {
                        match item.as_str() {
                            Some(s) => urls.push(s.to_string()),
                            None => {
                                return err(
                                    LLRTC_ERR_FORMAT,
                                    "config iceServers urls must be strings",
                                )
                            }
                        }
                    }
                }
                _ => return err(LLRTC_ERR_FORMAT, "config iceServers entry missing urls"),
            }
            let username = entry
                .get("username")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let credential = entry
                .get("credential")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            cfg.ice_servers.push(RTCIceServer {
                urls,
                username,
                credential,
            });
        }
    }
    // 可选扩展字段(契约外,壳不传则用默认):绑定地址与
    // i420 软编码率。null 表示关闭该传输。
    for (key, slot) in [
        ("udpAddr", &mut cfg.udp_addr),
        ("tcpAddr", &mut cfg.tcp_addr),
    ] {
        match value.get(key) {
            None => {}
            Some(Value::Null) => *slot = None,
            Some(Value::Str(s)) => *slot = Some(s.clone()),
            Some(_) => {
                return err(
                    LLRTC_ERR_FORMAT,
                    format!("config {key} must be a string or null"),
                )
            }
        }
    }
    if let Some(v) = value.get("videoBitrateBps") {
        match v.as_i64() {
            Some(n) if n > 0 && n <= 100_000_000 => cfg.video_bitrate_bps = Some(n as u32),
            _ => {
                return err(
                    LLRTC_ERR_FORMAT,
                    "config videoBitrateBps must be a positive int",
                )
            }
        }
    }
    Ok(cfg)
}

// ---------------------------------------------------------------------
// 回调派发(专用线程串行)
// ---------------------------------------------------------------------

/// 事件回调:userdata 原样回传,event_json 为 NUL 结尾
/// UTF-8 JSON,仅在回调期间有效。
pub type LlrtcEventCb = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
/// 媒体回调:data 仅在回调期间有效。kind/codec 取值见头文件。
pub type LlrtcMediaCb = Option<
    unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int, c_int, i64, *const u8, usize),
>;

enum CallbackMsg {
    Event(String),
    Media {
        kind: c_int,
        codec: c_int,
        keyframe: c_int,
        width: c_int,
        height: c_int,
        timestamp_ms: i64,
        data: Vec<u8>,
    },
}

fn callback_thread(
    rx: Receiver<CallbackMsg>,
    event_cb: LlrtcEventCb,
    media_cb: LlrtcMediaCb,
    userdata: usize,
) {
    while let Ok(msg) = rx.recv() {
        match msg {
            CallbackMsg::Event(json) => {
                if let Some(cb) = event_cb {
                    if let Ok(cstr) = CString::new(json) {
                        unsafe { cb(userdata as *mut c_void, cstr.as_ptr()) };
                    }
                }
            }
            CallbackMsg::Media {
                kind,
                codec,
                keyframe,
                width,
                height,
                timestamp_ms,
                data,
            } => {
                if let Some(cb) = media_cb {
                    unsafe {
                        cb(
                            userdata as *mut c_void,
                            kind,
                            codec,
                            keyframe,
                            width,
                            height,
                            timestamp_ms,
                            data.as_ptr(),
                            data.len(),
                        )
                    };
                }
            }
        }
    }
}

// ---------------------------------------------------------------------
// 共享状态(handler/pump/同步 API 共用,不持有 PeerConnection)
// ---------------------------------------------------------------------

struct ChanSendState {
    open: bool,
    flushing: bool,
    closed: bool,
    pending: VecDeque<Vec<u8>>,
    pending_bytes: usize,
}

struct ChannelState {
    label: String,
    local: bool,
    dc: Arc<dyn WrtcDataChannel>,
    state: Mutex<ChanSendState>,
}

/// DataChannel 预开队列上限(字节),超限 send_data 报错。
const CHANNEL_PENDING_LIMIT: usize = 16 * 1024 * 1024;

struct Shared {
    config: PeerConfig,
    queue: Mutex<Option<Sender<CallbackMsg>>>,
    connection_state: Mutex<&'static str>,
    channels: Mutex<HashMap<String, Arc<ChannelState>>>,
    closed: AtomicBool,
    remote_description_set: AtomicBool,
    pending_ice: Mutex<Vec<RTCIceCandidateInit>>,
}

impl Shared {
    fn enqueue(&self, msg: CallbackMsg) {
        if let Some(tx) = self.queue.lock().unwrap().as_ref() {
            // 回调线程已退出(free 中)时发送失败,静默丢弃。
            let _ = tx.send(msg);
        }
    }
    fn event(&self, value: Value) {
        self.enqueue(CallbackMsg::Event(value.to_json()));
    }
    fn error_event(&self, message: &str) {
        self.event(Value::Object(vec![
            ("type".into(), Value::str("error")),
            ("message".into(), Value::str(message)),
        ]));
    }
    fn set_connection_state(&self, state: &'static str) {
        let changed = {
            let mut cur = self.connection_state.lock().unwrap();
            if *cur == state {
                false
            } else {
                *cur = state;
                true
            }
        };
        if changed {
            self.event(Value::Object(vec![
                ("type".into(), Value::str("connectionState")),
                ("state".into(), Value::str(state)),
            ]));
        }
    }
}

fn connection_state_str(state: RTCPeerConnectionState) -> &'static str {
    match state {
        RTCPeerConnectionState::New => "new",
        RTCPeerConnectionState::Connecting => "connecting",
        RTCPeerConnectionState::Connected => "connected",
        RTCPeerConnectionState::Disconnected => "disconnected",
        RTCPeerConnectionState::Failed => "failed",
        RTCPeerConnectionState::Closed => "closed",
        _ => "new",
    }
}

// ---------------------------------------------------------------------
// codec 偏好与 sample 写入
// ---------------------------------------------------------------------

fn codec_params(mime: &str, pt: u8, clock: u32, fmtp: &str) -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: mime.to_string(),
            clock_rate: clock,
            channels: 0,
            sdp_fmtp_line: fmtp.to_string(),
            rtcp_feedback: vec![],
        },
        payload_type: pt,
    }
}

/// 视频 codec 偏好:preferred(sendVideoCodec)排第一,其余
/// h264/vp8/vp9 按此序跟随,每主 codec 后跟其 RTX。
/// PT/fmtp 与 register_default_codecs 同口径。
fn video_codec_preferences(preferred: Option<VideoCodec>) -> Vec<RTCRtpCodecParameters> {
    let mut order = vec![VideoCodec::H264, VideoCodec::Vp8, VideoCodec::Vp9];
    if let Some(p) = preferred {
        order.retain(|c| *c != p);
        order.insert(0, p);
    }
    let mut out = Vec::new();
    for codec in order {
        let (mime, pt, fmtp) = match codec {
            VideoCodec::H264 => (
                "video/H264",
                102u8,
                "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f",
            ),
            VideoCodec::Vp8 => ("video/VP8", 96, ""),
            VideoCodec::Vp9 => ("video/VP9", 98, "profile-id=0"),
            _ => unreachable!(),
        };
        out.push(codec_params(mime, pt, 90_000, fmtp));
        out.push(codec_params(
            "video/rtx",
            pt + 1,
            90_000,
            &format!("apt={pt}"),
        ));
    }
    out
}

fn audio_codec_preferences() -> Vec<RTCRtpCodecParameters> {
    vec![codec_params("audio/PCMU", 0, 8_000, "")]
}

/// 一条本地轨的 sample 写入器(视频编码样本/音频 mu-law
/// 共用)。payload type 协商完成后从 sender 参数按 mime
/// 解析并缓存;协商未完成时写入报错(不拿别的 codec 的
/// PT 冒充)。
struct SampleWriter {
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    mime: &'static str,
    payload_type: Mutex<Option<u8>>,
}

impl SampleWriter {
    fn write(&self, data: Vec<u8>, duration: Duration) -> FfiResult<()> {
        // 先单独取缓存值再 match:直接 match lock 表达式会让
        // MutexGuard 活过整个 match,None 分支回写缓存时
        // 二次 lock 自死锁。
        let cached = *self.payload_type.lock().unwrap();
        let payload_type = match cached {
            Some(pt) => pt,
            None => {
                let sender = self.sender.clone();
                let mime = self.mime;
                let pt = runtime().block_on(async move {
                    let params = sender.get_parameters().await.ok()?;
                    params
                        .rtp_parameters
                        .codecs
                        .iter()
                        .find(|c| c.rtp_codec.mime_type.eq_ignore_ascii_case(mime))
                        .map(|c| c.payload_type)
                });
                match pt {
                    Some(pt) => {
                        *self.payload_type.lock().unwrap() = Some(pt);
                        pt
                    }
                    None => {
                        return err(
                            LLRTC_ERR_STATE,
                            format!("{} not negotiated yet (no payload type)", self.mime),
                        )
                    }
                }
            }
        };
        let track = self.track.clone();
        let ssrc = self.ssrc;
        let sample = Sample {
            data: Bytes::from(data),
            duration,
            ..Sample::new(std::time::Instant::now())
        };
        runtime()
            .block_on(async move {
                track
                    .sample_writer(ssrc, payload_type)
                    .write_sample(&sample)
                    .await
            })
            .map_err(|e| (LLRTC_ERR_IO, format!("write_sample {}: {e}", self.mime)))
    }
}

// ---------------------------------------------------------------------
// DataChannel pump 与预开队列
// ---------------------------------------------------------------------

fn kick_flush(shared: &Arc<Shared>, channel: &Arc<ChannelState>) {
    {
        let mut st = channel.state.lock().unwrap();
        if st.flushing || !st.open || st.closed || st.pending.is_empty() {
            return;
        }
        st.flushing = true;
    }
    let shared = shared.clone();
    let channel = channel.clone();
    runtime().spawn(async move {
        let mut retries = 0u32;
        loop {
            let next = {
                let mut st = channel.state.lock().unwrap();
                if st.closed {
                    st.pending.clear();
                    st.pending_bytes = 0;
                    st.flushing = false;
                    return;
                }
                match st.pending.pop_front() {
                    Some(data) => {
                        st.pending_bytes -= data.len();
                        data
                    }
                    None => {
                        st.flushing = false;
                        return;
                    }
                }
            };
            let len = next.len();
            match channel.dc.try_send(BytesMut::from(&next[..])).await {
                Ok(_) => retries = 0,
                Err(e) => {
                    // 背压(发送缓冲满)时短暂重试;持续失败
                    // (对端不读/通道已死)丢弃该条并经 error
                    // 事件说明,不无限积压。
                    retries += 1;
                    if retries > 100 {
                        shared.error_event(&format!(
                            "data channel {} send dropped after retries: {e}",
                            channel.label
                        ));
                        retries = 0;
                        continue;
                    }
                    {
                        let mut st = channel.state.lock().unwrap();
                        st.pending_bytes += len;
                        st.pending.push_front(next);
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    });
}

async fn data_channel_pump(shared: Arc<Shared>, channel: Arc<ChannelState>) {
    while let Some(event) = channel.dc.poll().await {
        match event {
            DataChannelEvent::OnOpen => {
                channel.state.lock().unwrap().open = true;
                kick_flush(&shared, &channel);
            }
            DataChannelEvent::OnMessage(msg) => {
                shared.event(Value::Object(vec![
                    ("type".into(), Value::str("dataChannel")),
                    ("label".into(), Value::str(channel.label.clone())),
                    ("dataBase64".into(), Value::str(base64_encode(&msg.data))),
                ]));
            }
            DataChannelEvent::OnClosing | DataChannelEvent::OnClose => {
                let mut st = channel.state.lock().unwrap();
                st.open = false;
                st.closed = true;
            }
            _ => {}
        }
    }
    let mut st = channel.state.lock().unwrap();
    st.open = false;
    st.closed = true;
}

/// 注册一条通道(本地创建或对端创建)并启动其事件泵。
/// 同 label 时本地通道优先作为 send_data 的发送通道;
/// 对端重复 label 通道仍泵消息(双 offer 场景)。
fn register_channel(
    shared: &Arc<Shared>,
    label: String,
    local: bool,
    dc: Arc<dyn WrtcDataChannel>,
) -> Arc<ChannelState> {
    let channel = Arc::new(ChannelState {
        label: label.clone(),
        local,
        dc,
        state: Mutex::new(ChanSendState {
            open: false,
            flushing: false,
            closed: false,
            pending: VecDeque::new(),
            pending_bytes: 0,
        }),
    });
    {
        let mut map = shared.channels.lock().unwrap();
        match map.get(&label) {
            Some(existing) if existing.local && !local => {}
            _ => {
                map.insert(label, channel.clone());
            }
        }
    }
    let shared2 = shared.clone();
    let channel2 = channel.clone();
    runtime().spawn(async move { data_channel_pump(shared2, channel2).await });
    channel
}

// ---------------------------------------------------------------------
// 音频:mu-law(G.711)与重采样
// ---------------------------------------------------------------------

fn mulaw_encode(sample: i16) -> u8 {
    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32635;
    let mut pcm = sample as i32;
    let sign = if pcm < 0 {
        pcm = -pcm;
        0x80
    } else {
        0
    };
    if pcm > CLIP {
        pcm = CLIP;
    }
    pcm += BIAS;
    let mut exponent = 7;
    let mut mask = 0x4000;
    while exponent > 0 && pcm & mask == 0 {
        exponent -= 1;
        mask >>= 1;
    }
    let mantissa = (pcm >> (exponent + 3)) & 0x0f;
    !(sign | (exponent << 4) | mantissa) as u8
}

fn mulaw_decode(byte: u8) -> i16 {
    let b = !byte;
    let sign = b & 0x80;
    let exponent = ((b >> 4) & 0x07) as i32;
    let mantissa = (b & 0x0f) as i32;
    let mut sample = ((mantissa << 3) + 0x84) << exponent;
    sample -= 0x84;
    if sign != 0 {
        -sample as i16
    } else {
        sample as i16
    }
}

/// 单声道 PCM16 重采样:降采样用窗口平均(兼作简易
/// 抗混叠),升采样线性插值。16k→8k 即相邻两样本平均。
fn resample_pcm16(input: &[i16], from_rate: u32, to_rate: u32) -> Vec<i16> {
    if input.is_empty() || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return input.to_vec();
    }
    let out_len = ((input.len() as u64 * to_rate as u64) / from_rate as u64).max(1) as usize;
    let ratio = from_rate as f64 / to_rate as f64;
    let mut out = Vec::with_capacity(out_len);
    if ratio > 1.0 {
        for i in 0..out_len {
            let start = (i as f64 * ratio) as usize;
            let end = (((i + 1) as f64 * ratio) as usize).min(input.len());
            if start >= end {
                out.push(input[start.min(input.len() - 1)]);
            } else {
                let sum: i64 = input[start..end].iter().map(|&s| s as i64).sum();
                out.push((sum / (end - start) as i64) as i16);
            }
        }
    } else {
        for i in 0..out_len {
            let pos = i as f64 * ratio;
            let idx = pos as usize;
            let frac = pos - idx as f64;
            let a = input[idx.min(input.len() - 1)] as f64;
            let b = input[(idx + 1).min(input.len() - 1)] as f64;
            out.push((a + (b - a) * frac).round() as i16);
        }
    }
    out
}

// ---------------------------------------------------------------------
// 码流关键帧/尺寸解析(best-effort,失败返回 0 尺寸)
// ---------------------------------------------------------------------

fn vp8_keyframe_and_dims(frame: &[u8]) -> (bool, u32, u32) {
    if frame.is_empty() {
        return (false, 0, 0);
    }
    let keyframe = frame[0] & 1 == 0;
    if keyframe && frame.len() >= 10 && frame[3..6] == [0x9d, 0x01, 0x2a] {
        let w = (u16::from_le_bytes([frame[6], frame[7]]) & 0x3fff) as u32;
        let h = (u16::from_le_bytes([frame[8], frame[9]]) & 0x3fff) as u32;
        (true, w, h)
    } else {
        (keyframe, 0, 0)
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    fn bit(&mut self) -> Option<u32> {
        if self.pos >= self.data.len() * 8 {
            return None;
        }
        let b = (self.data[self.pos / 8] >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        Some(b as u32)
    }
    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            Some(0)
        } else {
            Some((1u32 << zeros) - 1 + self.bits(zeros)?)
        }
    }
    fn se(&mut self) -> Option<i32> {
        let v = self.ue()? as i32;
        Some(if v % 2 == 0 { -(v / 2) } else { (v + 1) / 2 })
    }
}

/// VP9 uncompressed header:关键帧判定 + 尺寸(关键帧)。
fn vp9_keyframe_and_dims(frame: &[u8]) -> (bool, u32, u32) {
    let mut r = BitReader {
        data: frame,
        pos: 0,
    };
    let parse = |r: &mut BitReader| -> Option<(bool, u32, u32)> {
        if r.bits(2)? != 2 {
            return None; // frame_marker
        }
        let profile_low = r.bit()?;
        let profile_high = r.bit()?;
        let profile = (profile_high << 1) | profile_low;
        if profile == 3 && r.bit()? != 0 {
            return None; // reserved_zero
        }
        if r.bit()? != 0 {
            return Some((false, 0, 0)); // show_existing_frame
        }
        let keyframe = r.bit()? == 0;
        r.bit()?; // show_frame
        r.bit()?; // error_resilient_mode
        if !keyframe {
            return Some((false, 0, 0));
        }
        // frame_sync_code
        if r.bits(8)? != 0x49 || r.bits(8)? != 0x83 || r.bits(8)? != 0x42 {
            return None;
        }
        // color_config
        if profile >= 2 {
            r.bit()?; // ten_or_twelve_bit
        }
        let color_space = r.bits(3)?;
        if color_space != 7 {
            r.bit()?; // color_range
            if profile == 1 || profile == 3 {
                r.bit()?; // subsampling_x
                r.bit()?; // subsampling_y
                r.bit()?; // reserved_zero
            }
        } else if profile == 1 || profile == 3 {
            r.bit()?; // reserved_zero
        } else {
            return None;
        }
        let w = r.bits(16)? + 1;
        let h = r.bits(16)? + 1;
        Some((true, w, h))
    };
    parse(&mut r).unwrap_or((false, 0, 0))
}

/// H264 SPS(NAL 含 header 字节,不含起始码)→ 尺寸。
fn h264_sps_dims(nal: &[u8]) -> Option<(u32, u32)> {
    if nal.len() < 4 || nal[0] & 0x1f != 7 {
        return None;
    }
    // RBSP 去防竞争字节 00 00 03 -> 00 00。
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zeros = 0usize;
    for &b in &nal[1..] {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    if rbsp.len() < 3 {
        return None;
    }
    let profile = rbsp[0];
    let mut r = BitReader {
        data: &rbsp[3..],
        pos: 0,
    };
    r.ue()?; // seq_parameter_set_id
    let mut chroma_format = 1u32;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format = r.ue()?;
        if chroma_format == 3 {
            r.bit()?; // separate_colour_plane_flag
        }
        r.ue()?; // bit_depth_luma_minus8
        r.ue()?; // bit_depth_chroma_minus8
        r.bit()?; // qpprime_y_zero_transform_bypass_flag
        if r.bit()? != 0 {
            return None; // seq_scaling_matrix_present:不解析
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        // pic_order_cnt_type
        0 => {
            r.ue()?;
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            let n = r.ue()?;
            for _ in 0..n.min(256) {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.ue()? + 1;
    let height_map = r.ue()? + 1;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        r.bit()?; // mb_adaptive_frame_field_flag
    }
    r.bit()?; // direct_8x8_inference_flag
    let (mut crop_x, mut crop_y) = (0u32, 0u32);
    if r.bit()? != 0 {
        // frame_cropping_flag
        let (left, right, top, bottom) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        // 4:2:0(chroma_format=1)裁剪单位;其余格式近似。
        let (unit_x, unit_y) = if chroma_format == 1 {
            (2, 2 * (2 - frame_mbs_only))
        } else {
            (1, 2 - frame_mbs_only)
        };
        crop_x = (left + right) * unit_x;
        crop_y = (top + bottom) * unit_y;
    }
    let w = width_mbs * 16;
    let h = (2 - frame_mbs_only) * height_map * 16;
    if w <= crop_x || h <= crop_y || w > 16384 || h > 16384 {
        return None;
    }
    Some((w - crop_x, h - crop_y))
}

/// Annex-B AU 里找 SPS 并解析尺寸。
fn h264_au_dims(au: &[u8]) -> Option<(u32, u32)> {
    let mut i = 0usize;
    while i + 4 < au.len() {
        if au[i..i + 4] == [0, 0, 0, 1] {
            let start = i + 4;
            if start < au.len() && au[start] & 0x1f == 7 {
                let mut end = au.len();
                let mut j = start;
                while j + 4 <= au.len() {
                    if au[j..j + 4] == [0, 0, 0, 1] {
                        end = j;
                        break;
                    }
                    j += 1;
                }
                return h264_sps_dims(&au[start..end]);
            }
            i = start;
        } else {
            i += 1;
        }
    }
    None
}

// ---------------------------------------------------------------------
// 远端轨泵:depacketize → media 回调
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteCodec {
    H264,
    Vp8,
    Vp9,
    Pcmu,
    Unsupported,
}

impl RemoteCodec {
    fn from_mime(mime: &str) -> (Self, String) {
        let lower = mime.to_ascii_lowercase();
        let name = lower
            .split('/')
            .nth(1)
            .unwrap_or(lower.as_str())
            .to_string();
        let codec = match lower.as_str() {
            "video/h264" => RemoteCodec::H264,
            "video/vp8" => RemoteCodec::Vp8,
            "video/vp9" => RemoteCodec::Vp9,
            "audio/pcmu" => RemoteCodec::Pcmu,
            _ => RemoteCodec::Unsupported,
        };
        (codec, name)
    }
    /// media 回调 codec 编号(kind=0/2 用;音频 kind=1 恒 0)。
    fn media_id(self) -> c_int {
        match self {
            RemoteCodec::H264 => 0,
            RemoteCodec::Vp8 => 1,
            RemoteCodec::Vp9 => 2,
            RemoteCodec::Pcmu => 3,
            RemoteCodec::Unsupported => -1,
        }
    }
}

enum VideoDepacketizer {
    H264(H264Depacketizer),
    Vp8(Vp8Depacketizer),
    Vp9(Vp9Depacketizer),
}

impl VideoDepacketizer {
    fn new(codec: RemoteCodec) -> Option<Self> {
        match codec {
            RemoteCodec::H264 => Some(VideoDepacketizer::H264(H264Depacketizer::new())),
            RemoteCodec::Vp8 => Some(VideoDepacketizer::Vp8(Vp8Depacketizer::new())),
            RemoteCodec::Vp9 => Some(VideoDepacketizer::Vp9(Vp9Depacketizer::new())),
            _ => None,
        }
    }
    /// 返回 (完整帧, 是否关键帧)。
    fn push(&mut self, packet: &RtpPacket) -> Option<(Vec<u8>, bool)> {
        match self {
            VideoDepacketizer::H264(d) => {
                let au = d.push(packet).ok()??;
                Some((au, d.last_frame_keyframe()))
            }
            VideoDepacketizer::Vp8(d) => {
                let frame = d.push(packet).ok()??;
                let (keyframe, _, _) = vp8_keyframe_and_dims(&frame);
                Some((frame, keyframe))
            }
            VideoDepacketizer::Vp9(d) => {
                let frame = d.push(packet).ok()??;
                let (keyframe, _, _) = vp9_keyframe_and_dims(&frame);
                Some((frame, keyframe))
            }
        }
    }
}

async fn remote_track_pump(shared: Arc<Shared>, track: Arc<dyn TrackRemote>) {
    let kind = track.kind().await;
    let is_video = kind == RtpCodecKind::Video;
    let enabled = if is_video {
        shared.config.recv_video
    } else {
        shared.config.recv_audio
    };
    let mut codec: Option<RemoteCodec> = None;
    let mut codec_name = String::new();
    let mut current_pt: Option<u8> = None;
    let mut depacketizer: Option<VideoDepacketizer> = None;
    let mut decoder: Option<VpxDecoder> = None;
    let mut decoder_failed = false;
    let mut track_event_sent = false;
    let mut last_dims = (0u32, 0u32);
    // RTP timestamp 扩展(回绕处理)与相对毫秒基准。
    let mut prev_ts: Option<u32> = None;
    let mut ext_ts: i64 = 0;
    let mut base_ext_ts: Option<i64> = None;

    while let Some(event) = track.poll().await {
        let packet = match event {
            TrackRemoteEvent::OnRtpPacket(p) => p,
            _ => continue,
        };
        if !enabled {
            continue; // 排空队列防背压,不上交
        }
        let pt = packet.header.payload_type;
        if codec.is_none() || current_pt != Some(pt) {
            // 按 SSRC 查协商 codec(PT 由对端 SDP 决定,
            // 不能假设固定值);查不到先丢包等下一包重试。
            let mime = match track.codec(packet.header.ssrc).await {
                Some(c) if !c.mime_type.is_empty() => Some(c.mime_type),
                _ => track
                    .codings()
                    .await
                    .into_iter()
                    .map(|c| c.codec.mime_type)
                    .find(|m| !m.is_empty()),
            };
            let Some(mime) = mime else { continue };
            if mime.eq_ignore_ascii_case("video/rtx") {
                continue; // RTX 应已被 interceptor 还原,残留直接丢
            }
            let (new_codec, name) = RemoteCodec::from_mime(&mime);
            if codec != Some(new_codec) {
                codec = Some(new_codec);
                codec_name = name;
                depacketizer = VideoDepacketizer::new(new_codec);
                decoder = None;
                decoder_failed = false;
                last_dims = (0, 0);
            }
            current_pt = Some(pt);
            if !track_event_sent {
                track_event_sent = true;
                shared.event(Value::Object(vec![
                    ("type".into(), Value::str("track")),
                    (
                        "kind".into(),
                        Value::str(if is_video { "video" } else { "audio" }),
                    ),
                    ("codec".into(), Value::str(codec_name.clone())),
                ]));
            }
        }
        let Some(codec) = codec else { continue };

        // 相对时间戳(ms):以本轨首包为 0。
        let ts = packet.header.timestamp;
        match prev_ts {
            None => {
                ext_ts = ts as i64;
                base_ext_ts = Some(ext_ts);
            }
            Some(prev) => {
                ext_ts += ts.wrapping_sub(prev) as i32 as i64;
            }
        }
        prev_ts = Some(ts);
        let clock = if is_video { 90 } else { 8 }; // 每毫秒 tick 数
        let timestamp_ms = (ext_ts - base_ext_ts.unwrap_or(ext_ts)) / clock;

        if !is_video {
            if codec != RemoteCodec::Pcmu {
                continue;
            }
            let pcm8k: Vec<i16> = packet.payload.iter().map(|&b| mulaw_decode(b)).collect();
            let pcm16k = resample_pcm16(&pcm8k, 8_000, 16_000);
            let mut data = Vec::with_capacity(pcm16k.len() * 2);
            for s in pcm16k {
                data.extend_from_slice(&s.to_le_bytes());
            }
            shared.enqueue(CallbackMsg::Media {
                kind: 1,
                codec: 0,
                keyframe: 0,
                width: 0,
                height: 0,
                timestamp_ms,
                data,
            });
            continue;
        }

        let Some(dep) = depacketizer.as_mut() else {
            continue;
        };
        let rtp_packet = RtpPacket {
            payload: packet.payload.to_vec(),
            marker: packet.header.marker,
            timestamp: ts,
            sequence_number: packet.header.sequence_number,
            payload_type: pt,
        };
        let Some((frame, keyframe)) = dep.push(&rtp_packet) else {
            continue;
        };
        let dims = match codec {
            RemoteCodec::H264 => h264_au_dims(&frame),
            RemoteCodec::Vp8 => {
                let (_, w, h) = vp8_keyframe_and_dims(&frame);
                if w > 0 {
                    Some((w, h))
                } else {
                    None
                }
            }
            RemoteCodec::Vp9 => {
                let (_, w, h) = vp9_keyframe_and_dims(&frame);
                if w > 0 {
                    Some((w, h))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(d) = dims {
            last_dims = d;
        }
        shared.enqueue(CallbackMsg::Media {
            kind: 0,
            codec: codec.media_id(),
            keyframe: keyframe as c_int,
            width: last_dims.0 as c_int,
            height: last_dims.1 as c_int,
            timestamp_ms,
            data: frame.clone(),
        });

        // decodeVp8:VP8/VP9 软解出 I420(kind=2)。
        if shared.config.decode_vp8 && matches!(codec, RemoteCodec::Vp8 | RemoteCodec::Vp9) {
            if decoder.is_none() && !decoder_failed {
                let vcodec = if codec == RemoteCodec::Vp8 {
                    VideoCodec::Vp8
                } else {
                    VideoCodec::Vp9
                };
                match VpxDecoder::new(vcodec) {
                    Ok(d) => decoder = Some(d),
                    Err(e) => {
                        decoder_failed = true;
                        shared.error_event(&format!(
                            "decodeVp8 unavailable, delivering encoded samples only: {e:?}"
                        ));
                    }
                }
            }
            if let Some(dec) = decoder.as_mut() {
                match dec.decode(&frame) {
                    Ok(frames) => {
                        for f in frames {
                            let mut i420 = Vec::with_capacity(f.y.len() + f.u.len() + f.v.len());
                            i420.extend_from_slice(&f.y);
                            i420.extend_from_slice(&f.u);
                            i420.extend_from_slice(&f.v);
                            shared.enqueue(CallbackMsg::Media {
                                kind: 2,
                                codec: codec.media_id(),
                                keyframe: keyframe as c_int,
                                width: f.width as c_int,
                                height: f.height as c_int,
                                timestamp_ms,
                                data: i420,
                            });
                        }
                    }
                    Err(_) => {
                        // 参考帧缺失/码流损坏:等下一关键帧,
                        // 不逐帧刷 error 事件。
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------
// PeerConnection 事件 handler
// ---------------------------------------------------------------------

struct Handler {
    shared: Arc<Shared>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            let mid = match init.sdp_mid.as_deref() {
                Some(m) if !m.is_empty() => Value::str(m),
                _ => Value::Null,
            };
            let index = match init.sdp_mline_index {
                Some(i) => Value::int(i as i64),
                None => Value::Null,
            };
            self.shared.event(Value::Object(vec![
                ("type".into(), Value::str("iceCandidate")),
                ("candidate".into(), Value::str(init.candidate)),
                ("sdpMid".into(), mid),
                ("sdpMLineIndex".into(), index),
            ]));
        }
    }
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.shared.event(Value::Object(vec![(
                "type".into(),
                Value::str("iceComplete"),
            )]));
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        self.shared
            .set_connection_state(connection_state_str(state));
    }
    async fn on_data_channel(&self, data_channel: Arc<dyn WrtcDataChannel>) {
        let label = data_channel.label().await.unwrap_or_default();
        register_channel(&self.shared, label, false, data_channel);
    }
    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let shared = self.shared.clone();
        // 立即起泵:首帧(关键帧)可能紧随 on_track 到达,
        // 延迟接管会丢帧。
        tokio::spawn(async move { remote_track_pump(shared, track).await });
    }
}

// ---------------------------------------------------------------------
// Peer 本体
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Undecided,
    Offerer,
    Answerer,
}

/// 不透明 peer 句柄(C 侧 `llrtc_peer_t`)。
pub struct LlrtcPeer {
    shared: Arc<Shared>,
    pc: Arc<dyn PeerConnection>,
    video_writer: Option<SampleWriter>,
    audio_writer: Option<SampleWriter>,
    role: Mutex<Role>,
    channels_created: AtomicBool,
    vpx_encoder: Mutex<Option<VpxEncoder>>,
    encode_sequence: Mutex<u64>,
    /// 待凑满 20ms 的 mu-law 字节。
    pending_mulaw: Mutex<Vec<u8>>,
    callback_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    callback_thread_id: std::thread::ThreadId,
}

fn webrtc_err<T>(r: std::result::Result<T, webrtc::error::Error>, what: &str) -> FfiResult<T> {
    r.map_err(|e| (LLRTC_ERR_IO, format!("{what}: {e}")))
}

impl LlrtcPeer {
    fn create(
        config: PeerConfig,
        event_cb: LlrtcEventCb,
        media_cb: LlrtcMediaCb,
        userdata: usize,
    ) -> FfiResult<Box<LlrtcPeer>> {
        let (tx, rx) = std::sync::mpsc::channel::<CallbackMsg>();
        let shared = Arc::new(Shared {
            config: config.clone(),
            queue: Mutex::new(Some(tx)),
            connection_state: Mutex::new("new"),
            channels: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            remote_description_set: AtomicBool::new(false),
            pending_ice: Mutex::new(Vec::new()),
        });
        let callback_thread = std::thread::Builder::new()
            .name("llrtc-callback".to_string())
            .spawn(move || callback_thread(rx, event_cb, media_cb, userdata))
            .map_err(|e| (LLRTC_ERR_IO, format!("spawn callback thread: {e}")))?;
        let callback_thread_id = callback_thread.thread().id();

        let rt = runtime();
        let handler = Arc::new(Handler {
            shared: shared.clone(),
        });
        let pc = webrtc_err(
            rt.block_on(async move {
                let mut media_engine = MediaEngine::default();
                media_engine.register_default_codecs()?;
                let registry = register_default_interceptors(Registry::new(), &mut media_engine)?;
                let rtc_config = RTCConfigurationBuilder::new()
                    .with_ice_servers(config.ice_servers.clone())
                    .build();
                let mut builder = PeerConnectionBuilder::new()
                    .with_configuration(rtc_config)
                    .with_media_engine(media_engine)
                    .with_interceptor_registry(registry)
                    .with_handler(handler)
                    .with_data_channel_send_buffer_limit(2 * 1024 * 1024);
                match &config.udp_addr {
                    Some(addr) => builder = builder.with_udp_addrs(vec![addr.clone()]),
                    None => builder = builder.with_udp_addrs(Vec::<String>::new()),
                }
                if let Some(addr) = &config.tcp_addr {
                    builder = builder.with_tcp_addrs(vec![addr.clone()]);
                }
                builder.build().await
            }),
            "create peer connection",
        )?;
        let pc: Arc<dyn PeerConnection> = Arc::new(pc);

        // 视频轨/收发器:发送 codec 偏好排第一;纯接收用
        // recvonly transceiver 占 m-line。
        let video_writer = match (config.send_video_codec, config.recv_video) {
            (Some(codec), recv) => {
                let (track, ssrc) = webrtc_err(make_video_track(codec), "make video track")?;
                let direction = if recv {
                    RTCRtpTransceiverDirection::Sendrecv
                } else {
                    RTCRtpTransceiverDirection::Sendonly
                };
                let writer = Self::add_send_track(
                    &pc,
                    track,
                    ssrc,
                    direction,
                    video_codec_preferences(Some(codec)),
                    crate::capability::mime_type(codec),
                )?;
                Some(writer)
            }
            (None, true) => {
                Self::add_recvonly(&pc, RtpCodecKind::Video, video_codec_preferences(None))?;
                None
            }
            (None, false) => None,
        };
        // 音频轨:恒 PCMU。
        let audio_writer = match (config.send_audio, config.recv_audio) {
            (true, recv) => {
                let (track, ssrc) = webrtc_err(make_audio_track(), "make audio track")?;
                let direction = if recv {
                    RTCRtpTransceiverDirection::Sendrecv
                } else {
                    RTCRtpTransceiverDirection::Sendonly
                };
                Some(Self::add_send_track(
                    &pc,
                    track,
                    ssrc,
                    direction,
                    audio_codec_preferences(),
                    "audio/PCMU",
                )?)
            }
            (false, true) => {
                Self::add_recvonly(&pc, RtpCodecKind::Audio, audio_codec_preferences())?;
                None
            }
            (false, false) => None,
        };

        Ok(Box::new(LlrtcPeer {
            shared,
            pc,
            video_writer,
            audio_writer,
            role: Mutex::new(Role::Undecided),
            channels_created: AtomicBool::new(false),
            vpx_encoder: Mutex::new(None),
            encode_sequence: Mutex::new(0),
            pending_mulaw: Mutex::new(Vec::new()),
            callback_thread: Mutex::new(Some(callback_thread)),
            callback_thread_id,
        }))
    }

    fn add_send_track(
        pc: &Arc<dyn PeerConnection>,
        track: Arc<TrackLocalStaticSample>,
        ssrc: u32,
        direction: RTCRtpTransceiverDirection,
        preferences: Vec<RTCRtpCodecParameters>,
        mime: &'static str,
    ) -> FfiResult<SampleWriter> {
        let pc2 = pc.clone();
        let track_dyn = track.clone() as Arc<dyn TrackLocal>;
        let sender = webrtc_err(
            runtime().block_on(async move {
                let transceiver = pc2
                    .add_transceiver_from_track(
                        track_dyn,
                        Some(RTCRtpTransceiverInit {
                            direction,
                            streams: vec![],
                            send_encodings: vec![],
                        }),
                    )
                    .await?;
                transceiver.set_codec_preferences(preferences).await?;
                transceiver
                    .sender()
                    .await?
                    .ok_or(webrtc::error::Error::ErrConnectionClosed)
            }),
            "add send track",
        )?;
        Ok(SampleWriter {
            track,
            sender,
            ssrc,
            mime,
            payload_type: Mutex::new(None),
        })
    }

    fn add_recvonly(
        pc: &Arc<dyn PeerConnection>,
        kind: RtpCodecKind,
        preferences: Vec<RTCRtpCodecParameters>,
    ) -> FfiResult<()> {
        let pc2 = pc.clone();
        webrtc_err(
            runtime().block_on(async move {
                let transceiver = pc2
                    .add_transceiver_from_kind(
                        kind,
                        Some(RTCRtpTransceiverInit {
                            direction: RTCRtpTransceiverDirection::Recvonly,
                            streams: vec![],
                            send_encodings: vec![],
                        }),
                    )
                    .await?;
                transceiver.set_codec_preferences(preferences).await
            }),
            "add recvonly transceiver",
        )
    }

    fn check_open(&self) -> FfiResult<()> {
        if self.shared.closed.load(Ordering::SeqCst) {
            err(LLRTC_ERR_STATE, "peer is closed")
        } else {
            Ok(())
        }
    }

    /// offerer 侧建 ll-input/ll-pointer(仅一次)。
    fn ensure_data_channels(&self) -> FfiResult<()> {
        if !self.shared.config.data_channels || self.channels_created.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        for (label, init) in [
            (
                "ll-input",
                RTCDataChannelInit {
                    ordered: true,
                    max_retransmits: None,
                    max_packet_life_time: None,
                    ..Default::default()
                },
            ),
            (
                "ll-pointer",
                RTCDataChannelInit {
                    ordered: false,
                    max_retransmits: Some(0),
                    max_packet_life_time: None,
                    ..Default::default()
                },
            ),
        ] {
            let pc = self.pc.clone();
            let dc = webrtc_err(
                runtime().block_on(async move { pc.create_data_channel(label, Some(init)).await }),
                "create data channel",
            )?;
            register_channel(&self.shared, label.to_string(), true, dc);
        }
        Ok(())
    }

    fn create_offer(&self) -> FfiResult<String> {
        self.check_open()?;
        self.ensure_data_channels()?;
        {
            let mut role = self.role.lock().unwrap();
            if *role == Role::Undecided {
                *role = Role::Offerer;
            }
        }
        let pc = self.pc.clone();
        let offer = webrtc_err(
            runtime().block_on(async move { pc.create_offer(None).await }),
            "create offer",
        )?;
        let sdp = offer.sdp.clone();
        let pc = self.pc.clone();
        webrtc_err(
            runtime().block_on(async move { pc.set_local_description(offer).await }),
            "set local description (offer)",
        )?;
        Ok(sdp)
    }

    fn create_answer(&self) -> FfiResult<String> {
        self.check_open()?;
        if *self.role.lock().unwrap() != Role::Answerer
            || !self.shared.remote_description_set.load(Ordering::SeqCst)
        {
            return err(
                LLRTC_ERR_STATE,
                "create_answer before set_remote_description(offer)",
            );
        }
        let pc = self.pc.clone();
        let answer = webrtc_err(
            runtime().block_on(async move { pc.create_answer(None).await }),
            "create answer",
        )?;
        let sdp = answer.sdp.clone();
        let pc = self.pc.clone();
        webrtc_err(
            runtime().block_on(async move { pc.set_local_description(answer).await }),
            "set local description (answer)",
        )?;
        Ok(sdp)
    }

    fn set_remote_description(&self, sdp: &str, is_offer: bool) -> FfiResult<()> {
        self.check_open()?;
        let desc = if is_offer {
            RTCSessionDescription::offer(sdp.to_string())
        } else {
            RTCSessionDescription::answer(sdp.to_string())
        };
        let desc = webrtc_err(desc, "parse remote description")?;
        let pc = self.pc.clone();
        webrtc_err(
            runtime().block_on(async move { pc.set_remote_description(desc).await }),
            "set remote description",
        )?;
        if is_offer {
            let mut role = self.role.lock().unwrap();
            if *role == Role::Undecided {
                *role = Role::Answerer;
            }
        }
        self.shared
            .remote_description_set
            .store(true, Ordering::SeqCst);
        // 冲刷 remote description 之前排队的 trickle candidate。
        let pending: Vec<_> = std::mem::take(&mut *self.shared.pending_ice.lock().unwrap());
        let mut failures = 0usize;
        let mut last = String::new();
        for candidate in pending {
            let pc = self.pc.clone();
            if let Err(e) = runtime().block_on(async move { pc.add_ice_candidate(candidate).await })
            {
                failures += 1;
                last = e.to_string();
            }
        }
        if failures > 0 {
            // candidate 有冗余,单个失败不致命:记录明细但
            // 不让 set_remote_description 整体失败。
            set_last_error(&format!(
                "remote description set; {failures} queued ICE candidate(s) rejected, last: {last}"
            ));
        }
        Ok(())
    }

    fn add_ice_candidate(&self, init: RTCIceCandidateInit) -> FfiResult<()> {
        self.check_open()?;
        if !self.shared.remote_description_set.load(Ordering::SeqCst) {
            self.shared.pending_ice.lock().unwrap().push(init);
            return Ok(());
        }
        let pc = self.pc.clone();
        webrtc_err(
            runtime().block_on(async move { pc.add_ice_candidate(init).await }),
            "add ice candidate",
        )
    }

    fn send_video(&self, codec: c_int, data: &[u8], duration_ms: u32) -> FfiResult<()> {
        self.check_open()?;
        let want = match codec {
            0 => VideoCodec::H264,
            1 => VideoCodec::Vp8,
            2 => VideoCodec::Vp9,
            _ => {
                return err(
                    LLRTC_ERR_ARG,
                    format!("send_video codec {codec} invalid (0=h264 1=vp8 2=vp9)"),
                )
            }
        };
        match self.shared.config.send_video_codec {
            Some(configured) if configured == want => {}
            Some(configured) => {
                return err(
                    LLRTC_ERR_UNSUPPORTED,
                    format!(
                        "send_video codec {} does not match configured sendVideoCodec {}",
                        want.as_str(),
                        configured.as_str()
                    ),
                )
            }
            None => {
                return err(
                    LLRTC_ERR_STATE,
                    "send_video but sendVideoCodec is none (no send track)",
                )
            }
        }
        let writer = self
            .video_writer
            .as_ref()
            .ok_or((LLRTC_ERR_STATE, "no video send track".into()))?;
        let duration = Duration::from_millis(if duration_ms == 0 {
            33
        } else {
            duration_ms as u64
        });
        writer.write(data.to_vec(), duration)
    }

    fn send_video_i420(
        &self,
        data: &[u8],
        width: u32,
        height: u32,
        duration_ms: u32,
    ) -> FfiResult<()> {
        self.check_open()?;
        let codec = match self.shared.config.send_video_codec {
            Some(c @ (VideoCodec::Vp8 | VideoCodec::Vp9)) => c,
            Some(VideoCodec::H264) => {
                return err(
                    LLRTC_ERR_UNSUPPORTED,
                    "send_video_i420 soft-encodes VP8/VP9 only; sendVideoCodec is h264 \
                     (use platform encoder + llrtc_peer_send_video)",
                )
            }
            _ => {
                return err(
                    LLRTC_ERR_STATE,
                    "send_video_i420 but sendVideoCodec is none (no send track)",
                )
            }
        };
        if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
            return err(
                LLRTC_ERR_ARG,
                format!("i420 dimensions must be positive and even, got {width}x{height}"),
            );
        }
        let need = (width as usize) * (height as usize) * 3 / 2;
        if data.len() < need {
            return err(
                LLRTC_ERR_ARG,
                format!(
                    "i420 data {} bytes < required {need} for {width}x{height}",
                    data.len()
                ),
            );
        }
        // I420 -> NV12(UV 交织),喂 VpxEncoder 的 NV12 入口。
        let (w, h) = (width as usize, height as usize);
        let mut nv12 = Vec::with_capacity(need);
        nv12.extend_from_slice(&data[..w * h]);
        let u_plane = &data[w * h..w * h + w * h / 4];
        let v_plane = &data[w * h + w * h / 4..need];
        for i in 0..w * h / 4 {
            nv12.push(u_plane[i]);
            nv12.push(v_plane[i]);
        }
        let fps = if duration_ms == 0 {
            30
        } else {
            (1000 / duration_ms).clamp(1, 120)
        };
        let bitrate =
            self.shared.config.video_bitrate_bps.unwrap_or_else(|| {
                (VideoQos::ceiling_bps(codec, width, height, fps) / 2).max(100_000)
            });
        let encoded = {
            let mut slot = self.vpx_encoder.lock().unwrap();
            if slot.is_none() {
                match VpxEncoder::new(codec) {
                    Ok(enc) => *slot = Some(enc),
                    Err(e) => {
                        return err(
                            LLRTC_ERR_UNSUPPORTED,
                            format!("libvpx unavailable for i420 soft encode: {e:?}"),
                        )
                    }
                }
            }
            let enc = slot.as_mut().unwrap();
            let sequence = {
                let mut seq = self.encode_sequence.lock().unwrap();
                *seq += 1;
                *seq
            };
            let frame = CapturedFrame {
                display_id: 0,
                width,
                height,
                stride: width,
                format: PixelFormat::Nv12,
                timestamp_ms: sequence as i64 * duration_ms.max(1) as i64,
                sequence,
                changed_permille: 200,
                data: nv12,
            };
            let policy = QosPolicy {
                bitrate_bps: bitrate,
                fps,
                scale_divisor: 1,
                force_keyframe: false,
            };
            use llcore::remote_pipeline::VideoEncoder;
            enc.encode(&frame, &policy, false)
                .map_err(|e| (LLRTC_ERR_IO, format!("libvpx encode: {e:?}")))?
        };
        match encoded {
            Some(frame) => {
                debug_assert_eq!(frame.payload_kind, PayloadKind::Bitstream(codec));
                let writer = self
                    .video_writer
                    .as_ref()
                    .ok_or((LLRTC_ERR_STATE, "no video send track".into()))?;
                let duration = Duration::from_millis(if duration_ms == 0 {
                    33
                } else {
                    duration_ms as u64
                });
                writer.write(frame.payload, duration)
            }
            // 编码器缓冲/丢帧:帧已接受,无样本产出。
            None => Ok(()),
        }
    }

    fn send_audio_pcm16(&self, samples: &[i16], sample_rate: u32) -> FfiResult<()> {
        self.check_open()?;
        if !self.shared.config.send_audio {
            return err(LLRTC_ERR_STATE, "send_audio but sendAudio is false");
        }
        let writer = self
            .audio_writer
            .as_ref()
            .ok_or((LLRTC_ERR_STATE, "no audio send track".into()))?;
        if samples.is_empty() {
            return Ok(());
        }
        let pcm8k = resample_pcm16(samples, sample_rate, 8_000);
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        {
            let mut pending = self.pending_mulaw.lock().unwrap();
            pending.extend(pcm8k.iter().map(|&s| mulaw_encode(s)));
            // 20ms 一包(160 样本 @8k);余数留待下次凑满。
            while pending.len() >= 160 {
                chunks.push(pending.drain(..160).collect());
            }
        }
        for chunk in chunks {
            if let Err(e) = writer.write(chunk, Duration::from_millis(20)) {
                // 未协商/已断开:清掉积压,避免恢复后突发旧音频。
                self.pending_mulaw.lock().unwrap().clear();
                return Err(e);
            }
        }
        Ok(())
    }

    fn send_data(&self, label: &str, data: &[u8]) -> FfiResult<()> {
        self.check_open()?;
        let channel = self
            .shared
            .channels
            .lock()
            .unwrap()
            .get(label)
            .cloned()
            .ok_or((
                LLRTC_ERR_STATE,
                format!(
                    "data channel {label} not available yet \
                     (offerer creates it in create_offer, answerer receives it from peer)"
                ),
            ))?;
        // 通道已开且无积压:同步直发,背压错误直接回给调用方。
        let direct = {
            let mut st = channel.state.lock().unwrap();
            if st.closed {
                return err(LLRTC_ERR_STATE, format!("data channel {label} is closed"));
            }
            if st.open && !st.flushing && st.pending.is_empty() {
                st.flushing = true;
                true
            } else {
                if st.pending_bytes + data.len() > CHANNEL_PENDING_LIMIT {
                    return err(
                        LLRTC_ERR_STATE,
                        format!("data channel {label} pending queue full"),
                    );
                }
                st.pending_bytes += data.len();
                st.pending.push_back(data.to_vec());
                false
            }
        };
        if direct {
            let dc = channel.dc.clone();
            let bytes = BytesMut::from(data);
            let result = runtime().block_on(async move { dc.try_send(bytes).await });
            {
                let mut st = channel.state.lock().unwrap();
                st.flushing = false;
            }
            kick_flush(&self.shared, &channel);
            webrtc_err(result, "data channel send")?;
        } else {
            kick_flush(&self.shared, &channel);
        }
        Ok(())
    }

    fn close(&self) {
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let pc = self.pc.clone();
        let _ = runtime().block_on(async move { pc.close().await });
        self.shared.set_connection_state("closed");
    }
}

// ---------------------------------------------------------------------
// C ABI 入口(签名与 include/llrtc.h 严格一致)
// ---------------------------------------------------------------------

fn guard<T>(f: impl FnOnce() -> FfiResult<T>) -> FfiResult<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => finish(r),
        Err(_) => finish(err(
            LLRTC_ERR_IO,
            "llrtc internal panic caught at FFI boundary",
        )),
    }
}

unsafe fn peer_ref<'a>(peer: *mut LlrtcPeer) -> FfiResult<&'a LlrtcPeer> {
    if peer.is_null() {
        err(LLRTC_ERR_ARG, "peer is NULL")
    } else {
        Ok(&*peer)
    }
}

unsafe fn c_str<'a>(ptr: *const c_char, what: &str) -> FfiResult<&'a str> {
    if ptr.is_null() {
        return err(LLRTC_ERR_ARG, format!("{what} is NULL"));
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map_err(|_| (LLRTC_ERR_ARG, format!("{what} is not valid UTF-8")))
}

fn out_string(sdp: String, out: *mut *mut c_char) -> FfiResult<()> {
    if out.is_null() {
        return err(LLRTC_ERR_ARG, "out_sdp is NULL");
    }
    let cstr =
        CString::new(sdp).map_err(|_| (LLRTC_ERR_IO, "SDP contains NUL byte".to_string()))?;
    unsafe { *out = cstr.into_raw() };
    Ok(())
}

/// 创建 peer。config_json 见头文件;回调可为 NULL
/// (事件/媒体直接丢弃)。成功时 *out 为句柄,须以
/// llrtc_peer_free 释放。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_create(
    config_json: *const c_char,
    event_cb: LlrtcEventCb,
    media_cb: LlrtcMediaCb,
    userdata: *mut c_void,
    out: *mut *mut LlrtcPeer,
) -> c_int {
    finish_code(guard(|| {
        if out.is_null() {
            return err(LLRTC_ERR_ARG, "out is NULL");
        }
        unsafe { *out = std::ptr::null_mut() };
        let text = unsafe { c_str(config_json, "config_json") }?;
        let config = parse_config(text)?;
        let peer = LlrtcPeer::create(config, event_cb, media_cb, userdata as usize)?;
        unsafe { *out = Box::into_raw(peer) };
        Ok(())
    }))
}

/// 生成 offer 并设为本地描述;*out_sdp 须 llrtc_string_free。
/// dataChannels=true 时在此建 ll-input/ll-pointer。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_create_offer(
    peer: *mut LlrtcPeer,
    out_sdp: *mut *mut c_char,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        out_string(peer.create_offer()?, out_sdp)
    }))
}

/// 生成 answer 并设为本地描述(须先 set_remote_description
/// 收到 offer)。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_create_answer(
    peer: *mut LlrtcPeer,
    out_sdp: *mut *mut c_char,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        out_string(peer.create_answer()?, out_sdp)
    }))
}

/// 设置对端 SDP。is_offer 非 0 表示对端 offer。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_set_remote_description(
    peer: *mut LlrtcPeer,
    sdp: *const c_char,
    is_offer: c_int,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        let sdp = unsafe { c_str(sdp, "sdp") }?;
        peer.set_remote_description(sdp, is_offer != 0)
    }))
}

/// 加对端 ICE candidate(trickle)。sdp_mid 可为 NULL;
/// sdp_mline_index 为 -1 表示无。remote description 未设
/// 时先排队,设置后自动冲刷。candidate 为空串视为
/// end-of-candidates,直接成功。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_add_ice_candidate(
    peer: *mut LlrtcPeer,
    candidate: *const c_char,
    sdp_mid: *const c_char,
    sdp_mline_index: c_int,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        let candidate = unsafe { c_str(candidate, "candidate") }?;
        if candidate.is_empty() {
            return Ok(());
        }
        let mid = if sdp_mid.is_null() {
            None
        } else {
            let m = unsafe { c_str(sdp_mid, "sdp_mid") }?;
            if m.is_empty() {
                None
            } else {
                Some(m.to_string())
            }
        };
        let index = match sdp_mline_index {
            -1 => None,
            0..=65535 => Some(sdp_mline_index as u16),
            _ => {
                return err(
                    LLRTC_ERR_ARG,
                    format!("sdp_mline_index {sdp_mline_index} invalid (-1 or 0..65535)"),
                )
            }
        };
        peer.add_ice_candidate(RTCIceCandidateInit {
            candidate: candidate.to_string(),
            sdp_mid: mid,
            sdp_mline_index: index,
            ..Default::default()
        })
    }))
}

/// 发送一帧编码视频样本。codec 0=h264(Annex-B)1=vp8
/// 2=vp9,须与 config sendVideoCodec 一致;duration_ms
/// 为帧时长(0 按 33ms)。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_send_video(
    peer: *mut LlrtcPeer,
    codec: c_int,
    data: *const u8,
    len: usize,
    duration_ms: u32,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        if data.is_null() || len == 0 {
            return err(LLRTC_ERR_ARG, "send_video data is NULL/empty");
        }
        let data = unsafe { std::slice::from_raw_parts(data, len) };
        peer.send_video(codec, data, duration_ms)
    }))
}

/// 发送一帧 I420 原始帧,libvpx 软编为 config 的
/// vp8/vp9 后上轨。宽高须为偶数,len >= w*h*3/2。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_send_video_i420(
    peer: *mut LlrtcPeer,
    data: *const u8,
    len: usize,
    width: c_int,
    height: c_int,
    duration_ms: u32,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        if data.is_null() || len == 0 {
            return err(LLRTC_ERR_ARG, "send_video_i420 data is NULL/empty");
        }
        if width <= 0 || height <= 0 {
            return err(
                LLRTC_ERR_ARG,
                "send_video_i420 width/height must be positive",
            );
        }
        let data = unsafe { std::slice::from_raw_parts(data, len) };
        peer.send_video_i420(data, width as u32, height as u32, duration_ms)
    }))
}

/// 发送 PCM16 单声道音频(任意采样率,内部重采样到
/// 8kHz mu-law 进 PCMU 轨,20ms 一包)。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_send_audio_pcm16(
    peer: *mut LlrtcPeer,
    samples: *const i16,
    count: usize,
    sample_rate: c_int,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        if sample_rate <= 0 {
            return err(LLRTC_ERR_ARG, "sample_rate must be positive");
        }
        if count == 0 {
            return Ok(());
        }
        if samples.is_null() {
            return err(LLRTC_ERR_ARG, "samples is NULL");
        }
        let samples = unsafe { std::slice::from_raw_parts(samples, count) };
        peer.send_audio_pcm16(samples, sample_rate as u32)
    }))
}

/// 经指定 label 的 DataChannel 发送。通道未开时排队,
/// 开通后按序发出。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_send_data(
    peer: *mut LlrtcPeer,
    label: *const c_char,
    data: *const u8,
    len: usize,
) -> c_int {
    finish_code(guard(|| {
        let peer = unsafe { peer_ref(peer) }?;
        let label = unsafe { c_str(label, "label") }?;
        if label.is_empty() {
            return err(LLRTC_ERR_ARG, "label is empty");
        }
        if data.is_null() && len > 0 {
            return err(LLRTC_ERR_ARG, "data is NULL with nonzero len");
        }
        let data: &[u8] = if len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(data, len) }
        };
        peer.send_data(label, data)
    }))
}

/// 当前连接状态静态字符串
/// (new/connecting/connected/disconnected/failed/closed),
/// 无需释放;peer 为 NULL 时返回 NULL。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_connection_state(peer: *mut LlrtcPeer) -> *const c_char {
    if peer.is_null() {
        return std::ptr::null();
    }
    let state = unsafe { &*peer }.shared.connection_state.lock().unwrap();
    // 状态串为 &'static str,补 NUL 的静态副本:
    match *state {
        "connecting" => c"connecting".as_ptr(),
        "connected" => c"connected".as_ptr(),
        "disconnected" => c"disconnected".as_ptr(),
        "failed" => c"failed".as_ptr(),
        "closed" => c"closed".as_ptr(),
        _ => c"new".as_ptr(),
    }
}

/// 关闭连接(幂等)。关闭后回调仍可能短暂到达;
/// llrtc_peer_free 后保证不再回调。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_close(peer: *mut LlrtcPeer) {
    if peer.is_null() {
        return;
    }
    let _ = guard(|| {
        unsafe { &*peer }.close();
        Ok(())
    });
}

/// 释放 peer(隐含 close)。等待回调线程退出,因此不要
/// 在本 peer 的回调里调用;在回调里调用时只 close 并
/// 泄漏句柄以避免死锁(见头文件约定)。
#[no_mangle]
pub unsafe extern "C" fn llrtc_peer_free(peer: *mut LlrtcPeer) {
    if peer.is_null() {
        return;
    }
    let _ = guard(|| {
        let peer_ref = unsafe { &*peer };
        peer_ref.close();
        if std::thread::current().id() == peer_ref.callback_thread_id {
            set_last_error("llrtc_peer_free called from callback thread; peer closed but leaked");
            return Ok(());
        }
        // 断开回调队列并等回调线程排空退出,之后不再回调。
        peer_ref.shared.queue.lock().unwrap().take();
        if let Some(handle) = peer_ref.callback_thread.lock().unwrap().take() {
            let _ = handle.join();
        }
        drop(unsafe { Box::from_raw(peer) });
        Ok(())
    });
}

/// 释放 create_offer/create_answer 产出的 SDP 字符串。
#[no_mangle]
pub unsafe extern "C" fn llrtc_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(unsafe { CString::from_raw(s) });
    }
}

/// 本线程最近一次失败的明细(静态/thread-local,无需
/// 释放;下一次 llrtc 调用后失效)。无失败时为空串。
#[no_mangle]
pub extern "C" fn llrtc_last_error() -> *const c_char {
    LAST_ERROR.with(|e| e.borrow().as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mulaw_roundtrip_and_known_values() {
        // G.711 mu-law 已知值:0 -> 0xff,最大正 -> 0x80,
        // 最大负 -> 0x00。
        assert_eq!(mulaw_encode(0), 0xff);
        assert_eq!(mulaw_encode(32767), 0x80);
        assert_eq!(mulaw_encode(-32768), 0x00);
        assert_eq!(mulaw_decode(0xff), 0);
        for s in [-30000, -10000, -1000, -100, 0, 100, 1000, 10000, 30000] {
            let back = mulaw_decode(mulaw_encode(s));
            let tol = ((s as i32).abs() / 8).max(64);
            assert!((back as i32 - s as i32).abs() <= tol, "s={s} back={back}");
        }
    }

    #[test]
    fn resample_rates() {
        // 16k -> 8k 相邻平均。
        let input: Vec<i16> = (0..320).map(|i| i as i16 * 10).collect();
        let out = resample_pcm16(&input, 16_000, 8_000);
        assert_eq!(out.len(), 160);
        assert_eq!(out[0], 5);
        assert_eq!(out[1], 25);
        // 8k -> 16k 线性插值。
        let out = resample_pcm16(&[0, 1000, 2000], 8_000, 16_000);
        assert_eq!(out.len(), 6);
        assert_eq!(out[1], 500);
        // 同率直通,空输入空输出。
        assert_eq!(resample_pcm16(&[1, 2], 8_000, 8_000), vec![1, 2]);
        assert!(resample_pcm16(&[], 16_000, 8_000).is_empty());
    }

    #[test]
    fn config_parse_contract_and_errors() {
        let cfg = parse_config(
            r#"{"iceServers":[{"urls":["stun:stun.example:3478","turn:turn.example:3478"],
                "username":"u","credential":"p"}],
                "sendVideoCodec":"h264","recvVideo":true,"sendAudio":true,
                "recvAudio":true,"dataChannels":true,"decodeVp8":false}"#,
        )
        .unwrap();
        assert_eq!(cfg.send_video_codec, Some(VideoCodec::H264));
        assert!(cfg.recv_video && cfg.send_audio && cfg.recv_audio && cfg.data_channels);
        assert!(!cfg.decode_vp8);
        assert_eq!(cfg.ice_servers.len(), 1);
        assert_eq!(cfg.ice_servers[0].urls.len(), 2);
        assert_eq!(cfg.ice_servers[0].username, "u");
        // 默认值与扩展字段。
        let cfg = parse_config(r#"{"udpAddr":null,"tcpAddr":"127.0.0.1:0"}"#).unwrap();
        assert_eq!(cfg.send_video_codec, None);
        assert_eq!(cfg.udp_addr, None);
        assert_eq!(cfg.tcp_addr.as_deref(), Some("127.0.0.1:0"));
        // 错误如实报错。
        assert!(parse_config("not json").is_err());
        assert!(parse_config(r#"{"sendVideoCodec":"av1"}"#).is_err());
        assert!(parse_config(r#"{"recvVideo":"yes"}"#).is_err());
        assert!(parse_config(r#"{"iceServers":[{"username":"u"}]}"#).is_err());
    }

    #[test]
    fn codec_header_parsing() {
        // VP8 关键帧 640x480。
        let mut frame = vec![0x10, 0, 0, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0xe0, 0x01];
        assert_eq!(vp8_keyframe_and_dims(&frame), (true, 640, 480));
        frame[0] = 0x11;
        assert_eq!(vp8_keyframe_and_dims(&frame).0, false);
        // VP9 profile0 关键帧 1280x720:手工拼 uncompressed header。
        // bits: marker 10, profile 00, show_existing 0, key 0,
        // show 1, err_resilient 0, sync 49 83 42, color_space 001,
        // color_range 0, width-1 1279, height-1 719。
        let mut bits: Vec<bool> = Vec::new();
        let mut push = |v: u32, n: usize| {
            for i in (0..n).rev() {
                bits.push((v >> i) & 1 == 1);
            }
        };
        push(2, 2);
        push(0, 2);
        push(0, 1);
        push(0, 1);
        push(1, 1);
        push(0, 1);
        push(0x49, 8);
        push(0x83, 8);
        push(0x42, 8);
        push(1, 3);
        push(0, 1);
        push(1279, 16);
        push(719, 16);
        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, b) in bits.iter().enumerate() {
            if *b {
                bytes[i / 8] |= 1 << (7 - (i % 8));
            }
        }
        assert_eq!(vp9_keyframe_and_dims(&bytes), (true, 1280, 720));
        // H264 SPS:baseline 640x480(手工构造 RBSP)。
        let sps = [0x67, 0x42, 0x00, 0x1f, 0xf4, 0x05, 0x01, 0xec, 0x80];
        assert_eq!(h264_sps_dims(&sps), Some((640, 480)));
        let mut au = vec![0, 0, 0, 1];
        au.extend_from_slice(&sps);
        au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88]);
        assert_eq!(h264_au_dims(&au), Some((640, 480)));
    }
}

/// Apple 单静态库重导出：壳只链 libllwebrtc.a。llcore 作为
/// 依赖 crate 编入本库时，其 #[no_mangle] 入口在 Apple LTO
/// 下会被内部化（nm -gU 查不到 _llcore_engine_create），
/// Swift 侧无法解析；同时再链 libllcore.a 又会因两库各含
/// 一份 llcore/llcrypto/std 而 duplicate symbol。故在最终
/// crate 内以同名 C 入口转发 Swift 实际调用的 llcore ABI，
/// 只在 Apple 目标生成，其他平台壳仍双库链接、不重复。
#[cfg(target_vendor = "apple")]
mod apple_llcore_reexports {
    use std::ffi::{c_int, c_void};

    #[export_name = "llcore_abi_version"]
    pub extern "C" fn llcore_abi_version() -> u32 {
        llcore::llcore_abi_version()
    }

    #[export_name = "llcore_engine_create"]
    pub unsafe extern "C" fn llcore_engine_create(
        config: *const u8,
        config_len: usize,
        out_handle: *mut *mut c_void,
    ) -> c_int {
        llcore::facade_ffi::llcore_engine_create(config, config_len, out_handle)
    }

    #[export_name = "llcore_engine_close"]
    pub unsafe extern "C" fn llcore_engine_close(handle: *mut c_void) {
        llcore::facade_ffi::llcore_engine_close(handle)
    }

    #[export_name = "llcore_engine_call"]
    pub unsafe extern "C" fn llcore_engine_call(
        handle: *mut c_void,
        request: *const u8,
        request_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int {
        llcore::facade_ffi::llcore_engine_call(
            handle, request, request_len, out, out_cap, out_len,
        )
    }

    #[export_name = "llcore_oob_encode"]
    pub unsafe extern "C" fn llcore_oob_encode(
        api_json: *const u8,
        api_json_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int {
        llcore::ffi::llcore_oob_encode(api_json, api_json_len, out, out_cap, out_len)
    }

    #[export_name = "llcore_oob_decode"]
    pub unsafe extern "C" fn llcore_oob_decode(
        encoded: *const u8,
        encoded_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int {
        llcore::ffi::llcore_oob_decode(encoded, encoded_len, out, out_cap, out_len)
    }

    #[export_name = "llcore_qr_split"]
    pub unsafe extern "C" fn llcore_qr_split(
        payload: *const u8,
        payload_len: usize,
        chunk_size: u32,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int {
        llcore::ffi::llcore_qr_split(
            payload, payload_len, chunk_size, out, out_cap, out_len,
        )
    }

    #[export_name = "llcore_qr_parse_frame"]
    pub unsafe extern "C" fn llcore_qr_parse_frame(
        frame: *const u8,
        frame_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int {
        llcore::ffi::llcore_qr_parse_frame(frame, frame_len, out, out_cap, out_len)
    }

    #[export_name = "llcore_qr_reassemble"]
    pub unsafe extern "C" fn llcore_qr_reassemble(
        frames_json: *const u8,
        frames_json_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int {
        llcore::ffi::llcore_qr_reassemble(
            frames_json,
            frames_json_len,
            out,
            out_cap,
            out_len,
        )
    }
}
