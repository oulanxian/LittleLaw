//! 真 WebRTC loopback 联调:两个 PeerConnection 在
//! 127.0.0.1 上建链,DataChannel 互发 + VP8 视频轨
//! sample 写入 → 对端收到 RTP payload。
//!
//! 信令用非 trickle 交换(等 ICE gathering 完成再交换
//! 含 candidate 的 SDP),与 llcore webrtc_bridge 的
//! trickle 路径共用同一 LlPeer 门面,此处只验媒体面。

use std::time::{Duration, Instant};

use llcore::remote_media::VideoCodec;
use llcore::remote_pipeline::{DataChannel, DataChannelConfig, EncodedFrame, PayloadKind};
use llwebrtc::{LlPeer, LlPeerConfig, WebRtcRuntime};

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
    // 本机沙箱防火墙拦 UDP 发送(EPERM),loopback 走
    // ICE-TCP;UDP 路径在真机/普通网络上走同一门面,
    // 此处未验证(见 llwebrtc README 边界)。
    LlPeerConfig {
        udp_addr: None,
        tcp_addr: Some("127.0.0.1:0".to_string()),
        ..Default::default()
    }
}

/// offer/answer 非 trickle 交换。
fn exchange(a: &LlPeer, b: &LlPeer) {
    let offer = a.create_offer().unwrap();
    a.set_local_description(&offer, true).unwrap();
    wait_until("a gathering", Duration::from_secs(10), || {
        a.ice_gathering_complete()
    });
    let offer_sdp = a.local_description().unwrap();
    assert!(offer_sdp.contains("a=candidate"), "offer has no candidate");
    b.set_remote_description(&offer_sdp, true).unwrap();
    let answer = b.create_answer().unwrap();
    b.set_local_description(&answer, false).unwrap();
    wait_until("b gathering", Duration::from_secs(10), || {
        b.ice_gathering_complete()
    });
    let answer_sdp = b.local_description().unwrap();
    a.set_remote_description(&answer_sdp, false).unwrap();
}

#[test]
fn loopback_data_channel_and_vp8_track() {
    let runtime = WebRtcRuntime::new().unwrap();
    let a = LlPeer::new(runtime.clone(), loopback_config()).unwrap();
    let b = LlPeer::new(runtime.clone(), loopback_config()).unwrap();

    // A 建三类通道 + VP8 视频轨(协商前)。
    let mut a_input = a
        .create_data_channel(DataChannelConfig::input_reliable())
        .unwrap();
    let mut a_pointer = a
        .create_data_channel(DataChannelConfig::input_pointer())
        .unwrap();
    let mut a_media = a.create_data_channel(DataChannelConfig::media()).unwrap();
    let mut writer = a.add_video_track(VideoCodec::Vp8).unwrap();

    exchange(&a, &b);

    // B 收到三条通道,按 label 分拣。
    let mut b_channels = Vec::new();
    wait_until("b data channels", Duration::from_secs(10), || {
        b_channels.extend(b.take_data_channels());
        b_channels.len() >= 3
    });
    let mut b_input = None;
    let mut b_pointer = None;
    let mut b_media = None;
    for ch in b_channels {
        match ch.config().label.as_str() {
            "littlelaw-remote-input" => b_input = Some(ch),
            "littlelaw-remote-pointer" => b_pointer = Some(ch),
            "littlelaw-remote-media" => b_media = Some(ch),
            other => panic!("unexpected channel label {other}"),
        }
    }
    let mut b_input = b_input.unwrap();
    let mut b_pointer = b_pointer.unwrap();
    let mut b_media = b_media.unwrap();
    // 配置回填校验:指针通道无序不重传。
    assert!(!b_pointer.config().ordered);
    assert_eq!(b_pointer.config().max_retransmits, Some(0));
    assert!(b_input.config().ordered);

    wait_until("channels open", Duration::from_secs(10), || {
        a_input.is_open() && b_input.is_open() && a_media.is_open() && b_media.is_open()
    });

    // 可靠通道双向互发。
    a_input.send(b"hello-from-a").unwrap();
    let mut got = None;
    wait_until("b receives input", Duration::from_secs(5), || {
        got = b_input.try_recv();
        got.is_some()
    });
    assert_eq!(got.unwrap(), b"hello-from-a");
    b_input.send(b"hello-from-b").unwrap();
    let mut got = None;
    wait_until("a receives input", Duration::from_secs(5), || {
        got = a_input.try_recv();
        got.is_some()
    });
    assert_eq!(got.unwrap(), b"hello-from-b");

    // 指针通道(无序不重传)单向。
    wait_until("pointer open", Duration::from_secs(5), || {
        a_pointer.is_open() && b_pointer.is_open()
    });
    a_pointer.send(b"pointer-move").unwrap();
    let mut got = None;
    wait_until("b receives pointer", Duration::from_secs(5), || {
        got = b_pointer.try_recv();
        got.is_some()
    });
    assert_eq!(got.unwrap(), b"pointer-move");

    // 媒体通道大帧:16KiB(webrtc-rs 入站上限)与
    // 64KiB(llcore MAX_FRAME_BYTES)各一帧。
    for size in [16 * 1024usize, 64 * 1024] {
        let payload = vec![0x5Au8; size];
        a_media.send(&payload).unwrap();
        let mut got = None;
        wait_until("b receives media frame", Duration::from_secs(5), || {
            got = b_media.try_recv();
            got.is_some()
        });
        let got = got.unwrap();
        assert_eq!(got.len(), size, "media frame size {size} truncated");
        assert!(got.iter().all(|&x| x == 0x5A));
    }

    // VP8 视频轨:sample 写入 → B 收到含标记的 RTP payload。
    // 先写帧再等 on_track:远端轨事件可能在首包到达后才派发。
    // 最小 VP8 关键帧头 + 标记(打包器只做 RTP 分片,
    // 不解码;真实码流由平台编码器产出)。
    let mut vp8 = vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0xe0, 0x01];
    vp8.extend_from_slice(b"LITTLELAW-VP8-MARKER");
    for seq in 1..=3u64 {
        writer
            .write_encoded(
                &EncodedFrame {
                    payload_kind: PayloadKind::Bitstream(VideoCodec::Vp8),
                    keyframe: seq == 1,
                    display_id: 0,
                    width: 640,
                    height: 480,
                    timestamp_ms: seq as i64 * 33,
                    sequence: seq,
                    payload: vp8.clone(),
                },
                Duration::from_millis(33),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(40));
    }
    let mut b_tracks = Vec::new();
    wait_until("b remote track", Duration::from_secs(10), || {
        b_tracks.extend(b.take_remote_tracks());
        !b_tracks.is_empty()
    });
    let mut b_track = b_tracks.into_iter().next().unwrap();
    assert_eq!(writer.frames_written(), 3);
    let mut received = Vec::new();
    wait_until("b receives rtp", Duration::from_secs(5), || {
        while let Some(p) = b_track.try_recv_payload() {
            received.extend_from_slice(&p);
        }
        received
            .windows(b"LITTLELAW-VP8-MARKER".len())
            .any(|w| w == b"LITTLELAW-VP8-MARKER")
    });
    assert!(b_track.packets_received() >= 1);

    // codec 不符的帧拒绝上轨。
    let bad = EncodedFrame {
        payload_kind: PayloadKind::Bitstream(VideoCodec::H264),
        keyframe: true,
        display_id: 0,
        width: 640,
        height: 480,
        timestamp_ms: 0,
        sequence: 99,
        payload: vec![0, 0, 0, 1, 0x67],
    };
    assert!(writer
        .write_encoded(&bad, Duration::from_millis(33))
        .is_err());

    a.close();
    b.close();
}

#[test]
fn loopback_h264_track() {
    let runtime = WebRtcRuntime::new().unwrap();
    let a = LlPeer::new(runtime.clone(), loopback_config()).unwrap();
    let b = LlPeer::new(runtime.clone(), loopback_config()).unwrap();
    let mut writer = a.add_video_track(VideoCodec::H264).unwrap();
    // 仅为建链需要一条通道(纯媒体协商亦可,此处复用路径)。
    let _dc = a
        .create_data_channel(DataChannelConfig::input_reliable())
        .unwrap();
    exchange(&a, &b);
    // Annex-B: SPS + PPS + IDR(假载荷带标记,打包器按
    // NAL 切分,不解码)。
    let mut au = Vec::new();
    au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f]);
    au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x06, 0xe2]);
    au.extend_from_slice(&[0, 0, 0, 1, 0x65]);
    au.extend_from_slice(b"LITTLELAW-H264-MARKER");
    for seq in 1..=3u64 {
        writer
            .write_encoded(
                &EncodedFrame {
                    payload_kind: PayloadKind::Bitstream(VideoCodec::H264),
                    keyframe: true,
                    display_id: 0,
                    width: 1280,
                    height: 720,
                    timestamp_ms: seq as i64 * 33,
                    sequence: seq,
                    payload: au.clone(),
                },
                Duration::from_millis(33),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(40));
    }
    // 边写边等:首包可能在远端轨事件派发前到达而被丢,
    // 持续写帧直到收到标记(真实管线本就持续出帧)。
    let mut b_track = None;
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seq = 10u64;
    while Instant::now() < deadline {
        seq += 1;
        let _ = writer.write_encoded(
            &EncodedFrame {
                payload_kind: PayloadKind::Bitstream(VideoCodec::H264),
                keyframe: true,
                display_id: 0,
                width: 1280,
                height: 720,
                timestamp_ms: seq as i64 * 33,
                sequence: seq,
                payload: au.clone(),
            },
            Duration::from_millis(33),
        );
        if b_track.is_none() {
            let mut tracks = b.take_remote_tracks();
            if !tracks.is_empty() {
                b_track = Some(tracks.remove(0));
            }
        }
        if let Some(track) = b_track.as_mut() {
            while let Some(p) = track.try_recv_payload() {
                received.extend_from_slice(&p);
            }
            if received
                .windows(b"LITTLELAW-H264-MARKER".len())
                .any(|w| w == b"LITTLELAW-H264-MARKER")
            {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        received
            .windows(b"LITTLELAW-H264-MARKER".len())
            .any(|w| w == b"LITTLELAW-H264-MARKER"),
        "h264 marker not received, {} bytes payload",
        received.len()
    );
    a.close();
    b.close();
}
