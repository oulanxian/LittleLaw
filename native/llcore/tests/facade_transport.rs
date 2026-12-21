//! facade transport 真启动集成测试:两个 llcore_engine 句柄
//! (transport.enabled)本机回环 UDP 互发现 → 异步配对 →
//! 在线直连 → 消息双向投递 → 对端停机时排队 → 重启后补投。
//! 证明壳只绑 facade C ABI 即可真在线、真投递,不再是
//! sans-IO 排队无人送。另含远控信令经真节点 send_signal
//! 真路由(transportRouted=true)与未配中转时排队如实标注。

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use llcore::facade_ffi::{llcore_engine_call, llcore_engine_close, llcore_engine_create};
use llcore::json::{self, Value};

fn create(config: &str) -> *mut c_void {
    let mut handle: *mut c_void = ptr::null_mut();
    let code = unsafe { llcore_engine_create(config.as_ptr(), config.len(), &mut handle) };
    assert_eq!(
        code, 0,
        "engine create failed: {config}: {}",
        llcore::error::last_error_message()
    );
    assert!(!handle.is_null());
    handle
}

fn call(handle: *mut c_void, req: &str) -> Value {
    let mut out_len = 0usize;
    let code = unsafe {
        llcore_engine_call(
            handle,
            req.as_ptr(),
            req.len(),
            ptr::null_mut(),
            0,
            &mut out_len,
        )
    };
    assert_eq!(code, -6, "probe should ask for buffer: {req}");
    let mut buf = vec![0u8; out_len];
    let mut len2 = 0usize;
    let code = unsafe {
        llcore_engine_call(
            handle,
            req.as_ptr(),
            req.len(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len2,
        )
    };
    assert_eq!(code, 0, "call failed: {req}");
    json::parse(std::str::from_utf8(&buf[..len2]).unwrap()).unwrap()
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or_else(|| panic!("missing string field {key} in {}", v.to_json()))
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(|x| x.as_array())
        .unwrap_or_else(|| panic!("missing array field {key} in {}", v.to_json()))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "llcore-facade-transport-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(dir: &PathBuf, name: &str, discovery_port: u16, target_port: u16) -> String {
    format!(
        r#"{{"dataDir":{},"deviceName":"{}","deviceModel":"test","useVault":false,"transport":{{"enabled":true,"grpcPort":0,"bindIp":"127.0.0.1","discoveryPort":{},"discoveryTargets":["127.0.0.1:{}"],"announceIntervalMs":500,"scanIntervalMs":5000,"heartbeatIntervalMs":2000}}}}"#,
        Value::str(dir.to_string_lossy()).to_json(),
        name,
        discovery_port,
        target_port
    )
}

fn wait_for(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("wait_for timeout: {what}");
}

fn discovered_ids(handle: *mut c_void) -> Vec<String> {
    let out = call(handle, r#"{"method":"discovery.current"}"#);
    arr(&out, "devices")
        .iter()
        .filter_map(|d| {
            d.get("info")
                .and_then(|i| i.get("deviceId"))
                .and_then(|x| x.as_str())
                .map(|x| x.to_string())
        })
        .collect()
}

fn link_kind(handle: *mut c_void, peer_id: &str) -> String {
    let out = call(
        handle,
        &format!(r#"{{"method":"sync.linkKind","peerId":"{peer_id}"}}"#),
    );
    s(&out, "kind").to_string()
}

fn messages_contain(handle: *mut c_void, conv_id: &str, text: &str) -> bool {
    let out = call(
        handle,
        &format!(r#"{{"method":"store.listMessages","convId":"{conv_id}","limit":50}}"#),
    );
    // store 转发为裸数组。
    match &out {
        Value::Array(items) => items
            .iter()
            .any(|m| m.get("text").and_then(|t| t.as_str()) == Some(text)),
        _ => false,
    }
}

#[test]
fn facade_transport_discovery_pair_message_and_queued_redelivery() {
    let dir_a = temp_dir("a");
    let dir_b = temp_dir("b");
    let (port_a, port_b) = (free_udp_port(), free_udp_port());
    let a = create(&config(&dir_a, "桌面A", port_a, port_b));
    let b = create(&config(&dir_b, "桌面B", port_b, port_a));

    let info_a = call(a, r#"{"method":"engine.info"}"#);
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    assert_eq!(
        info_a.get("transportRunning"),
        Some(&Value::Bool(true)),
        "transport 应真启动: {}",
        info_a.to_json()
    );
    assert!(info_a.get("grpcPort").and_then(|x| x.as_i64()).unwrap() > 0);
    let (id_a, id_b) = (
        s(&info_a, "deviceId").to_string(),
        s(&info_b, "deviceId").to_string(),
    );

    // 1) UDP 互发现
    wait_for("互相发现", Duration::from_secs(15), || {
        discovered_ids(a).contains(&id_b) && discovered_ids(b).contains(&id_a)
    });

    // 2) 异步配对:A 发起,B 轮询 pending 并同意,A 收 pairCompleted
    let started = call(
        a,
        &format!(r#"{{"method":"pairing.requestPair","deviceId":"{id_b}"}}"#),
    );
    assert_eq!(s(&started, "status"), "started");
    let mut pair_done = false;
    wait_for("配对完成", Duration::from_secs(20), || {
        let pending = call(b, r#"{"method":"pairing.pendingRequests"}"#);
        for p in arr(&pending, "pending") {
            let request_id = s(p, "requestId").to_string();
            call(
                b,
                &format!(
                    r#"{{"method":"pairing.respond","requestId":"{request_id}","accept":true}}"#
                ),
            );
        }
        let events = call(a, r#"{"method":"engine.pollEvents"}"#);
        if arr(&events, "events").iter().any(|e| {
            e.get("type").and_then(|t| t.as_str()) == Some("pairCompleted")
                && e.get("accepted") == Some(&Value::Bool(true))
        }) {
            pair_done = true;
        }
        pair_done
    });

    // 3) 双方在线直连
    wait_for("双方在线", Duration::from_secs(15), || {
        link_kind(a, &id_b) == "direct" && link_kind(b, &id_a) == "direct"
    });
    let info_a2 = call(a, r#"{"method":"engine.info"}"#);
    assert!(
        arr(&info_a2, "onlinePeerIds")
            .iter()
            .any(|x| x.as_str() == Some(id_b.as_str())),
        "onlinePeerIds 应含 B"
    );

    // 4) 消息双向真投递
    let conv_id = {
        let mut parts = [id_a.as_str(), id_b.as_str()];
        parts.sort();
        format!("{}:{}", parts[0], parts[1])
    };
    let sent = call(
        a,
        &format!(r#"{{"method":"sync.sendText","peerId":"{id_b}","text":"hello-from-a"}}"#),
    );
    assert_eq!(s(&sent, "linkKind"), "direct");
    wait_for("B 收到 A 消息", Duration::from_secs(10), || {
        messages_contain(b, &conv_id, "hello-from-a")
    });
    call(
        b,
        &format!(r#"{{"method":"sync.sendText","peerId":"{id_a}","text":"hello-from-b"}}"#),
    );
    wait_for("A 收到 B 消息", Duration::from_secs(10), || {
        messages_contain(a, &conv_id, "hello-from-b")
    });

    // 4b) 文件真传输:A 发 128KiB,B 自动拉取落盘(transfer tick
    // 在真节点维护线程推进,壳无需手动 tick)。
    let payload: Vec<u8> = (0..128 * 1024)
        .map(|i| ((i * 17 + 3) % 251) as u8)
        .collect();
    let src = dir_a.join("payload.bin");
    std::fs::write(&src, &payload).unwrap();
    let file_out = call(
        a,
        &format!(
            r#"{{"method":"transfer.sendFile","peerId":"{id_b}","path":{}}}"#,
            Value::str(src.to_string_lossy()).to_json()
        ),
    );
    let file_msg_id = file_out
        .get("message")
        .and_then(|m| m.get("msgId"))
        .and_then(|x| x.as_str())
        .unwrap()
        .to_string();
    let mut received_path = String::new();
    wait_for("B 文件落盘", Duration::from_secs(20), || {
        let out = call(
            b,
            &format!(r#"{{"method":"store.listMessages","convId":"{conv_id}","limit":50}}"#),
        );
        if let Value::Array(items) = &out {
            for m in items {
                if m.get("msgId").and_then(|x| x.as_str()) == Some(file_msg_id.as_str())
                    && m.get("fileState").and_then(|x| x.as_i64()) == Some(3)
                {
                    if let Some(path) = m.get("filePath").and_then(|x| x.as_str()) {
                        received_path = path.to_string();
                        return true;
                    }
                }
            }
        }
        false
    });
    assert_eq!(std::fs::read(&received_path).unwrap(), payload);

    // 5) B 停机:A 发消息排队;B 重启后自动补投
    unsafe { llcore_engine_close(b) };
    std::thread::sleep(Duration::from_millis(300));
    call(
        a,
        &format!(r#"{{"method":"sync.sendText","peerId":"{id_b}","text":"queued-while-offline"}}"#),
    );
    let b2 = create(&config(&dir_b, "桌面B", port_b, port_a));
    let info_b2 = call(b2, r#"{"method":"engine.info"}"#);
    assert_eq!(s(&info_b2, "deviceId"), id_b, "重启身份应持久");
    wait_for("排队消息补投", Duration::from_secs(20), || {
        messages_contain(b2, &conv_id, "queued-while-offline")
    });
    wait_for("重启后在线", Duration::from_secs(15), || {
        link_kind(a, &id_b) == "direct"
    });

    unsafe {
        llcore_engine_close(a);
        llcore_engine_close(b2);
    }
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

// ------------------------------------------------------------ 假中转(信令转发)

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn ws_write(stream: &mut TcpStream, text: &str) {
    let payload = text.as_bytes();
    let mut header = vec![0x81u8];
    if payload.len() < 126 {
        header.push(payload.len() as u8);
    } else if payload.len() <= 0xFFFF {
        header.push(126);
        header.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    let _ = stream.write_all(&header);
    let _ = stream.write_all(payload);
    let _ = stream.flush();
}

fn ws_read(stream: &mut TcpStream) -> Option<String> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).ok()?;
    let opcode = head[0] & 0x0F;
    if opcode == 0x8 {
        return None;
    }
    let masked = head[1] & 0x80 != 0;
    let mut len = (head[1] & 0x7F) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        stream.read_exact(&mut b).ok()?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        stream.read_exact(&mut b).ok()?;
        len = u64::from_be_bytes(b);
    }
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask).ok()?;
    }
    let mut payload = vec![0u8; len as usize];
    stream.read_exact(&mut payload).ok()?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    if opcode == 0x9 {
        let _ = stream.write_all(&[0x8A, 0x00]);
        return ws_read(stream);
    }
    String::from_utf8(payload).ok()
}

/// 最小 WS 中转:challenge/hello_ok + signal 按 deviceId 转发。
fn fake_rendezvous() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let clients: Arc<Mutex<HashMap<String, Arc<Mutex<TcpStream>>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let clients = clients.clone();
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                loop {
                    match stream.read(&mut byte) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            request.push(byte[0]);
                            if request.ends_with(b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let text = String::from_utf8_lossy(&request).into_owned();
                let key = text
                    .lines()
                    .find_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("sec-websocket-key") {
                            Some(value.trim().to_string())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();
                let accept = llcore::util::base64_encode(&sha1(
                    format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
                ));
                let response = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                     Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                if stream.write_all(response.as_bytes()).is_err() {
                    return;
                }
                let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                ws_write(
                    &mut writer.lock().unwrap(),
                    r#"{"type":"challenge","nonce":"test-nonce"}"#,
                );
                let mut device_id = String::new();
                while let Some(frame) = ws_read(&mut stream) {
                    let Ok(value) = json::parse(&frame) else {
                        continue;
                    };
                    match value
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                    {
                        "hello" => {
                            device_id = value
                                .get("deviceId")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string();
                            clients
                                .lock()
                                .unwrap()
                                .insert(device_id.clone(), writer.clone());
                            ws_write(
                                &mut writer.lock().unwrap(),
                                r#"{"type":"hello_ok","serverTime":1700000000000}"#,
                            );
                            ws_write(
                                &mut writer.lock().unwrap(),
                                r#"{"type":"presence","online":[],"offline":[]}"#,
                            );
                        }
                        "signal" => {
                            let to = value
                                .get("to")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string();
                            let data = value
                                .get("data")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string();
                            let target = clients.lock().unwrap().get(&to).cloned();
                            if let Some(target) = target {
                                ws_write(
                                    &mut target.lock().unwrap(),
                                    &format!(
                                        r#"{{"type":"signal","from":"{device_id}","data":"{data}"}}"#
                                    ),
                                );
                            }
                        }
                        _ => {}
                    }
                }
                if !device_id.is_empty() {
                    let mut clients = clients.lock().unwrap();
                    if clients
                        .get(&device_id)
                        .map(|w| Arc::ptr_eq(w, &writer))
                        .unwrap_or(false)
                    {
                        clients.remove(&device_id);
                    }
                }
            });
        }
    });
    format!("ws://127.0.0.1:{port}/ws")
}

fn config_rv(dir: &PathBuf, name: &str, rendezvous_url: Option<&str>) -> String {
    let rv = rendezvous_url
        .map(|u| format!(r#","rendezvousUrl":"{u}""#))
        .unwrap_or_default();
    format!(
        r#"{{"dataDir":{},"deviceName":"{}","deviceModel":"test","useVault":false,"transport":{{"enabled":true,"grpcPort":0,"bindIp":"127.0.0.1","discoveryEnabled":false{rv}}}}}"#,
        Value::str(dir.to_string_lossy()).to_json(),
        name
    )
}

fn upsert_peer(handle: *mut c_void, peer_id: &str, name: &str, fingerprint: &str) {
    call(
        handle,
        &format!(
            r#"{{"method":"store.upsertPeer","peer":{{"deviceId":"{peer_id}","deviceName":"{name}","platform":"test","certFingerprint":"{fingerprint}","token":"shared-test-token"}}}}"#
        ),
    );
}

fn poll_has_remote_type(handle: *mut c_void, ty: &str) -> bool {
    let out = call(handle, r#"{"method":"engine.pollEvents"}"#);
    arr(&out, "events").iter().any(|e| {
        e.get("module").and_then(|m| m.as_str()) == Some("remote")
            && e.get("type").and_then(|t| t.as_str()) == Some(ty)
    })
}

#[test]
fn facade_transport_remote_signal_true_routed() {
    let url = fake_rendezvous();
    let dir_a = temp_dir("rva");
    let dir_b = temp_dir("rvb");
    let a = create(&config_rv(&dir_a, "远控A", Some(&url)));
    let b = create(&config_rv(&dir_b, "远控B", Some(&url)));
    let info_a = call(a, r#"{"method":"engine.info"}"#);
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    let (id_a, id_b) = (
        s(&info_a, "deviceId").to_string(),
        s(&info_b, "deviceId").to_string(),
    );
    wait_for("中转双连", Duration::from_secs(10), || {
        [a, b].iter().all(|h| {
            call(*h, r#"{"method":"engine.info"}"#).get("rendezvousConnected")
                == Some(&Value::Bool(true))
        })
    });
    // 先连中转再入账，验证接收方在首次主动发信前也能处理新设备。
    upsert_peer(a, &id_b, "远控B", s(&info_b, "fingerprint"));
    upsert_peer(b, &id_a, "远控A", s(&info_a, "fingerprint"));

    // A 申请协助:transport 模式真路由,transportRouted=true。
    let out = call(
        a,
        &format!(
            r#"{{"method":"remote.request","peerId":"{id_b}","permissions":{{"view":true,"input":true,"clipboard":false,"file":false}}}}"#
        ),
    );
    assert_eq!(s(&out, "state"), "requesting", "{}", out.to_json());
    assert_eq!(
        out.get("transportRouted"),
        Some(&Value::Bool(true)),
        "出站应经真节点 send_signal 路由: {}",
        out.to_json()
    );
    assert_eq!(out.get("queuedSignals").and_then(|x| x.as_i64()), Some(0));

    // B pollEvents 收到授权弹窗事件(入站 signal 拦截)。
    wait_for("B 收到 remoteRequested", Duration::from_secs(10), || {
        poll_has_remote_type(b, "remoteRequested")
    });

    // B 接受:回应同样真路由,A 收到 remoteAccepted。
    let out = call(
        b,
        &format!(
            r#"{{"method":"remote.respond","peerId":"{id_a}","accept":true,"permissions":{{"view":true,"input":true,"clipboard":false,"file":false}}}}"#
        ),
    );
    assert_eq!(
        out.get("transportRouted"),
        Some(&Value::Bool(true)),
        "{}",
        out.to_json()
    );
    wait_for("A 收到 remoteAccepted", Duration::from_secs(10), || {
        poll_has_remote_type(a, "remoteAccepted")
    });
    let state = call(a, r#"{"method":"remote.state"}"#);
    let remote = state.get("remote").unwrap();
    assert_eq!(s(remote, "state"), "active");
    assert_eq!(remote.get("transportRouted"), Some(&Value::Bool(true)));

    unsafe {
        llcore_engine_close(a);
        llcore_engine_close(b);
    }
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn facade_transport_remote_signal_queued_without_rendezvous() {
    // 未配置中转:申请本地成立但信令排队,transportRouted
    // 如实为 false,不假装已发出。
    let dir_a = temp_dir("no-rv-a");
    let dir_b = temp_dir("no-rv-b");
    let a = create(&config_rv(&dir_a, "无中转A", None));
    let b = create(&config_rv(&dir_b, "无中转B", None));
    let info_a = call(a, r#"{"method":"engine.info"}"#);
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    let id_b = s(&info_b, "deviceId").to_string();
    let _ = info_a;
    upsert_peer(a, &id_b, "无中转B", s(&info_b, "fingerprint"));

    let out = call(
        a,
        &format!(
            r#"{{"method":"remote.request","peerId":"{id_b}","permissions":{{"view":true,"input":true}}}}"#
        ),
    );
    assert_eq!(s(&out, "state"), "requesting", "{}", out.to_json());
    assert_eq!(
        out.get("transportRouted"),
        Some(&Value::Bool(false)),
        "未配中转不得假装路由: {}",
        out.to_json()
    );
    assert_eq!(out.get("queuedSignals").and_then(|x| x.as_i64()), Some(1));
    let state = call(a, r#"{"method":"remote.state"}"#);
    let remote = state.get("remote").unwrap();
    assert_eq!(remote.get("transportRouted"), Some(&Value::Bool(false)));
    assert_eq!(
        remote.get("queuedSignals").and_then(|x| x.as_i64()),
        Some(1)
    );

    unsafe {
        llcore_engine_close(a);
        llcore_engine_close(b);
    }
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

/// 扫码配对全链路(transport 真节点):A beginRemoteOffer +
/// myInfo 组 offer blobJson,B acceptRemoteOffer 入账后组
/// answer 并 deliverAnswerAt 直连回传,A 收 answerDelivered
/// 后 acceptRemoteAnswer 入账,双方互见已配对。
/// 回归:此前 transport 模式未路由 begin/acceptRemote*,
/// 原生壳扫码配对一律 method not available。
#[test]
fn facade_transport_oob_scan_pair_via_direct_answer() {
    let dir_a = temp_dir("oob-a");
    let dir_b = temp_dir("oob-b");
    let port_a = free_udp_port();
    let port_b = free_udp_port();
    let a = create(&config(&dir_a, "oob-a", port_a, port_b));
    let b = create(&config(&dir_b, "oob-b", port_b, port_a));

    let info_a = call(a, r#"{"method":"engine.info"}"#);
    let id_a = s(&info_a, "deviceId").to_string();
    let grpc_a = info_a.get("grpcPort").and_then(|x| x.as_i64()).unwrap();
    assert!(
        grpc_a > 0,
        "grpcPort 应为实际监听端口: {}",
        info_a.to_json()
    );
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    let id_b = s(&info_b, "deviceId").to_string();

    // A 生成 offer(壳侧组装口径:myInfo + offerToken)。
    let offer = call(a, r#"{"method":"pairing.beginRemoteOffer"}"#);
    let token = s(&offer, "offerToken").to_string();
    assert!(!token.is_empty());
    let my_a = call(a, r#"{"method":"pairing.myInfo"}"#);
    let ia = my_a.get("info").unwrap().clone();
    let blob_json = |ty: &str, info: &Value, token: &str| {
        format!(
            r#"{{"type":"{ty}","deviceId":"{}","deviceName":"{}","platform":"{}","fingerprint":"{}","deviceModel":"{}","certDer":"{}","token":"{token}","sdp":null,"candidates":[],"rendezvousUrl":null,"addresses":["127.0.0.1:{grpc_a}"],"createdAtMs":{}}}"#,
            s(info, "deviceId"),
            s(info, "deviceName"),
            s(info, "platform"),
            s(info, "certFingerprint"),
            s(info, "deviceModel"),
            s(info, "certDerBase64"),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        )
    };
    let offer_blob = blob_json("offer", &ia, &token);

    // B 扫到 offer 入账。
    let accepted = call(
        b,
        &format!(r#"{{"method":"pairing.acceptRemoteOffer","blobJson":{offer_blob}}}"#),
    );
    let peer = accepted.get("peer").unwrap();
    assert_eq!(s(peer, "deviceId"), id_a, "{}", accepted.to_json());

    // B 组 answer(令牌原样回显)并直连回传 A。
    let my_b = call(b, r#"{"method":"pairing.myInfo"}"#);
    let ib = my_b.get("info").unwrap().clone();
    let answer_blob = blob_json("answer", &ib, &token);
    // answer 须编码为 LLB 文本再回传(onDeliverAnswer 校验
    // 引导包格式);此处经 oob C ABI 同口径的 blobJson 直传
    // 不行,改用 facade 无法编码——用 llcore_oob_encode。
    let encoded = {
        let mut out_len = 0usize;
        let code = unsafe {
            llcore::ffi::llcore_oob_encode(
                answer_blob.as_ptr(),
                answer_blob.len(),
                ptr::null_mut(),
                0,
                &mut out_len,
            )
        };
        assert_eq!(code, -6);
        let mut buf = vec![0u8; out_len];
        let mut len2 = 0usize;
        let code = unsafe {
            llcore::ffi::llcore_oob_encode(
                answer_blob.as_ptr(),
                answer_blob.len(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut len2,
            )
        };
        assert_eq!(code, 0);
        String::from_utf8(buf[..len2].to_vec()).unwrap()
    };
    let fp_a = s(&ia, "certFingerprint").to_string();
    let started = call(
        b,
        &format!(
            r#"{{"method":"pairing.deliverAnswerAt","host":"127.0.0.1","port":{grpc_a},"answerBlob":{},"expectedFingerprint":"{fp_a}"}}"#,
            Value::str(encoded.clone()).to_json()
        ),
    );
    assert_eq!(s(&started, "status"), "started");

    // A 收到 answerDelivered 后入账。
    let mut delivered: Option<String> = None;
    wait_for("answerDelivered", Duration::from_secs(10), || {
        let out = call(a, r#"{"method":"engine.pollEvents"}"#);
        for e in arr(&out, "events") {
            if e.get("type").and_then(|x| x.as_str()) == Some("answerDelivered") {
                delivered = e
                    .get("answerBlob")
                    .and_then(|x| x.as_str())
                    .map(|x| x.to_string());
            }
        }
        delivered.is_some()
    });
    let delivered = delivered.unwrap();
    assert_eq!(delivered, encoded);
    let done = call(
        a,
        &format!(
            r#"{{"method":"pairing.acceptRemoteAnswer","blob":{}}}"#,
            Value::str(delivered).to_json()
        ),
    );
    assert_eq!(s(done.get("peer").unwrap(), "deviceId"), id_b);

    // 双方互见已配对。
    for (handle, other) in [(a, &id_b), (b, &id_a)] {
        let peers = call(handle, r#"{"method":"store.allPeers"}"#);
        let Value::Array(items) = &peers else {
            panic!("allPeers 应为裸数组: {}", peers.to_json())
        };
        assert!(
            items.iter().any(|p| s(p, "deviceId") == other),
            "未互见配对: {}",
            peers.to_json()
        );
    }

    unsafe {
        llcore_engine_close(a);
        llcore_engine_close(b);
    }
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

/// 老安装设备名修复:自动生成的「苹果-Unknown」在壳传真名
/// 后被补上并落盘;真名不被覆盖。
#[test]
fn identity_auto_name_adopted_from_shell() {
    let dir = temp_dir("name-adopt");
    let cfg = |name: &str, model: &str| {
        format!(
            r#"{{"dataDir":{},"deviceName":"{name}","deviceModel":"{model}","useVault":false}}"#,
            Value::str(dir.to_string_lossy()).to_json()
        )
    };
    let h = create(&cfg("苹果-Unknown", "Unknown"));
    let info = call(h, r#"{"method":"engine.info"}"#);
    assert_eq!(s(&info, "deviceName"), "苹果-Unknown");
    unsafe { llcore_engine_close(h) };

    let h = create(&cfg("iPhone", "iPhone17,1"));
    let info = call(h, r#"{"method":"engine.info"}"#);
    assert_eq!(s(&info, "deviceName"), "iPhone", "{}", info.to_json());
    assert_eq!(s(&info, "deviceModel"), "iPhone17,1");
    unsafe { llcore_engine_close(h) };

    // 真名不被后续传名覆盖。
    let h = create(&cfg("别的名", "iPhone17,1"));
    let info = call(h, r#"{"method":"engine.info"}"#);
    assert_eq!(s(&info, "deviceName"), "iPhone");
    unsafe { llcore_engine_close(h) };
    let _ = std::fs::remove_dir_all(&dir);
}
