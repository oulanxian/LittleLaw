//! 远控 WebRTC 信令载体 + 真媒体轨 loopback:被控发
//! offer(持有 VP8 视频轨 + 输入 DataChannel),SDP/ICE
//! 全部经 llcore `remote_webrtc` 载体 JSON 往返(trickle,
//! 非等 gathering 完成的全量 SDP),主控 answer 后双向
//! trickle,验 DataChannel 输入与 RTP 视频 payload 到达。
//!
//! 这是壳侧接线的参考形状:facade remote.webrtcOffer/
//! Answer/Ice 出站、remoteWebRtc* 事件入站,壳把事件字段
//! 喂 LlPeer(桌面)或平台 PC(移动),本地 SDP/candidate
//! 反向回注。仅 127.0.0.1,不扫网段。

use std::time::{Duration, Instant};

use llcore::json;
use llcore::remote_media::VideoCodec;
use llcore::remote_pipeline::{DataChannel, DataChannelConfig, EncodedFrame, PayloadKind};
use llcore::remote_webrtc::RemoteWebRtcSignal;
use llwebrtc::{LlPeer, LlPeerConfig, WebRtcRuntime};

const SESSION_ID: u64 = 0x4c4c_5742_5254_4301;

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
    // 与 loopback.rs 同口径:沙箱拦 UDP,走 ICE-TCP。
    LlPeerConfig {
        udp_addr: None,
        tcp_addr: Some("127.0.0.1:0".to_string()),
        ..Default::default()
    }
}

/// 信令经载体 JSON 文本往返(模拟 rendezvous/DirectSignal)。
fn via_carrier(signal: RemoteWebRtcSignal) -> RemoteWebRtcSignal {
    let text = signal.to_payload().unwrap().to_json();
    let parsed = json::parse(&text).unwrap();
    RemoteWebRtcSignal::from_payload(&parsed).unwrap()
}

/// 把一端新收集的 candidate 以载体形式 trickle 给对端,
/// 返回本轮条数。
fn trickle(from: &LlPeer, to: &LlPeer) -> usize {
    let candidates = from.take_ice_candidates();
    let count = candidates.len();
    for init in candidates {
        let signal = via_carrier(RemoteWebRtcSignal::Ice {
            session_id: SESSION_ID,
            candidate: init.candidate,
            sdp_mid: init.sdp_mid,
            sdp_mline_index: init.sdp_mline_index,
        });
        if let RemoteWebRtcSignal::Ice {
            candidate,
            sdp_mid,
            sdp_mline_index,
            ..
        } = signal
        {
            // 远端描述未设置时 add 可能失败,壳侧应缓冲;
            // 本测试在 offer/answer 交换后才 trickle。
            let _ = to.add_ice_candidate_parts(&candidate, sdp_mid.as_deref(), sdp_mline_index);
        }
    }
    count
}

#[test]
fn host_offer_trickle_media_loopback() {
    let runtime = WebRtcRuntime::new().unwrap();
    let host = LlPeer::new(runtime.clone(), loopback_config()).unwrap();
    let controller = LlPeer::new(runtime.clone(), loopback_config()).unwrap();

    // 被控:视频轨 + 输入通道,协商前建好(被控发 offer)。
    let mut writer = host.add_video_track(VideoCodec::Vp8).unwrap();
    let mut host_input = host
        .create_data_channel(DataChannelConfig::input_reliable())
        .unwrap();

    // offer 经载体到主控(此时 SDP 不含 candidate,trickle 后补)。
    let offer_sdp = host.create_offer().unwrap();
    host.set_local_description(&offer_sdp, true).unwrap();
    let offer = via_carrier(RemoteWebRtcSignal::Offer {
        session_id: SESSION_ID,
        sdp: offer_sdp,
    });
    let RemoteWebRtcSignal::Offer { sdp, .. } = offer else {
        panic!("carrier changed offer type");
    };
    controller.set_remote_description(&sdp, true).unwrap();

    // 主控 answer 经载体回被控。
    let answer_sdp = controller.create_answer().unwrap();
    controller
        .set_local_description(&answer_sdp, false)
        .unwrap();
    let answer = via_carrier(RemoteWebRtcSignal::Answer {
        session_id: SESSION_ID,
        sdp: answer_sdp,
    });
    let RemoteWebRtcSignal::Answer { sdp, .. } = answer else {
        panic!("carrier changed answer type");
    };
    host.set_remote_description(&sdp, false).unwrap();

    // 双向 trickle 直到两端 gathering 完成且通道打开。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut ctrl_channels = Vec::new();
    while Instant::now() < deadline {
        trickle(&host, &controller);
        trickle(&controller, &host);
        ctrl_channels.extend(controller.take_data_channels());
        if host_input.is_open()
            && ctrl_channels
                .iter()
                .any(|c: &llwebrtc::WebRtcDataChannel| c.is_open())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    // 收尾 trickle + iceComplete 载体往返。
    trickle(&host, &controller);
    trickle(&controller, &host);
    assert!(matches!(
        via_carrier(RemoteWebRtcSignal::IceComplete {
            session_id: SESSION_ID
        }),
        RemoteWebRtcSignal::IceComplete { .. }
    ));
    assert!(host_input.is_open(), "host input channel not open");
    let mut ctrl_input = ctrl_channels
        .into_iter()
        .find(|c| c.config().label == "littlelaw-remote-input")
        .expect("controller receives input channel");
    wait_until("controller input open", Duration::from_secs(5), || {
        ctrl_input.is_open()
    });

    // 输入走 DataChannel(主控 → 被控),不再占信令通道。
    ctrl_input.send(b"pointer-down-0.5-0.5").unwrap();
    let mut got = None;
    wait_until("host receives input", Duration::from_secs(5), || {
        got = host_input.try_recv();
        got.is_some()
    });
    assert_eq!(got.unwrap(), b"pointer-down-0.5-0.5");

    // 视频轨 RTP payload 到主控(持续写帧等 on_track)。
    let mut vp8 = vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0xe0, 0x01];
    vp8.extend_from_slice(b"LITTLELAW-WEBRTC-TRACK");
    let mut track = None;
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seq = 0u64;
    while Instant::now() < deadline {
        seq += 1;
        let _ = writer.write_encoded(
            &EncodedFrame {
                payload_kind: PayloadKind::Bitstream(VideoCodec::Vp8),
                keyframe: seq == 1,
                display_id: 0,
                width: 1280,
                height: 720,
                timestamp_ms: seq as i64 * 33,
                sequence: seq,
                payload: vp8.clone(),
            },
            Duration::from_millis(33),
        );
        if track.is_none() {
            let mut tracks = controller.take_remote_tracks();
            if !tracks.is_empty() {
                track = Some(tracks.remove(0));
            }
        }
        if let Some(t) = track.as_mut() {
            while let Some(p) = t.try_recv_payload() {
                received.extend_from_slice(&p);
            }
            if received
                .windows(b"LITTLELAW-WEBRTC-TRACK".len())
                .any(|w| w == b"LITTLELAW-WEBRTC-TRACK")
            {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        received
            .windows(b"LITTLELAW-WEBRTC-TRACK".len())
            .any(|w| w == b"LITTLELAW-WEBRTC-TRACK"),
        "vp8 track marker not received over trickle-negotiated PC, {} bytes",
        received.len()
    );

    host.close();
    controller.close();
}
