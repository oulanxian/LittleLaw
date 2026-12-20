//! 视频轨写入/接收接缝:平台编码器产出的码流帧 →
//! webrtc-rs `TrackLocalStaticSample` sample writer → RTP。
//!
//! 诚实边界:这里只做打包发送,不含编解码。入参必须是
//! 与协商 codec 一致的真实码流(VP8/VP9 帧、H264 Annex-B
//! AU、AV1 OBU),`payload_kind` 不符直接拒,原始帧
//! (RawBgra)不许冒充码流上轨。接收侧给出的是 RTP
//! payload 字节流(已解 SRTP、未做 codec depacketize
//! 重组),平台解码器接入时需按 codec 做 depayload
//! (VP8/VP9/H264 描述符剥离、FU-A 重组等)——本接缝
//! 不假装已完成解码管线。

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
            codecs
                .iter()
                .find(|c| c.rtp_codec.mime_type.eq_ignore_ascii_case(mime))
                .or_else(|| codecs.first())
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

/// 远端视频轨接收接缝:RTP payload 队列(见模块头边界)。
pub struct RemoteVideoTrack {
    payloads: Arc<Mutex<VecDeque<Vec<u8>>>>,
    packets_received: Arc<Mutex<u64>>,
}

impl RemoteVideoTrack {
    pub(crate) fn wrap(track: Arc<dyn TrackRemote>, runtime: &WebRtcRuntime) -> Self {
        let payloads: Arc<Mutex<VecDeque<Vec<u8>>>> = Arc::new(Mutex::new(VecDeque::new()));
        let packets_received = Arc::new(Mutex::new(0u64));
        {
            let payloads = payloads.clone();
            let packets_received = packets_received.clone();
            runtime.spawn(async move {
                while let Some(event) = track.poll().await {
                    if let TrackRemoteEvent::OnRtpPacket(packet) = event {
                        *packets_received.lock().unwrap() += 1;
                        payloads.lock().unwrap().push_back(packet.payload.to_vec());
                    }
                }
            });
        }
        RemoteVideoTrack {
            payloads,
            packets_received,
        }
    }

    pub fn try_recv_payload(&mut self) -> Option<Vec<u8>> {
        self.payloads.lock().unwrap().pop_front()
    }
    pub fn packets_received(&self) -> u64 {
        *self.packets_received.lock().unwrap()
    }
}

// TrackLocal 仅用于 add_track 时的 trait 对象转换,此处
// 保留引用避免未用警告并标明接缝关系。
#[allow(dead_code)]
fn _track_local_seam(t: Arc<TrackLocalStaticSample>) -> Arc<dyn TrackLocal> {
    t
}
