//! Apple 壳配置双引擎集成:配对(双向)+ 消息删除 + 解除配对。
//!
//! 背景:真机 iPhone 已发现 Mac(192.168.134.53:47520)但配对报
//! Io("connection closed before grpc status"),双向都报。本测试
//! 用与 Swift 壳逐字段一致的 config(Engine.swift +
//! TransportSettings.swift:固定端口 47520/47521、platform
//! ios/macos、announce 3000/scan 15000/heartbeat 15000、
//! autoAcceptFiles)在 loopback 上复现配对全流程,并顺带验证
//! 删除消息(sync.deleteMessages)与解除配对
//! (pairing.unpairLocal)两条 facade 链路端到端可用。
//!
//! loopback-only 差异:bindIp=127.0.0.1、discoveryEnabled=false
//! (不做子网扫描/宣告)、rendezvousUrl 指向本机不可达端口;
//! 配对走 pairing.requestPairAt 直连(手动 IP 路径)。
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::time::{Duration, Instant};

use llcore::facade_ffi::{llcore_engine_call, llcore_engine_close, llcore_engine_create};
use llcore::json::{self, Value};

fn create(config: &str) -> *mut c_void {
    let mut handle: *mut c_void = ptr::null_mut();
    let code = unsafe { llcore_engine_create(config.as_ptr(), config.len(), &mut handle) };
    assert_eq!(code, 0, "engine create failed: {config}");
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
    assert_eq!(code, -6, "probe: {req}");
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
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}
fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(|x| x.as_array()).unwrap_or(&[])
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "llcore-apple-shell-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn swift_config(dir: &PathBuf, platform: &str, name: &str, model: &str) -> String {
    format!(
        r#"{{"dataDir":{},"platform":"{}","grpcPort":47520,"deviceName":"{}","deviceModel":"{}","transport":{{"enabled":true,"grpcPort":47520,"bindIp":"127.0.0.1","discoveryPort":47521,"discoveryEnabled":false,"announceIntervalMs":3000,"scanIntervalMs":15000,"heartbeatIntervalMs":15000,"autoAcceptFiles":true,"rendezvousUrl":"wss://127.0.0.1:9/ws"}}}}"#,
        Value::str(dir.to_string_lossy()).to_json(),
        platform,
        name,
        model
    )
}

fn has_peer(handle: *mut c_void, device_id: &str) -> bool {
    match call(handle, r#"{"method":"store.allPeers"}"#) {
        Value::Array(items) => items.iter().any(|p| s(p, "deviceId") == device_id),
        _ => false,
    }
}

/// from 向 to(127.0.0.1:port)发起配对,to 自动批准,断言成功。
fn pair(from: *mut c_void, to: *mut c_void, to_id: &str, to_port: i64, label: &str) {
    call(
        from,
        &format!(
            r#"{{"method":"pairing.requestPairAt","host":"127.0.0.1","port":{to_port},"deviceId":"{to_id}"}}"#
        ),
    );
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut done: Option<Value> = None;
    while Instant::now() < deadline {
        let pending = call(to, r#"{"method":"pairing.pendingRequests"}"#);
        for p in arr(&pending, "pending") {
            let rid = s(p, "requestId").to_string();
            call(
                to,
                &format!(r#"{{"method":"pairing.respond","requestId":"{rid}","accept":true}}"#),
            );
        }
        let events = call(from, r#"{"method":"engine.pollEvents"}"#);
        for e in arr(&events, "events") {
            if s(e, "type") == "pairCompleted" {
                done = Some(e.clone());
            }
        }
        if done.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let done = done.unwrap_or_else(|| panic!("{label} pairCompleted timeout"));
    assert_eq!(
        done.get("accepted"),
        Some(&Value::Bool(true)),
        "{label} pairing failed: {}",
        done.to_json()
    );
    assert!(has_peer(from, to_id), "{label}: initiator missing peer");
}

/// 解除配对并等 unpairCompleted(ok),断言本端 peers 已移除。
fn unpair(handle: *mut c_void, device_id: &str) {
    call(
        handle,
        &format!(r#"{{"method":"pairing.unpairLocal","deviceId":"{device_id}"}}"#),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut completed = None;
    while Instant::now() < deadline {
        let events = call(handle, r#"{"method":"engine.pollEvents"}"#);
        for e in arr(&events, "events") {
            if s(e, "type") == "unpairCompleted" {
                completed = Some(e.clone());
            }
        }
        if completed.is_some() && !has_peer(handle, device_id) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let completed = completed.expect("unpairCompleted timeout");
    assert_eq!(
        completed.get("ok"),
        Some(&Value::Bool(true)),
        "unpair failed: {}",
        completed.to_json()
    );
    assert!(
        !has_peer(handle, device_id),
        "peer still present after unpair"
    );
}

fn message_texts(handle: *mut c_void, my_id: &str, peer_id: &str) -> Vec<String> {
    // 私聊 convId = 排序后 "a:b"(与壳 AppState 一致)。
    let conv_id = if my_id < peer_id {
        format!("{my_id}:{peer_id}")
    } else {
        format!("{peer_id}:{my_id}")
    };
    let out = call(
        handle,
        &format!(r#"{{"method":"store.listMessages","convId":"{conv_id}","limit":50}}"#),
    );
    let items: &[Value] = match &out {
        Value::Array(items) => items,
        _ => arr(&out, "messages"),
    };
    items.iter().map(|m| s(m, "text").to_string()).collect()
}

fn wait_for<F: FnMut() -> bool>(mut f: F, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timeout waiting for {label}");
}

#[test]
fn apple_shell_config_pair_delete_unpair() {
    let dir_a = temp_dir("iphone");
    let dir_b = temp_dir("mac");
    // iPhone 先起(占 47520),Mac 后起(同机端口冲突退化到临时端口;
    // 真机两台机器各占 47520,宣告的都是实际绑定端口)。
    let a = create(&swift_config(&dir_a, "ios", "iPhone", "iPhone17,1"));
    let b = create(&swift_config(&dir_b, "macos", "MacBook Pro", "Mac14,2"));
    let info_a = call(a, r#"{"method":"engine.info"}"#);
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    let id_a = s(&info_a, "deviceId").to_string();
    let id_b = s(&info_b, "deviceId").to_string();
    let port_a = info_a.get("grpcPort").and_then(|x| x.as_i64()).unwrap();
    let port_b = info_b.get("grpcPort").and_then(|x| x.as_i64()).unwrap();

    // 双向配对都真走流程(中间解绑)。
    pair(a, b, &id_b, port_b, "iPhone->Mac");
    unpair(a, &id_b);
    wait_for(
        || !has_peer(b, &id_a),
        "Mac peer removed after iPhone unpair",
    );
    pair(b, a, &id_a, port_a, "Mac->iPhone");

    // 消息删除:A 发消息,B 收到;A 删除后双方都不再可见
    // (墓碑 + delete op 同步)。
    let sent = call(
        a,
        &format!(r#"{{"method":"sync.sendText","peerId":"{id_b}","text":"delete-me-probe"}}"#),
    );
    let msg_id = s(sent.get("message").unwrap_or(&Value::Null), "msgId").to_string();
    assert!(!msg_id.is_empty(), "sendText outcome: {}", sent.to_json());
    wait_for(
        || {
            message_texts(b, &id_b, &id_a)
                .iter()
                .any(|t| t == "delete-me-probe")
        },
        "Mac receives message",
    );
    call(
        a,
        &format!(r#"{{"method":"sync.deleteMessages","peerId":"{id_b}","msgIds":["{msg_id}"]}}"#),
    );
    wait_for(
        || {
            !message_texts(a, &id_a, &id_b)
                .iter()
                .any(|t| t == "delete-me-probe")
        },
        "message deleted on iPhone",
    );
    wait_for(
        || {
            !message_texts(b, &id_b, &id_a)
                .iter()
                .any(|t| t == "delete-me-probe")
        },
        "message deleted on Mac (synced)",
    );

    // 解除配对:双方 peers 都移除。
    unpair(b, &id_a);
    wait_for(
        || !has_peer(a, &id_b),
        "iPhone peer removed after Mac unpair",
    );

    unsafe {
        llcore_engine_close(a);
        llcore_engine_close(b);
    }
}

/// 碎片化代理:逐字节转发 + 1ms 间隔,模拟 WiFi 分片/延迟到达,
/// 配对握手(TLS+h2+PairRequest/Confirm)在分片下仍须走通。
fn fragment_proxy(target_port: i64) -> u16 {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(client) = incoming else { continue };
            let Ok(server) = TcpStream::connect(("127.0.0.1", target_port as u16)) else {
                continue;
            };
            for (mut from, mut to) in [
                (client.try_clone().unwrap(), server.try_clone().unwrap()),
                (server, client),
            ] {
                std::thread::spawn(move || {
                    let mut buf = [0u8; 1];
                    loop {
                        match from.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if to.write_all(&buf[..n]).is_err() {
                                    break;
                                }
                                let _ = to.flush();
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        }
                    }
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    port
}

#[test]
fn pair_through_fragmenting_proxy() {
    let dir_a = temp_dir("frag-a");
    let dir_b = temp_dir("frag-b");
    let a = create(&swift_config(&dir_a, "ios", "iPhone", "iPhone17,1"));
    let b = create(&swift_config(&dir_b, "macos", "MacBook Pro", "Mac14,2"));
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    let id_b = s(&info_b, "deviceId").to_string();
    let port_b = info_b.get("grpcPort").and_then(|x| x.as_i64()).unwrap();
    let proxy_port = fragment_proxy(port_b);
    pair(a, b, &id_b, proxy_port as i64, "fragmented iPhone->Mac");
    unsafe {
        llcore_engine_close(a);
        llcore_engine_close(b);
    }
}
