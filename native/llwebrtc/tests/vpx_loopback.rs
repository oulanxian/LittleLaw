//! 真媒体 loopback 实测:合成桌面帧 → libvpx VP8/VP9
//! 真编码 → (a) llcore 信封分片 + LoopbackDataChannel →
//! MediaReceiver → 真解码;(b) 真 WebRTC 视频轨 RTP →
//! depacketize 重组 → 真解码。两条路都校验解码尺寸与
//! 像素平均绝对差(MAD),不是只看字节到达。
//!
//! 无 libvpx 的机器上跳过(probe 语义);本机有系统
//! libvpx 时真跑。WebRTC 路径走 ICE-TCP(沙箱 UDP 限制,
//! 见 loopback.rs 说明)。

use std::time::{Duration, Instant};

use llcore::error::Result as LlResult;
use llcore::remote::{Capability, Permissions, SessionInfo};
use llcore::remote_media::QosPolicy;
use llcore::remote_media::{NegotiatedCodec, VideoCodec};
use llcore::remote_pipeline::VideoEncoder;
use llcore::remote_pipeline::{
    BackpressureConfig, CapturedFrame, DataChannelConfig, FrameSource, LoopbackDataChannel,
    MediaReceiver, MediaSender, PayloadKind, PumpOutcome, ReceiveOutcome,
};
use llwebrtc::video_track::Depacketizer;
use llwebrtc::vpx::{
    build_fallback_encoder, probe, synthetic_desktop_frame, VpxDecoder, VpxEncoder,
};
use llwebrtc::{LlPeer, LlPeerConfig, Vp8Depacketizer, Vp9Depacketizer, WebRtcRuntime};

fn require_lib() -> bool {
    match probe() {
        Some(info) => {
            eprintln!("libvpx {} for loopback", info.version_str);
            true
        }
        None => {
            eprintln!("libvpx unavailable, skipping vpx loopback");
            false
        }
    }
}

fn mad(a: &[u8], b: &[u8]) -> f64 {
    let n = a.len().min(b.len());
    let sum: u64 = (0..n)
        .map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs() as u64)
        .sum();
    sum as f64 / n.max(1) as f64
}

struct DesktopSource {
    width: u32,
    height: u32,
    seq: u64,
    remaining: u64,
}

impl FrameSource for DesktopSource {
    fn next_frame(&mut self) -> LlResult<Option<CapturedFrame>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        self.seq += 1;
        Ok(Some(synthetic_desktop_frame(
            self.width,
            self.height,
            self.seq,
        )))
    }
    fn name(&self) -> &'static str {
        "synthetic-desktop"
    }
}

fn session(id: u64) -> SessionInfo {
    SessionInfo {
        session_id: id,
        peer_fingerprint: "test-fingerprint".into(),
        peer_name: "loopback".into(),
        capability: Capability::FullControl,
        permissions: Permissions::all(),
        started_ms: 0,
        unattended: false,
        safety_code: "000000".into(),
    }
}

/// (a) DataChannel 信封路径:协商档位为软 VP9(链首硬
/// H264 无实例自动降级),30 帧全程真编解码。
#[test]
fn datachannel_pipeline_real_vpx() {
    if !require_lib() {
        return;
    }
    let (w, h) = (640u32, 480u32);
    let tier = |codec, hw| NegotiatedCodec {
        codec,
        encode_hw: hw,
        decode_hw: false,
    };
    let chain = vec![
        tier(VideoCodec::H264, true),
        tier(VideoCodec::Vp9, false),
        tier(VideoCodec::Vp8, false),
    ];
    let mut encoder = build_fallback_encoder(chain).unwrap();
    assert_eq!(encoder.current().codec, VideoCodec::Vp9);
    let negotiated = encoder.current();

    let (mut host_ch, mut ctrl_ch) = LoopbackDataChannel::pair(DataChannelConfig::media());
    let mut sender = MediaSender::new(
        Some(negotiated),
        w,
        h,
        30,
        BackpressureConfig::default(),
        false, // 不允许原始帧兜底:必须是真码流
    )
    .unwrap();
    sender.authorize(session(42));
    let mut receiver = MediaReceiver::new(Some(negotiated), false);
    receiver.authorize(session(42));
    let mut decoder = VpxDecoder::new(VideoCodec::Vp9).unwrap();
    let mut source = DesktopSource {
        width: w,
        height: h,
        seq: 0,
        remaining: 30,
    };

    let started = Instant::now();
    let mut decoded = 0usize;
    let mut total_payload = 0usize;
    for i in 0..30i64 {
        let outcome = sender
            .pump(&mut source, &mut encoder, &mut host_ch, i * 34)
            .unwrap();
        assert!(
            matches!(outcome, PumpOutcome::Sent { .. }),
            "frame {i} not sent: {outcome:?}"
        );
        // 主控侧排空通道 → 重组 → 解码 → 像素校验。
        while let Some(msg) = llcore::remote_pipeline::DataChannel::try_recv(&mut ctrl_ch) {
            match receiver.on_message(&msg, i * 34).unwrap() {
                ReceiveOutcome::Frame(frame) => {
                    assert_eq!(frame.payload_kind, PayloadKind::Bitstream(VideoCodec::Vp9));
                    total_payload += frame.payload.len();
                    let frames = decoder.decode(&frame.payload).unwrap();
                    assert_eq!(frames.len(), 1);
                    assert_eq!((frames[0].width, frames[0].height), (w, h));
                    let src = synthetic_desktop_frame(w, h, frame.sequence);
                    let m = mad(&frames[0].to_bgra(), &src.data);
                    assert!(m < 12.0, "seq {} MAD {m:.2}", frame.sequence);
                    decoded += 1;
                }
                ReceiveOutcome::PendingFragment => {}
                ReceiveOutcome::Dropped(reason) => {
                    panic!("frame dropped at receiver: {reason:?}")
                }
            }
        }
    }
    let elapsed = started.elapsed();
    eprintln!(
        "datachannel vp9 640x480: {decoded}/30 decoded, payload {total_payload}B, \
         {:.0}kbps@30fps, pipeline {:.1}ms/frame",
        total_payload as f64 * 8.0 / 30.0 * 30.0 / 1000.0,
        elapsed.as_millis() as f64 / 30.0
    );
    assert_eq!(decoded, 30);
    assert_eq!(sender.stats().frames_sent, 30);
    assert_eq!(receiver.stats().frames_received, 30);
}

// ---------------------------------------------------------------------
// (b) 真 WebRTC 视频轨
// ---------------------------------------------------------------------

fn wait_until<F: FnMut() -> bool>(what: &str, timeout: Duration, mut f: F) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timeout waiting for {what}");
}

fn loopback_config() -> LlPeerConfig {
    LlPeerConfig {
        udp_addr: None,
        tcp_addr: Some("127.0.0.1:0".to_string()),
        ..Default::default()
    }
}

fn exchange(a: &LlPeer, b: &LlPeer) {
    let offer = a.create_offer().unwrap();
    a.set_local_description(&offer, true).unwrap();
    wait_until("a gathering", Duration::from_secs(10), || {
        a.ice_gathering_complete()
    });
    let offer_sdp = a.local_description().unwrap();
    b.set_remote_description(&offer_sdp, true).unwrap();
    let answer = b.create_answer().unwrap();
    b.set_local_description(&answer, false).unwrap();
    wait_until("b gathering", Duration::from_secs(10), || {
        b.ice_gathering_complete()
    });
    let answer_sdp = b.local_description().unwrap();
    a.set_remote_description(&answer_sdp, false).unwrap();
}

/// 编码 → 视频轨 → RTP → depacketize → 解码。
/// 首帧可能在远端轨事件派发前丢失:解码失败/无画面时
/// 按真实管线口径请求关键帧(force)并重建解码器,
/// 直到画面恢复——这同时实测了 PLI 恢复路径。
fn webrtc_track_real_codec(codec: VideoCodec) {
    let (w, h, fps) = (640u32, 480u32, 30u32);
    let runtime = WebRtcRuntime::new().unwrap();
    let a = LlPeer::new(runtime.clone(), loopback_config()).unwrap();
    let b = LlPeer::new(runtime.clone(), loopback_config()).unwrap();
    let mut writer = a.add_video_track(codec).unwrap();
    let _dc = a
        .create_data_channel(DataChannelConfig::input_reliable())
        .unwrap();
    exchange(&a, &b);

    let mut encoder = VpxEncoder::new(codec).unwrap();
    let policy = QosPolicy {
        bitrate_bps: llcore::remote_media::VideoQos::ceiling_bps(codec, w, h, fps) / 2,
        fps,
        scale_divisor: 1,
        force_keyframe: false,
    };
    let mut depacketizer: Box<dyn Depacketizer> = match codec {
        VideoCodec::Vp8 => Box::new(Vp8Depacketizer::new()),
        _ => Box::new(Vp9Depacketizer::new()),
    };
    let mut decoder = VpxDecoder::new(codec).unwrap();
    let mut b_track = None;
    let mut decoded = 0usize;
    let mut keyframe_requests = 0usize;
    let mut force_keyframe = true;
    let mut total_payload = 0usize;
    let started = Instant::now();

    for seq in 1..=120u64 {
        let frame = synthetic_desktop_frame(w, h, seq);
        let encoded = encoder
            .encode(&frame, &policy, force_keyframe)
            .unwrap()
            .expect("encoder emits per frame");
        force_keyframe = false;
        total_payload += encoded.payload.len();
        writer
            .write_encoded(&encoded, Duration::from_millis(33))
            .unwrap();
        std::thread::sleep(Duration::from_millis(16));

        if b_track.is_none() {
            let mut tracks = b.take_remote_tracks();
            if !tracks.is_empty() {
                b_track = Some(tracks.remove(0));
            }
        }
        if let Some(track) = &mut b_track {
            while let Some(packet) = track.try_recv_packet() {
                match depacketizer.push(&packet) {
                    Ok(Some(bitstream)) => match decoder.decode(&bitstream) {
                        Ok(frames) => {
                            for df in frames {
                                assert_eq!((df.width, df.height), (w, h));
                                if decoded == 0 {
                                    // 首个解出画面做像素校验(与
                                    // 同序号源帧比对需帧序号对齐,
                                    // 这里用渐变背景的粗校验:
                                    // MAD 对任一近期源帧都应较小)。
                                    let src = synthetic_desktop_frame(w, h, seq);
                                    let m = mad(&df.to_bgra(), &src.data);
                                    assert!(m < 20.0, "{codec:?} first frame MAD {m:.2}");
                                }
                                decoded += 1;
                            }
                        }
                        Err(_) => {
                            // 参考帧缺失:PLI 恢复。
                            keyframe_requests += 1;
                            force_keyframe = true;
                            depacketizer.reset();
                            decoder = VpxDecoder::new(codec).unwrap();
                        }
                    },
                    Ok(None) => {}
                    Err(_) => {
                        keyframe_requests += 1;
                        force_keyframe = true;
                        depacketizer.reset();
                    }
                }
            }
        }
        if decoded >= 30 {
            break;
        }
        // 长时间无画面:主动请求关键帧。
        if seq % 30 == 0 && decoded == 0 {
            force_keyframe = true;
            keyframe_requests += 1;
        }
    }
    let elapsed = started.elapsed();
    eprintln!(
        "webrtc track {codec:?} 640x480: decoded {decoded}, keyframe_requests \
         {keyframe_requests}, depacketizer_dropped {}, payload {total_payload}B, \
         wall {:.2}s",
        depacketizer.dropped_frames(),
        elapsed.as_secs_f64()
    );
    assert!(
        decoded >= 30,
        "{codec:?} only decoded {decoded} frames over webrtc track"
    );
    a.close();
    b.close();
}

#[test]
fn webrtc_track_real_vp8() {
    if !require_lib() {
        return;
    }
    webrtc_track_real_codec(VideoCodec::Vp8);
}

#[test]
fn webrtc_track_real_vp9() {
    if !require_lib() {
        return;
    }
    webrtc_track_real_codec(VideoCodec::Vp9);
}
