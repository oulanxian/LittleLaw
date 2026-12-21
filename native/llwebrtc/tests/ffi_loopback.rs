//! llrtc C ABI loopback 联调:双 peer 经 FFI 完成
//! offer/answer/ICE-TCP trickle、DataChannel 输入往返、
//! H264/VP8/VP9 编码样本往返、I420 软编+软解、PCM16
//! 音频往返。只用 127.0.0.1(沙箱 UDP 发送被拦,走
//! ICE-TCP;udpAddr 显式关掉避免无用 candidate)。

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use llwebrtc::ffi::*;

#[derive(Debug, Clone)]
struct MediaFrame {
    kind: c_int,
    codec: c_int,
    keyframe: c_int,
    width: c_int,
    height: c_int,
    timestamp_ms: i64,
    data: Vec<u8>,
}

#[derive(Default)]
struct Sink {
    events: Mutex<Vec<String>>,
    media: Mutex<Vec<MediaFrame>>,
}

unsafe extern "C" fn on_event(userdata: *mut c_void, event_json: *const c_char) {
    let sink = &*(userdata as *const Sink);
    let text = CStr::from_ptr(event_json).to_string_lossy().into_owned();
    sink.events.lock().unwrap().push(text);
}

unsafe extern "C" fn on_media(
    userdata: *mut c_void,
    kind: c_int,
    codec: c_int,
    keyframe: c_int,
    width: c_int,
    height: c_int,
    timestamp_ms: i64,
    data: *const u8,
    len: usize,
) {
    let sink = &*(userdata as *const Sink);
    let bytes = std::slice::from_raw_parts(data, len).to_vec();
    sink.media.lock().unwrap().push(MediaFrame {
        kind,
        codec,
        keyframe,
        width,
        height,
        timestamp_ms,
        data: bytes,
    });
}

struct TestPeer {
    peer: *mut LlrtcPeer,
    sink: *mut Sink,
}

impl TestPeer {
    fn create(config_json: &str) -> TestPeer {
        let sink = Box::into_raw(Box::new(Sink::default()));
        let config = CString::new(config_json).unwrap();
        let mut peer: *mut LlrtcPeer = std::ptr::null_mut();
        let rc = unsafe {
            llrtc_peer_create(
                config.as_ptr(),
                Some(on_event),
                Some(on_media),
                sink as *mut c_void,
                &mut peer,
            )
        };
        assert_eq!(rc, 0, "create failed: {}", last_error());
        assert!(!peer.is_null());
        TestPeer { peer, sink }
    }
    fn sink(&self) -> &Sink {
        unsafe { &*self.sink }
    }
    fn events(&self) -> Vec<String> {
        self.sink().events.lock().unwrap().clone()
    }
    fn media(&self) -> Vec<MediaFrame> {
        self.sink().media.lock().unwrap().clone()
    }
    fn state(&self) -> String {
        let ptr = unsafe { llrtc_peer_connection_state(self.peer) };
        assert!(!ptr.is_null());
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for TestPeer {
    fn drop(&mut self) {
        unsafe {
            llrtc_peer_free(self.peer);
            drop(Box::from_raw(self.sink));
        }
    }
}

fn last_error() -> String {
    let ptr = llrtc_last_error();
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn config(send_video: &str, recv_video: bool, decode_vp8: bool) -> String {
    format!(
        r#"{{"iceServers":[],"sendVideoCodec":"{send_video}","recvVideo":{recv_video},
            "sendAudio":true,"recvAudio":true,"dataChannels":true,
            "decodeVp8":{decode_vp8},"udpAddr":null,"tcpAddr":"127.0.0.1:0"}}"#
    )
}

/// trickle 转发状态:已转发到第几条事件。
#[derive(Default)]
struct Trickle {
    a_forwarded: usize,
    b_forwarded: usize,
}

impl Trickle {
    fn pump(&mut self, a: &TestPeer, b: &TestPeer) {
        forward_candidates(a, b, &mut self.a_forwarded);
        forward_candidates(b, a, &mut self.b_forwarded);
    }
}

fn forward_candidates(from: &TestPeer, to: &TestPeer, forwarded: &mut usize) {
    let events = from.events();
    while *forwarded < events.len() {
        let text = &events[*forwarded];
        *forwarded += 1;
        let Ok(value) = llcore::json::parse(text) else {
            continue;
        };
        if value.get("type").and_then(|v| v.as_str()) != Some("iceCandidate") {
            continue;
        }
        let candidate = value
            .get("candidate")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mid = value
            .get("sdpMid")
            .and_then(|v| v.as_str())
            .map(|s| CString::new(s).unwrap());
        let index = value
            .get("sdpMLineIndex")
            .and_then(|v| v.as_i64())
            .map(|i| i as c_int)
            .unwrap_or(-1);
        let candidate_c = CString::new(candidate).unwrap();
        let rc = unsafe {
            llrtc_peer_add_ice_candidate(
                to.peer,
                candidate_c.as_ptr(),
                mid.as_ref().map(|m| m.as_ptr()).unwrap_or(std::ptr::null()),
                index,
            )
        };
        assert_eq!(rc, 0, "add_ice_candidate failed: {}", last_error());
    }
}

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

/// offer/answer + trickle,等双端 connected。返回 offer SDP。
fn connect(a: &TestPeer, b: &TestPeer) -> String {
    let mut out_sdp: *mut c_char = std::ptr::null_mut();
    let rc = unsafe { llrtc_peer_create_offer(a.peer, &mut out_sdp) };
    assert_eq!(rc, 0, "create_offer: {}", last_error());
    let offer = unsafe { CStr::from_ptr(out_sdp) }
        .to_string_lossy()
        .into_owned();
    unsafe { llrtc_string_free(out_sdp) };

    let offer_c = CString::new(offer.clone()).unwrap();
    let rc = unsafe { llrtc_peer_set_remote_description(b.peer, offer_c.as_ptr(), 1) };
    assert_eq!(rc, 0, "b set_remote(offer): {}", last_error());

    let mut out_sdp: *mut c_char = std::ptr::null_mut();
    let rc = unsafe { llrtc_peer_create_answer(b.peer, &mut out_sdp) };
    assert_eq!(rc, 0, "create_answer: {}", last_error());
    let answer = unsafe { CStr::from_ptr(out_sdp) }
        .to_string_lossy()
        .into_owned();
    unsafe { llrtc_string_free(out_sdp) };

    let answer_c = CString::new(answer).unwrap();
    let rc = unsafe { llrtc_peer_set_remote_description(a.peer, answer_c.as_ptr(), 0) };
    assert_eq!(rc, 0, "a set_remote(answer): {}", last_error());

    let mut trickle = Trickle::default();
    wait_until("both connected", Duration::from_secs(15), || {
        trickle.pump(a, b);
        a.state() == "connected" && b.state() == "connected"
    });
    trickle.pump(a, b);
    offer
}

fn send_data(peer: &TestPeer, label: &str, data: &[u8]) {
    let label_c = CString::new(label).unwrap();
    let rc =
        unsafe { llrtc_peer_send_data(peer.peer, label_c.as_ptr(), data.as_ptr(), data.len()) };
    assert_eq!(rc, 0, "send_data {label}: {}", last_error());
}

fn data_messages(peer: &TestPeer, label: &str) -> Vec<Vec<u8>> {
    peer.events()
        .iter()
        .filter_map(|text| llcore::json::parse(text).ok())
        .filter(|v| {
            v.get("type").and_then(|t| t.as_str()) == Some("dataChannel")
                && v.get("label").and_then(|l| l.as_str()) == Some(label)
        })
        .filter_map(|v| {
            v.get("dataBase64")
                .and_then(|d| d.as_str())
                .and_then(|b64| llcore::util::base64_decode(b64).ok())
        })
        .collect()
}

#[test]
fn ffi_h264_datachannel_audio_roundtrip() {
    let a = TestPeer::create(&config("h264", true, false));
    let b = TestPeer::create(&config("none", true, false));
    let offer = connect(&a, &b);

    // SDP:video m-line 第一 codec 为 H264(102),audio PCMU(0)。
    let video_line = offer
        .lines()
        .find(|l| l.starts_with("m=video"))
        .expect("offer has video m-line");
    assert!(
        video_line.starts_with("m=video 9 UDP/TLS/RTP/SAVPF 102"),
        "sendVideoCodec h264 must be first: {video_line}"
    );
    assert!(
        offer.contains("a=rtpmap:0 PCMU/8000"),
        "offer PCMU: {offer}"
    );
    assert!(offer.contains("m=application"), "offer datachannel m-line");

    // DataChannel:ll-input 双向,ll-pointer 单向。
    send_data(&a, "ll-input", b"hello-from-a");
    wait_until("b receives ll-input", Duration::from_secs(10), || {
        data_messages(&b, "ll-input")
            .iter()
            .any(|m| m == b"hello-from-a")
    });
    send_data(&b, "ll-input", b"hello-from-b");
    wait_until("a receives ll-input", Duration::from_secs(10), || {
        data_messages(&a, "ll-input")
            .iter()
            .any(|m| m == b"hello-from-b")
    });
    send_data(&a, "ll-pointer", b"pointer-move");
    wait_until("b receives ll-pointer", Duration::from_secs(10), || {
        data_messages(&b, "ll-pointer")
            .iter()
            .any(|m| m == b"pointer-move")
    });

    // track 事件:b 看到 video/h264 与 audio/pcmu(媒体到达后)。
    // H264 AU:SPS(640x480)+PPS+大 IDR(强制 FU-A 分片)。
    let sps: [u8; 9] = [0x67, 0x42, 0x00, 0x1f, 0xf4, 0x05, 0x01, 0xec, 0x80];
    let mut idr = vec![0x65];
    idr.extend_from_slice(b"LITTLELAW-H264-MARKER");
    idr.extend((0..6000u32).map(|i| (i % 251) as u8));
    let mut au = Vec::new();
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(&sps);
    au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x06, 0xe2]);
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(&idr);

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut received = None;
    while Instant::now() < deadline {
        let rc = unsafe { llrtc_peer_send_video(a.peer, 0, au.as_ptr(), au.len(), 33) };
        assert_eq!(rc, 0, "send_video h264: {}", last_error());
        std::thread::sleep(Duration::from_millis(50));
        received = b.media().into_iter().find(|f| f.kind == 0 && f.data == au);
        if received.is_some() {
            break;
        }
    }
    let frame = received.expect("b must receive exact H264 AU (FU-A reassembly)");
    assert_eq!(frame.codec, 0);
    assert_eq!(frame.keyframe, 1);
    assert_eq!((frame.width, frame.height), (640, 480));
    assert!(frame.timestamp_ms >= 0);

    // PCM16 音频:a 发 16k 正弦,b 收 kind=1 非静音。
    for chunk in 0..50 {
        let samples: Vec<i16> = (0..320)
            .map(|i| {
                let t = (chunk * 320 + i) as f64 / 16_000.0;
                (12_000.0 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as i16
            })
            .collect();
        let rc =
            unsafe { llrtc_peer_send_audio_pcm16(a.peer, samples.as_ptr(), samples.len(), 16_000) };
        assert_eq!(rc, 0, "send_audio: {}", last_error());
        std::thread::sleep(Duration::from_millis(10));
    }
    wait_until("b receives audio", Duration::from_secs(10), || {
        b.media().iter().filter(|f| f.kind == 1).count() >= 10
    });
    let audio: Vec<MediaFrame> = b.media().into_iter().filter(|f| f.kind == 1).collect();
    assert!(audio
        .iter()
        .all(|f| f.codec == 0 && f.width == 0 && f.height == 0));
    let max_abs = audio
        .iter()
        .flat_map(|f| f.data.chunks_exact(2))
        .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    assert!(max_abs > 6_000, "received audio too quiet: max {max_abs}");
    // 每包 20ms@16k = 320 样本 = 640 字节。
    assert!(
        audio.iter().any(|f| f.data.len() == 640),
        "expected 20ms audio packets, got lens {:?}",
        audio.iter().map(|f| f.data.len()).collect::<Vec<_>>()
    );

    // track 事件齐全。
    let events = b.events().join("\n");
    assert!(
        events.contains(r#""type":"track","kind":"video","codec":"h264""#),
        "{events}"
    );
    assert!(
        events.contains(r#""type":"track","kind":"audio","codec":"pcmu""#),
        "{events}"
    );
    assert!(events.contains(r#""type":"iceComplete""#), "{events}");
}

#[test]
fn ffi_vp8_sample_roundtrip() {
    let a = TestPeer::create(&config("vp8", true, false));
    let b = TestPeer::create(&config("none", true, false));
    let offer = connect(&a, &b);
    let video_line = offer.lines().find(|l| l.starts_with("m=video")).unwrap();
    assert!(
        video_line.starts_with("m=video 9 UDP/TLS/RTP/SAVPF 96"),
        "sendVideoCodec vp8 must be first: {video_line}"
    );
    // VP8 关键帧头(640x480)+ 标记 + 大载荷强制分片。
    let mut frame = vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0xe0, 0x01];
    frame.extend_from_slice(b"LITTLELAW-VP8-MARKER");
    frame.extend((0..3000u32).map(|i| (i % 241) as u8));
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut received = None;
    while Instant::now() < deadline {
        let rc = unsafe { llrtc_peer_send_video(a.peer, 1, frame.as_ptr(), frame.len(), 33) };
        assert_eq!(rc, 0, "send_video vp8: {}", last_error());
        std::thread::sleep(Duration::from_millis(50));
        received = b
            .media()
            .into_iter()
            .find(|f| f.kind == 0 && f.data == frame);
        if received.is_some() {
            break;
        }
    }
    let got = received.expect("b must receive exact VP8 frame");
    assert_eq!(got.codec, 1);
    assert_eq!(got.keyframe, 1);
    assert_eq!((got.width, got.height), (640, 480));
}

#[test]
fn ffi_vp9_sample_roundtrip() {
    let a = TestPeer::create(&config("vp9", true, false));
    let b = TestPeer::create(&config("none", true, false));
    connect(&a, &b);
    // VP9 帧载荷(打包器只加描述符,不解码):带标记大帧。
    let mut frame = vec![0x00, 0x49, 0x83, 0x42];
    frame.extend_from_slice(b"LITTLELAW-VP9-MARKER");
    frame.extend((0..3000u32).map(|i| (i % 239) as u8));
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut received = None;
    while Instant::now() < deadline {
        let rc = unsafe { llrtc_peer_send_video(a.peer, 2, frame.as_ptr(), frame.len(), 33) };
        assert_eq!(rc, 0, "send_video vp9: {}", last_error());
        std::thread::sleep(Duration::from_millis(50));
        received = b
            .media()
            .into_iter()
            .find(|f| f.kind == 0 && f.codec == 2 && f.data == frame);
        if received.is_some() {
            break;
        }
    }
    assert!(received.is_some(), "b must receive exact VP9 frame");
}

#[test]
fn ffi_i420_soft_encode_and_decode() {
    let a = TestPeer::create(&config("vp8", true, false));
    let b = TestPeer::create(&config("none", true, true));
    connect(&a, &b);
    // 320x240 I420 渐变帧。
    let (w, h) = (320usize, 240usize);
    let mut i420 = vec![0u8; w * h * 3 / 2];
    for y in 0..h {
        for x in 0..w {
            i420[y * w + x] = (x * 255 / w) as u8;
        }
    }
    for i in w * h..w * h * 3 / 2 {
        i420[i] = 128;
    }
    let rc = unsafe {
        llrtc_peer_send_video_i420(
            a.peer,
            i420.as_ptr(),
            i420.len(),
            w as c_int,
            h as c_int,
            33,
        )
    };
    if rc == LLRTC_ERR_UNSUPPORTED {
        // 无 libvpx:如实报错即合格(样本直通路径由 vp8 测试覆盖)。
        eprintln!(
            "libvpx unavailable, i420 soft encode unsupported: {}",
            last_error()
        );
        return;
    }
    assert_eq!(rc, 0, "send_video_i420: {}", last_error());
    // 持续送帧直到 b 收到编码样本 + 解码 I420。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut got_sample = false;
    let mut got_i420 = None;
    while Instant::now() < deadline {
        let rc = unsafe {
            llrtc_peer_send_video_i420(
                a.peer,
                i420.as_ptr(),
                i420.len(),
                w as c_int,
                h as c_int,
                33,
            )
        };
        assert_eq!(rc, 0, "send_video_i420: {}", last_error());
        std::thread::sleep(Duration::from_millis(40));
        let media = b.media();
        got_sample = media.iter().any(|f| f.kind == 0 && f.codec == 1);
        got_i420 = media.into_iter().find(|f| f.kind == 2);
        if got_sample && got_i420.is_some() {
            break;
        }
    }
    assert!(got_sample, "b must receive VP8 encoded sample");
    let decoded = got_i420.expect("b must receive decoded I420 (decodeVp8)");
    assert_eq!(decoded.codec, 1);
    assert_eq!((decoded.width, decoded.height), (320, 240));
    assert_eq!(decoded.data.len(), w * h * 3 / 2);
}

#[test]
fn ffi_error_cases() {
    // NULL 安全。
    unsafe {
        llrtc_peer_close(std::ptr::null_mut());
        llrtc_peer_free(std::ptr::null_mut());
        llrtc_string_free(std::ptr::null_mut());
        assert!(llrtc_peer_connection_state(std::ptr::null_mut()).is_null());
    }
    // 坏 config。
    let bad = CString::new(r#"{"sendVideoCodec":"av1"}"#).unwrap();
    let mut peer: *mut LlrtcPeer = std::ptr::null_mut();
    let rc =
        unsafe { llrtc_peer_create(bad.as_ptr(), None, None, std::ptr::null_mut(), &mut peer) };
    assert_eq!(rc, LLRTC_ERR_FORMAT);
    assert!(peer.is_null());
    assert!(!last_error().is_empty());

    let a = TestPeer::create(&config("h264", true, false));
    assert_eq!(a.state(), "new");
    // 未收到 offer 就 create_answer。
    let mut out_sdp: *mut c_char = std::ptr::null_mut();
    let rc = unsafe { llrtc_peer_create_answer(a.peer, &mut out_sdp) };
    assert_eq!(rc, LLRTC_ERR_STATE);
    assert!(!last_error().is_empty());
    // codec 与 config 不符。
    let data = [0x10u8, 0, 0];
    let rc = unsafe { llrtc_peer_send_video(a.peer, 1, data.as_ptr(), data.len(), 33) };
    assert_eq!(rc, LLRTC_ERR_UNSUPPORTED);
    // i420 + h264 config 不支持软编。
    let i420 = vec![128u8; 64 * 64 * 3 / 2];
    let rc = unsafe { llrtc_peer_send_video_i420(a.peer, i420.as_ptr(), i420.len(), 64, 64, 33) };
    assert_eq!(rc, LLRTC_ERR_UNSUPPORTED);
    // 通道尚不存在(offer 前)。
    let label = CString::new("ll-input").unwrap();
    let rc = unsafe { llrtc_peer_send_data(a.peer, label.as_ptr(), data.as_ptr(), data.len()) };
    assert_eq!(rc, LLRTC_ERR_STATE);
    // 参数错误。
    let rc = unsafe { llrtc_peer_send_video(a.peer, 0, std::ptr::null(), 0, 33) };
    assert_eq!(rc, LLRTC_ERR_ARG);
    let rc = unsafe {
        llrtc_peer_add_ice_candidate(
            a.peer,
            CString::new("candidate:x").unwrap().as_ptr(),
            std::ptr::null(),
            -2,
        )
    };
    assert_eq!(rc, LLRTC_ERR_ARG);
    // close 后操作报错,重复 close 安全。
    unsafe { llrtc_peer_close(a.peer) };
    unsafe { llrtc_peer_close(a.peer) };
    assert_eq!(a.state(), "closed");
    let rc = unsafe { llrtc_peer_create_offer(a.peer, &mut out_sdp) };
    assert_eq!(rc, LLRTC_ERR_STATE);
}
