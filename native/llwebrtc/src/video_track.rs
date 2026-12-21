//! 视频轨写入/接收接缝:平台编码器产出的码流帧 →
//! webrtc-rs `TrackLocalStaticSample` sample writer → RTP。
//!
//! 诚实边界:这里只做打包发送,不含编解码(软 VP8/VP9
//! 编解码在 [`crate::vpx`])。入参必须是与协商 codec
//! 一致的真实码流(VP8/VP9 帧、H264 Annex-B AU、
//! AV1 OBU),`payload_kind` 不符直接拒,原始帧
//! (RawBgra)不许冒充码流上轨。接收侧给出 RTP 包队列
//! (已解 SRTP),VP8/VP9/H264 depacketize 重组在本模块
//! ([`Vp8Depacketizer`]/[`Vp9Depacketizer`]/
//! [`H264Depacketizer`],丢包整帧丢弃计数);AV1 OBU
//! 重组未做,平台解码器接入时需补。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use llcore::error::{Error, Result};
use llcore::remote_media::VideoCodec;
use llcore::remote_pipeline::{EncodedFrame, PayloadKind};
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::rtp_transceiver::RtpSender;

use crate::capability::mime_type;
use crate::runtime::WebRtcRuntime;

fn random_ssrc() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let x = nanos ^ ((std::process::id() as u64) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    (x >> 32) as u32 ^ x as u32 | 1
}

/// 构造指定 codec 的本地视频轨(尚未 add_track)。
pub(crate) fn make_video_track(
    codec: VideoCodec,
) -> std::result::Result<(Arc<TrackLocalStaticSample>, u32), webrtc::error::Error> {
    let ssrc = random_ssrc();
    let fmtp = match codec {
        // 与 register_default_codecs 的 H264 条目同口径:
        // packetization-mode=1 才允许 FU-A 分片。
        VideoCodec::H264 => "packetization-mode=1",
        VideoCodec::Av1 => "profile-id=0",
        _ => "",
    };
    let track = TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "littlelaw-remote-stream".to_string(),
            "littlelaw-remote-video".to_string(),
            "littlelaw-remote-video".to_string(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec: RTCRtpCodec {
                    mime_type: mime_type(codec).to_string(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line: fmtp.to_string(),
                    rtcp_feedback: vec![],
                },
                ..Default::default()
            }],
        ),
    )?;
    Ok((Arc::new(track), ssrc))
}

/// 构造 PCMU 音频轨(尚未 add_track):payload type 0
/// (RFC 3551 静态分配)、clock 8000,与
/// register_default_codecs 的 PCMU 条目同口径。写入的
/// sample 必须是 mu-law 编码字节(G.711),一字节一样本;
/// PCM16 ↔ mu-law 与重采样在 [`crate::ffi`] 层做。
pub(crate) fn make_audio_track(
) -> std::result::Result<(Arc<TrackLocalStaticSample>, u32), webrtc::error::Error> {
    let ssrc = random_ssrc();
    let track = TrackLocalStaticSample::new(
        Instant::now(),
        MediaStreamTrack::new(
            "littlelaw-remote-stream".to_string(),
            "littlelaw-remote-audio".to_string(),
            "littlelaw-remote-audio".to_string(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec: RTCRtpCodec {
                    mime_type: "audio/PCMU".to_string(),
                    clock_rate: 8_000,
                    channels: 0,
                    sdp_fmtp_line: String::new(),
                    rtcp_feedback: vec![],
                },
                ..Default::default()
            }],
        ),
    )?;
    Ok((Arc::new(track), ssrc))
}

/// 视频轨写入器:一帧 EncodedFrame 一次 sample 写入。
/// payload type 在协商完成后从 sender 参数解析并缓存
/// (协商前写入会报错,调用方应在连接建立后开泵)。
pub struct VideoTrackWriter {
    codec: VideoCodec,
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    payload_type: Mutex<Option<u8>>,
    runtime: WebRtcRuntime,
    frames_written: u64,
}

impl VideoTrackWriter {
    pub(crate) fn new(
        codec: VideoCodec,
        track: Arc<TrackLocalStaticSample>,
        sender: Arc<dyn RtpSender>,
        ssrc: u32,
        runtime: WebRtcRuntime,
    ) -> Self {
        VideoTrackWriter {
            codec,
            track,
            sender,
            ssrc,
            payload_type: Mutex::new(None),
            runtime,
            frames_written: 0,
        }
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }
    pub fn frames_written(&self) -> u64 {
        self.frames_written
    }

    fn resolve_payload_type(&self) -> Result<u8> {
        if let Some(pt) = *self.payload_type.lock().unwrap() {
            return Ok(pt);
        }
        let sender = self.sender.clone();
        let mime = mime_type(self.codec);
        let pt = self.runtime.block_on(async move {
            let params = sender.get_parameters().await.ok()?;
            let codecs = &params.rtp_parameters.codecs;
            // 不回退到第一个 codec:多 codec 偏好协商时
            // sender 参数含全部候选,拿错 PT 会把本轨码流
            // 标成别的 codec 发出去。找不到就是还没协商出
            // 本 codec,报错让调用方等/降级。
            codecs
                .iter()
                .find(|c| c.rtp_codec.mime_type.eq_ignore_ascii_case(mime))
                .map(|c| c.payload_type)
        });
        match pt {
            Some(pt) => {
                *self.payload_type.lock().unwrap() = Some(pt);
                Ok(pt)
            }
            None => Err(Error::Io(
                "video track has no negotiated payload type yet".into(),
            )),
        }
    }

    /// 写入一帧已编码画面。`duration` 为帧时长(1/fps),
    /// 决定 RTP 时间戳步进。同步桥接:不要在本 crate
    /// 运行时线程里调用(见 runtime 模块约定)。
    pub fn write_encoded(&mut self, frame: &EncodedFrame, duration: Duration) -> Result<()> {
        if frame.payload_kind != PayloadKind::Bitstream(self.codec) {
            return Err(Error::Arg("encoded frame codec does not match track codec"));
        }
        if frame.payload.is_empty() {
            return Err(Error::Arg("encoded frame payload empty"));
        }
        let payload_type = self.resolve_payload_type()?;
        let track = self.track.clone();
        let ssrc = self.ssrc;
        let sample = Sample {
            data: Bytes::from(frame.payload.clone()),
            duration,
            ..Sample::new(Instant::now())
        };
        self.runtime
            .block_on(async move {
                track
                    .sample_writer(ssrc, payload_type)
                    .write_sample(&sample)
                    .await
            })
            .map_err(|e| Error::Io(format!("webrtc write_sample: {e}")))?;
        self.frames_written += 1;
        Ok(())
    }
}

/// 一个入站 RTP 包(payload 含 codec 描述符,未 depayload)。
/// marker/timestamp/sequence 是 depacketize 重组帧边界与
/// 丢包检测的必需信息,只给 payload 无法重组。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpPacket {
    pub payload: Vec<u8>,
    /// 帧尾标记(视频帧最后一个包)。
    pub marker: bool,
    pub timestamp: u32,
    pub sequence_number: u16,
    pub payload_type: u8,
}

/// 远端视频轨接收接缝:RTP 包队列。喂给
/// [`Vp8Depacketizer`]/[`Vp9Depacketizer`] 重组完整帧后
/// 交 [`crate::vpx::VpxDecoder`] 解码。
pub struct RemoteVideoTrack {
    packets: Arc<Mutex<VecDeque<RtpPacket>>>,
    packets_received: Arc<Mutex<u64>>,
}

impl RemoteVideoTrack {
    pub(crate) fn wrap(track: Arc<dyn TrackRemote>, runtime: &WebRtcRuntime) -> Self {
        let packets: Arc<Mutex<VecDeque<RtpPacket>>> = Arc::new(Mutex::new(VecDeque::new()));
        let packets_received = Arc::new(Mutex::new(0u64));
        {
            let packets = packets.clone();
            let packets_received = packets_received.clone();
            runtime.spawn(async move {
                while let Some(event) = track.poll().await {
                    if let TrackRemoteEvent::OnRtpPacket(packet) = event {
                        *packets_received.lock().unwrap() += 1;
                        packets.lock().unwrap().push_back(RtpPacket {
                            payload: packet.payload.to_vec(),
                            marker: packet.header.marker,
                            timestamp: packet.header.timestamp,
                            sequence_number: packet.header.sequence_number,
                            payload_type: packet.header.payload_type,
                        });
                    }
                }
            });
        }
        RemoteVideoTrack {
            packets,
            packets_received,
        }
    }

    pub fn try_recv_packet(&mut self) -> Option<RtpPacket> {
        self.packets.lock().unwrap().pop_front()
    }
    /// 兼容旧接口:只取 payload(丢 marker,无法重组帧)。
    pub fn try_recv_payload(&mut self) -> Option<Vec<u8>> {
        self.try_recv_packet().map(|p| p.payload)
    }
    pub fn packets_received(&self) -> u64 {
        *self.packets_received.lock().unwrap()
    }
}

// ---------------------------------------------------------------------
// VP8/VP9 RTP depacketize(剥描述符 + 按 marker 重组完整帧)
// ---------------------------------------------------------------------

/// depacketize 公共行为:逐包喂入,帧齐(marker 到达且
/// 起始包见过)时返回完整码流帧;丢包导致帧不完整时
/// 整帧丢弃并计数,调用方据此请求关键帧(PLI)。
pub trait Depacketizer {
    /// 喂一个 RTP 包。返回 Some(完整帧码流) 或 None
    /// (帧未齐/已丢弃)。描述符损坏返回 Err 并重置状态。
    fn push(&mut self, packet: &RtpPacket) -> Result<Option<Vec<u8>>>;
    /// 因丢包/时序错乱丢弃的帧数。
    fn dropped_frames(&self) -> u64;
    fn reset(&mut self);
}

struct Reassembly {
    buf: Vec<u8>,
    cur_timestamp: Option<u32>,
    expect_seq: Option<u16>,
    started: bool,
    dropped: u64,
}

impl Reassembly {
    fn new() -> Self {
        Reassembly {
            buf: Vec::new(),
            cur_timestamp: None,
            expect_seq: None,
            started: false,
            dropped: 0,
        }
    }
    fn reset(&mut self) {
        self.buf.clear();
        self.cur_timestamp = None;
        self.expect_seq = None;
        self.started = false;
    }
    /// `data` 为剥描述符后的载荷,`frame_start` 为描述符
    /// 标明的帧首包。返回重组完成的整帧。
    fn push_data(&mut self, packet: &RtpPacket, data: &[u8], frame_start: bool) -> Option<Vec<u8>> {
        // 序号跳变 = 丢包:当前帧作废,从本包重新同步
        // (仅当本包是帧首才有意义,否则等下一帧首)。
        if let Some(expect) = self.expect_seq {
            if packet.sequence_number != expect && self.started {
                self.dropped += 1;
                self.reset();
            }
        }
        self.expect_seq = Some(packet.sequence_number.wrapping_add(1));
        if frame_start {
            if self.started && self.cur_timestamp != Some(packet.timestamp) {
                // 上一帧没等到 marker 就来了新帧:上一帧丢弃。
                self.dropped += 1;
            }
            self.buf.clear();
            self.cur_timestamp = Some(packet.timestamp);
            self.started = true;
        } else if !self.started || self.cur_timestamp != Some(packet.timestamp) {
            // 没见过帧首的中间包:无法重组,等下一帧。
            return None;
        }
        self.buf.extend_from_slice(data);
        if packet.marker {
            let frame = std::mem::take(&mut self.buf);
            self.started = false;
            self.cur_timestamp = None;
            if frame.is_empty() {
                None
            } else {
                Some(frame)
            }
        } else {
            None
        }
    }
}

/// VP8 RTP depacketizer(RFC 7741 描述符):
/// 首字节 X|R|N|S|PartID;X=1 时扩展字节 I|L|T|K,
/// I=1 跟 PictureID(1-2B),L=1 跟 TL0PICIDX(1B),
/// T/K=1 跟 TID/KEYIDX(1B)。S=1 且 PartID=0 为帧首。
#[derive(Default)]
pub struct Vp8Depacketizer {
    inner: Option<Reassembly>,
}

impl Vp8Depacketizer {
    pub fn new() -> Self {
        Vp8Depacketizer { inner: None }
    }
    fn state(&mut self) -> &mut Reassembly {
        self.inner.get_or_insert_with(Reassembly::new)
    }
}

impl Depacketizer for Vp8Depacketizer {
    fn push(&mut self, packet: &RtpPacket) -> Result<Option<Vec<u8>>> {
        let p = &packet.payload;
        if p.is_empty() {
            return Err(Error::Format("vp8 rtp payload empty"));
        }
        let b0 = p[0];
        let start = b0 & 0x10 != 0 && b0 & 0x0f == 0;
        let mut off = 1usize;
        if b0 & 0x80 != 0 {
            // X:扩展控制字节。
            if p.len() <= off {
                self.reset();
                return Err(Error::Format("vp8 rtp descriptor truncated (X)"));
            }
            let x = p[off];
            off += 1;
            if x & 0x80 != 0 {
                // I:PictureID,最高位 M=1 时 2 字节。
                if p.len() <= off {
                    self.reset();
                    return Err(Error::Format("vp8 rtp descriptor truncated (I)"));
                }
                off += if p[off] & 0x80 != 0 { 2 } else { 1 };
            }
            if x & 0x40 != 0 {
                off += 1; // L:TL0PICIDX
            }
            if x & 0x30 != 0 {
                off += 1; // T/K:TID/KEYIDX
            }
        }
        if off > p.len() {
            self.reset();
            return Err(Error::Format("vp8 rtp descriptor overruns payload"));
        }
        Ok(self.state().push_data(packet, &p[off..], start))
    }
    fn dropped_frames(&self) -> u64 {
        self.inner.as_ref().map(|s| s.dropped).unwrap_or(0)
    }
    fn reset(&mut self) {
        if let Some(s) = &mut self.inner {
            s.reset();
        }
    }
}

/// VP9 RTP depacketizer(draft-ietf-payload-vp9 描述符):
/// 首字节 I|P|L|F|B|E|V|Z;B=1 为帧首。I=1 跟 PictureID
/// (M 位定 1-2B);L=1 跟 layer indices(1B,F=1 时再跟
/// 参考帧索引至多 3B 以 N 位链);V=1 跟 scalability
/// structure。只剥描述符,不解释层信息(SVC 未做)。
#[derive(Default)]
pub struct Vp9Depacketizer {
    inner: Option<Reassembly>,
}

impl Vp9Depacketizer {
    pub fn new() -> Self {
        Vp9Depacketizer { inner: None }
    }
    fn state(&mut self) -> &mut Reassembly {
        self.inner.get_or_insert_with(Reassembly::new)
    }
}

impl Depacketizer for Vp9Depacketizer {
    fn push(&mut self, packet: &RtpPacket) -> Result<Option<Vec<u8>>> {
        let p = &packet.payload;
        if p.is_empty() {
            return Err(Error::Format("vp9 rtp payload empty"));
        }
        let b0 = p[0];
        let start = b0 & 0x08 != 0; // B
        let mut off = 1usize;
        let need = |off: usize, what: &'static str| -> Result<()> {
            if off > p.len() {
                Err(Error::Format(what))
            } else {
                Ok(())
            }
        };
        if b0 & 0x80 != 0 {
            // I:PictureID
            if p.len() <= off {
                self.reset();
                return Err(Error::Format("vp9 rtp descriptor truncated (I)"));
            }
            off += if p[off] & 0x80 != 0 { 2 } else { 1 };
        }
        if b0 & 0x20 != 0 {
            // L:layer indices;F=1(flexible)时跟参考索引链。
            off += 1;
            if b0 & 0x10 != 0 {
                loop {
                    if p.len() <= off {
                        self.reset();
                        return Err(Error::Format("vp9 rtp descriptor truncated (ref)"));
                    }
                    let n = p[off] & 0x01 != 0;
                    off += 1;
                    if !n {
                        break;
                    }
                }
            }
        }
        if b0 & 0x02 != 0 {
            // V:scalability structure: N_S(3)|Y|G|-|-|-
            if p.len() <= off {
                self.reset();
                return Err(Error::Format("vp9 rtp descriptor truncated (V)"));
            }
            let v = p[off];
            off += 1;
            let n_s = (v >> 5) as usize + 1;
            if v & 0x10 != 0 {
                off += 4 * n_s; // Y:每层 width/height 各 2B
            }
            if v & 0x08 != 0 {
                // G: N_G 字节 + 每组 PG 描述。
                if p.len() <= off {
                    self.reset();
                    return Err(Error::Format("vp9 rtp descriptor truncated (G)"));
                }
                let n_g = p[off] as usize;
                off += 1;
                for _ in 0..n_g {
                    if p.len() <= off {
                        self.reset();
                        return Err(Error::Format("vp9 rtp descriptor truncated (PG)"));
                    }
                    let pg = p[off];
                    off += 1;
                    if pg & 0x10 != 0 {
                        off += 1; // R
                    }
                    let n_ref = ((pg >> 2) & 0x3) as usize;
                    off += n_ref;
                }
            }
        }
        if let Err(e) = need(off, "vp9 rtp descriptor overruns payload") {
            self.reset();
            return Err(e);
        }
        Ok(self.state().push_data(packet, &p[off..], start))
    }
    fn dropped_frames(&self) -> u64 {
        self.inner.as_ref().map(|s| s.dropped).unwrap_or(0)
    }
    fn reset(&mut self) {
        if let Some(s) = &mut self.inner {
            s.reset();
        }
    }
}

/// H264 RTP depacketizer(RFC 6184,packetization-mode
/// 0/1):单 NAL(1-23)、STAP-A(24)、FU-A(28)重组为
/// Annex-B AU(每个 NAL 前加 `00 00 00 01`),marker
/// 到达时整 AU 返回。STAP-B/MTAP/FU-B(25/26/27/29,
/// mode 2)不支持,返回 Err 并重置当前 AU。丢包(序号
/// 跳变/FU 缺片/AU 未收 marker 就换 timestamp)整 AU
/// 丢弃计数;`last_frame_keyframe` 报告最近返回 AU 是否
/// 含 IDR(NAL type 5)。
#[derive(Default)]
pub struct H264Depacketizer {
    /// 当前 AU 已重组的 Annex-B 字节。
    buf: Vec<u8>,
    /// 进行中的 FU-A NAL(首字节已还原 NAL header)。
    fu: Vec<u8>,
    cur_timestamp: Option<u32>,
    expect_seq: Option<u16>,
    /// 当前 AU 已损坏(丢包/缺片),等 marker 或新
    /// timestamp 再重新同步。
    broken: bool,
    keyframe: bool,
    last_keyframe: bool,
    dropped: u64,
}

impl H264Depacketizer {
    pub fn new() -> Self {
        H264Depacketizer::default()
    }
    /// 最近一次 `push` 返回的 AU 是否含 IDR。
    pub fn last_frame_keyframe(&self) -> bool {
        self.last_keyframe
    }
    fn reset_au(&mut self) {
        self.buf.clear();
        self.fu.clear();
        self.cur_timestamp = None;
        self.broken = false;
        self.keyframe = false;
    }
    fn append_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        if nal[0] & 0x1f == 5 {
            self.keyframe = true;
        }
        self.buf.extend_from_slice(&[0, 0, 0, 1]);
        self.buf.extend_from_slice(nal);
    }
}

impl Depacketizer for H264Depacketizer {
    fn push(&mut self, packet: &RtpPacket) -> Result<Option<Vec<u8>>> {
        let p = &packet.payload;
        if p.is_empty() {
            return Err(Error::Format("h264 rtp payload empty"));
        }
        // 序号跳变 = 丢包:当前 AU 作废。本包若与作废 AU
        // 同 timestamp,说明丢的是本 AU 的包,整 AU 标记
        // 损坏等下一 AU;timestamp 已变则本包可能是新 AU
        // 的首包,照常处理。
        if let Some(expect) = self.expect_seq {
            if packet.sequence_number != expect
                && (self.cur_timestamp.is_some() || !self.fu.is_empty())
            {
                self.dropped += 1;
                let same_au = self.cur_timestamp == Some(packet.timestamp);
                self.reset_au();
                if same_au {
                    self.cur_timestamp = Some(packet.timestamp);
                    self.broken = true;
                }
            }
        }
        self.expect_seq = Some(packet.sequence_number.wrapping_add(1));
        if self.cur_timestamp != Some(packet.timestamp) {
            if self.cur_timestamp.is_some() && !self.broken {
                // 上一 AU 没等到 marker 就来了新 AU。
                self.dropped += 1;
            }
            self.reset_au();
            self.cur_timestamp = Some(packet.timestamp);
        }
        if self.broken {
            if packet.marker {
                self.reset_au();
            }
            return Ok(None);
        }
        let nal_type = p[0] & 0x1f;
        match nal_type {
            1..=23 => {
                if !self.fu.is_empty() {
                    // FU 未收尾就来了整 NAL:AU 已损坏。
                    self.dropped += 1;
                    self.reset_au();
                    self.cur_timestamp = Some(packet.timestamp);
                    self.broken = !packet.marker;
                    return Ok(None);
                }
                self.append_nal(p);
            }
            24 => {
                // STAP-A:1B header 后跟 (u16 长度 + NAL)*。
                let mut off = 1usize;
                let mut nals = Vec::new();
                while off < p.len() {
                    if off + 2 > p.len() {
                        self.reset();
                        return Err(Error::Format("h264 STAP-A truncated size"));
                    }
                    let size = u16::from_be_bytes([p[off], p[off + 1]]) as usize;
                    off += 2;
                    if size == 0 || off + size > p.len() {
                        self.reset();
                        return Err(Error::Format("h264 STAP-A nal overruns payload"));
                    }
                    nals.push(&p[off..off + size]);
                    off += size;
                }
                if nals.is_empty() {
                    self.reset();
                    return Err(Error::Format("h264 STAP-A without NAL units"));
                }
                for nal in nals {
                    self.append_nal(nal);
                }
            }
            28 => {
                // FU-A:indicator + header(S|E|R|type) + 分片。
                if p.len() < 2 {
                    self.reset();
                    return Err(Error::Format("h264 FU-A truncated header"));
                }
                let (start, end, fu_type) = (p[1] & 0x80 != 0, p[1] & 0x40 != 0, p[1] & 0x1f);
                if start {
                    if !self.fu.is_empty() {
                        // 上一个 FU 没收尾:当前 AU 损坏。
                        self.dropped += 1;
                        self.reset_au();
                        self.cur_timestamp = Some(packet.timestamp);
                        self.broken = !packet.marker;
                        return Ok(None);
                    }
                    self.fu.push((p[0] & 0xe0) | fu_type);
                    self.fu.extend_from_slice(&p[2..]);
                } else if self.fu.is_empty() {
                    // 没见过 FU 首片的中间/尾片:整 AU 丢弃。
                    self.dropped += 1;
                    self.reset_au();
                    self.cur_timestamp = Some(packet.timestamp);
                    self.broken = !packet.marker;
                    return Ok(None);
                } else {
                    self.fu.extend_from_slice(&p[2..]);
                }
                if end {
                    let nal = std::mem::take(&mut self.fu);
                    self.append_nal(&nal);
                }
            }
            _ => {
                self.reset();
                return Err(Error::Format(
                    "h264 rtp packetization type unsupported (only single/STAP-A/FU-A)",
                ));
            }
        }
        if packet.marker {
            if !self.fu.is_empty() || self.buf.is_empty() {
                // marker 到达但 FU 未收尾/AU 为空:丢弃。
                if !self.fu.is_empty() {
                    self.dropped += 1;
                }
                self.reset_au();
                return Ok(None);
            }
            let au = std::mem::take(&mut self.buf);
            self.last_keyframe = self.keyframe;
            self.reset_au();
            return Ok(Some(au));
        }
        Ok(None)
    }
    fn dropped_frames(&self) -> u64 {
        self.dropped
    }
    fn reset(&mut self) {
        self.reset_au();
        self.expect_seq = None;
    }
}

#[cfg(test)]
mod depacketizer_tests {
    use super::*;

    fn pkt(payload: Vec<u8>, marker: bool, ts: u32, seq: u16) -> RtpPacket {
        RtpPacket {
            payload,
            marker,
            timestamp: ts,
            sequence_number: seq,
            payload_type: 96,
        }
    }

    #[test]
    fn vp8_descriptor_variants_and_reassembly() {
        let mut d = Vp8Depacketizer::new();
        // 无扩展帧首(S=1,PartID=0)+ 中间包 + marker。
        assert!(d
            .push(&pkt(vec![0x10, 1, 2], false, 100, 1))
            .unwrap()
            .is_none());
        assert!(d
            .push(&pkt(vec![0x00, 3], false, 100, 2))
            .unwrap()
            .is_none());
        let f = d
            .push(&pkt(vec![0x00, 4, 5], true, 100, 3))
            .unwrap()
            .unwrap();
        assert_eq!(f, vec![1, 2, 3, 4, 5]);
        // X+I(2B PictureID)+L+T 扩展帧首。
        let f = d
            .push(&pkt(
                vec![0x90, 0xf0, 0x81, 0x02, 0x03, 0x04, 9, 9],
                true,
                200,
                4,
            ))
            .unwrap()
            .unwrap();
        assert_eq!(f, vec![9, 9]);
        // 丢包:序号跳变整帧丢弃,下一帧恢复。
        assert!(d
            .push(&pkt(vec![0x10, 7], false, 300, 5))
            .unwrap()
            .is_none());
        assert!(d.push(&pkt(vec![0x00, 8], true, 300, 7)).unwrap().is_none());
        assert_eq!(d.dropped_frames(), 1);
        let f = d.push(&pkt(vec![0x10, 6], true, 400, 8)).unwrap().unwrap();
        assert_eq!(f, vec![6]);
        // 损坏描述符报错。
        assert!(d.push(&pkt(vec![0x90], true, 500, 9)).is_err());
        assert!(d.push(&pkt(vec![], true, 500, 10)).is_err());
    }

    #[test]
    fn vp9_descriptor_variants_and_reassembly() {
        let mut d = Vp9Depacketizer::new();
        // B=1 帧首,无扩展。
        assert!(d
            .push(&pkt(vec![0x08, 1, 2], false, 100, 1))
            .unwrap()
            .is_none());
        let f = d.push(&pkt(vec![0x04, 3], true, 100, 2)).unwrap().unwrap();
        assert_eq!(f, vec![1, 2, 3]);
        // I(2B)+L+F 参考链(2 个 ref)+B。
        let f = d
            .push(&pkt(
                vec![0xb8, 0x81, 0x02, 0x20, 0x11, 0x10, 7, 7],
                true,
                200,
                3,
            ))
            .unwrap()
            .unwrap();
        assert_eq!(f, vec![7, 7]);
        assert!(d.push(&pkt(vec![0x88], true, 300, 4)).is_err());
    }

    #[test]
    fn h264_single_stap_fu_and_loss() {
        let mut d = H264Depacketizer::new();
        // SPS + PPS 单 NAL + IDR 单 NAL(marker 收尾)。
        assert!(d
            .push(&pkt(vec![0x67, 0x42, 0x00, 0x1f], false, 100, 1))
            .unwrap()
            .is_none());
        assert!(d
            .push(&pkt(vec![0x68, 0xce, 0x06], false, 100, 2))
            .unwrap()
            .is_none());
        let au = d
            .push(&pkt(vec![0x65, 0x88, 0x84], true, 100, 3))
            .unwrap()
            .unwrap();
        assert_eq!(
            au,
            vec![
                0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, //
                0, 0, 0, 1, 0x68, 0xce, 0x06, //
                0, 0, 0, 1, 0x65, 0x88, 0x84
            ]
        );
        assert!(d.last_frame_keyframe());
        // STAP-A 聚合 SPS+PPS,后跟非 IDR 切片。
        let mut stap = vec![0x78, 0, 3, 0x67, 1, 2, 0, 2, 0x68, 3];
        assert!(d
            .push(&pkt(stap.split_off(0), false, 200, 4))
            .unwrap()
            .is_none());
        let au = d
            .push(&pkt(vec![0x41, 0x9a], true, 200, 5))
            .unwrap()
            .unwrap();
        assert_eq!(
            au,
            vec![0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x41, 0x9a]
        );
        assert!(!d.last_frame_keyframe());
        // FU-A 分片 IDR:S 片 + 中间片 + E 片(marker)。
        assert!(d
            .push(&pkt(vec![0x7c, 0x85, 1, 2, 3], false, 300, 6))
            .unwrap()
            .is_none());
        assert!(d
            .push(&pkt(vec![0x7c, 0x05, 4, 5], false, 300, 7))
            .unwrap()
            .is_none());
        let au = d
            .push(&pkt(vec![0x7c, 0x45, 6], true, 300, 8))
            .unwrap()
            .unwrap();
        assert_eq!(au, vec![0, 0, 0, 1, 0x65, 1, 2, 3, 4, 5, 6]);
        assert!(d.last_frame_keyframe());
        // FU 中间丢包(序号跳变):整 AU 丢弃,下一 AU 恢复。
        assert!(d
            .push(&pkt(vec![0x7c, 0x81, 1], false, 400, 9))
            .unwrap()
            .is_none());
        assert!(d
            .push(&pkt(vec![0x7c, 0x41, 2], true, 400, 11))
            .unwrap()
            .is_none());
        assert_eq!(d.dropped_frames(), 1);
        let au = d.push(&pkt(vec![0x41, 7], true, 500, 12)).unwrap().unwrap();
        assert_eq!(au, vec![0, 0, 0, 1, 0x41, 7]);
        // 没见过首片的 FU 尾片:丢弃计数。
        assert!(d
            .push(&pkt(vec![0x7c, 0x41, 2], true, 600, 13))
            .unwrap()
            .is_none());
        assert_eq!(d.dropped_frames(), 2);
        // 不支持的打包类型与损坏 STAP-A 报错。
        assert!(d.push(&pkt(vec![0x79, 1], true, 700, 14)).is_err()); // STAP-B
        assert!(d.push(&pkt(vec![0x78, 0, 9, 0x67], true, 800, 15)).is_err());
        assert!(d.push(&pkt(vec![], true, 900, 16)).is_err());
    }
}

// TrackLocal 仅用于 add_track 时的 trait 对象转换,此处
// 保留引用避免未用警告并标明接缝关系。
#[allow(dead_code)]
fn _track_local_seam(t: Arc<TrackLocalStaticSample>) -> Arc<dyn TrackLocal> {
    t
}
