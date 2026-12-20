//! transport 层测试:Rust 客户端 ↔ Rust 服务端回环(自签证书
//! identity 生成、指纹 pinning/TOFU、双向流/一元/客户端流/
//! 服务端流、trailers-only 鉴权拒绝、大消息 flow control),
//! 以及环境变量门控的 Dart 服务端互通(见文件尾)。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use llcore::identity::Identity;
use llcore::proto::{ChatMessage, Envelope, Hello, Payload};
use llcore::transport::{
    auth_metadata, code, metadata_get, Client, GrpcStatus, IncomingCall, Recv, Server,
    META_DEVICE_ID, META_TOKEN, PATH_PAIR_REQUEST, PATH_SYNC_CHANNEL, PATH_TRANSFER_FETCH_FILE,
    PATH_TRANSFER_SEND_FILE,
};
use llcore::Error;

fn test_identity(tag: &str) -> Identity {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("llcore-transport-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Identity::load_or_create(&dir, Some("transport-test"), Some("test")).unwrap()
}

/// 回环 handler:按路径模拟四种 RPC 形态 + 鉴权拒绝。
fn handler(call: IncomingCall) {
    let device_id = metadata_get(&call.metadata, META_DEVICE_ID)
        .unwrap_or("")
        .to_string();
    let token = metadata_get(&call.metadata, META_TOKEN)
        .unwrap_or("")
        .to_string();
    match call.path.as_str() {
        PATH_SYNC_CHANNEL => {
            // 双向流回声:收到一条回一条,带上调用方 device id 前缀。
            while let Some(msg) = call.recv() {
                let mut reply = format!("echo@{device_id}:").into_bytes();
                reply.extend_from_slice(&msg);
                if call.send(&reply).is_err() {
                    return;
                }
            }
        }
        PATH_PAIR_REQUEST => {
            // 一元:token 不对走 trailers-only 拒绝(不读请求流)。
            if token != "good-token" {
                call.finish(GrpcStatus::new(code::UNAUTHENTICATED, "bad token"));
                return;
            }
            let req = call.recv().unwrap_or_default();
            let mut reply = b"pair-ok:".to_vec();
            reply.extend_from_slice(&req);
            let _ = call.send(&reply);
        }
        PATH_TRANSFER_SEND_FILE => {
            // 客户端流:数总字节,流尾回一条汇总。
            let mut total = 0usize;
            let mut count = 0usize;
            while let Some(msg) = call.recv() {
                total += msg.len();
                count += 1;
            }
            let _ = call.send(format!("received {count} chunks {total} bytes").as_bytes());
        }
        PATH_TRANSFER_FETCH_FILE => {
            // 服务端流:读一条请求,回三条。
            let req = call.recv().unwrap_or_default();
            for i in 0..3 {
                let mut reply = format!("chunk{i}:").into_bytes();
                reply.extend_from_slice(&req);
                if call.send(&reply).is_err() {
                    return;
                }
            }
        }
        _ => call.finish(GrpcStatus::new(code::UNIMPLEMENTED, "unknown path")),
    }
}

fn start_server() -> (Identity, Server, SocketAddr) {
    let identity = test_identity("server");
    let server =
        Server::bind_identity("127.0.0.1:0".parse().unwrap(), &identity, Arc::new(handler))
            .unwrap();
    let addr = server.local_addr();
    (identity, server, addr)
}

#[test]
fn bidi_channel_echo_with_pinning_and_metadata() {
    let (identity, _server, addr) = start_server();
    let client = Client::connect(addr, Some(&identity.fingerprint)).unwrap();
    assert_eq!(client.observed_fingerprint(), identity.fingerprint);

    let metadata = auth_metadata("rust-device", "tok");
    let call = client.call(PATH_SYNC_CHANNEL, &metadata).unwrap();
    call.send(b"hello").unwrap();
    match call.recv_timeout(Duration::from_secs(5)).unwrap() {
        Some(Recv::Message(msg)) => assert_eq!(msg, b"echo@rust-device:hello"),
        other => panic!("unexpected recv: {other:?}"),
    }
    call.send(b"second").unwrap();
    match call.recv_timeout(Duration::from_secs(5)).unwrap() {
        Some(Recv::Message(msg)) => assert_eq!(msg, b"echo@rust-device:second"),
        other => panic!("unexpected recv: {other:?}"),
    }
    call.finish_send();
    match call.recv_timeout(Duration::from_secs(5)).unwrap() {
        Some(Recv::End(status)) => assert!(status.is_ok(), "{status}"),
        other => panic!("unexpected end: {other:?}"),
    }
}

#[test]
fn tofu_records_fingerprint_and_wrong_pin_is_auth_error() {
    let (identity, _server, addr) = start_server();

    let tofu = Client::connect(addr, None).unwrap();
    assert_eq!(tofu.observed_fingerprint(), identity.fingerprint);
    drop(tofu);

    let wrong = "00".repeat(32);
    match Client::connect(addr, Some(&wrong)) {
        Err(Error::Auth) => {}
        Err(e) => panic!("expected Auth error, got {e}"),
        Ok(_) => panic!("wrong pin must not connect"),
    }
}

#[test]
fn unary_and_trailers_only_auth_reject() {
    let (identity, _server, addr) = start_server();
    let client = Client::connect(addr, Some(&identity.fingerprint)).unwrap();

    let (reply, status) = client
        .call_unary(
            PATH_PAIR_REQUEST,
            &auth_metadata("rust-device", "good-token"),
            b"pair-req",
        )
        .unwrap();
    assert!(status.is_ok(), "{status}");
    assert_eq!(reply, b"pair-ok:pair-req");

    // 鉴权拒绝:无响应消息,状态走 trailers-only。
    let (reply, status) = client
        .call_unary(
            PATH_PAIR_REQUEST,
            &auth_metadata("rust-device", "bad-token"),
            b"pair-req",
        )
        .unwrap();
    assert!(reply.is_empty());
    assert_eq!(status.code, code::UNAUTHENTICATED);
    assert_eq!(status.message, "bad token");
}

#[test]
fn client_stream_and_server_stream() {
    let (identity, _server, addr) = start_server();
    let client = Client::connect(addr, Some(&identity.fingerprint)).unwrap();
    let metadata = auth_metadata("rust-device", "tok");

    // 客户端流(SendFile 形态)。
    let call = client.call(PATH_TRANSFER_SEND_FILE, &metadata).unwrap();
    for _ in 0..10 {
        call.send(&vec![7u8; 100_000]).unwrap();
    }
    call.finish_send();
    let (messages, status) = call.collect().unwrap();
    assert!(status.is_ok(), "{status}");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0], b"received 10 chunks 1000000 bytes");

    // 服务端流(FetchFile 形态)。
    let call = client.call(PATH_TRANSFER_FETCH_FILE, &metadata).unwrap();
    call.send(b"file-1").unwrap();
    call.finish_send();
    let (messages, status) = call.collect().unwrap();
    assert!(status.is_ok(), "{status}");
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0], b"chunk0:file-1");
    assert_eq!(messages[2], b"chunk2:file-1");
}

#[test]
fn large_message_echo_and_concurrent_calls() {
    let (identity, _server, addr) = start_server();
    let client = Client::connect(addr, Some(&identity.fingerprint)).unwrap();
    let metadata = auth_metadata("rust-device", "tok");

    // 长连接 Channel 挂着的同时,同连接再跑一元 RPC(多路复用)。
    let channel = client.call(PATH_SYNC_CHANNEL, &metadata).unwrap();
    channel.send(b"ping").unwrap();

    let (reply, status) = client
        .call_unary(
            PATH_PAIR_REQUEST,
            &auth_metadata("rust-device", "good-token"),
            b"concurrent",
        )
        .unwrap();
    assert!(status.is_ok(), "{status}");
    assert_eq!(reply, b"pair-ok:concurrent");

    match channel.recv_timeout(Duration::from_secs(5)).unwrap() {
        Some(Recv::Message(msg)) => assert_eq!(msg, b"echo@rust-device:ping"),
        other => panic!("unexpected recv: {other:?}"),
    }

    // 2MiB 单消息回声:超过初始窗口,验证 flow control 推进不死锁。
    let big = vec![0xABu8; 2 * 1024 * 1024];
    let sender = channel.sender();
    let big_clone = big.clone();
    let send_thread = std::thread::spawn(move || sender.send(&big_clone).unwrap());
    match channel.recv_timeout(Duration::from_secs(10)).unwrap() {
        Some(Recv::Message(msg)) => {
            assert_eq!(msg.len(), big.len() + "echo@rust-device:".len());
            assert!(msg.ends_with(&big));
        }
        other => panic!("unexpected recv: {other:?}"),
    }
    send_thread.join().unwrap();
    channel.finish_send();
    match channel.recv_timeout(Duration::from_secs(5)).unwrap() {
        Some(Recv::End(status)) => assert!(status.is_ok(), "{status}"),
        other => panic!("unexpected end: {other:?}"),
    }
}

#[test]
fn unknown_path_unimplemented() {
    let (identity, _server, addr) = start_server();
    let client = Client::connect(addr, Some(&identity.fingerprint)).unwrap();
    let (_, status) = client
        .call_unary("/littlelaw.v1.Nope/Nothing", &[], b"x")
        .unwrap();
    assert_eq!(status.code, code::UNIMPLEMENTED);
}

/// Dart 服务端 ↔ Rust 客户端互通(环境变量门控,平时跳过):
/// 先起 core/tool/transport_interop_check.dart,它打印一行 JSON
/// {port, fingerprint, deviceId, token, rustDeviceId};把值填进
/// LL_TRANSPORT_INTEROP_ADDR=127.0.0.1:<port>
/// LL_TRANSPORT_INTEROP_FINGERPRINT / _DEVICE_ID / _TOKEN 后跑本测试。
/// Rust 发 Hello + Chat(op_seq=1)信封,期望收到 Dart 的 Hello
/// 与 SyncAck(applied_peer_seq>=1);Dart 侧同时校验消息落库。
#[test]
fn dart_server_interop() {
    let Ok(addr) = std::env::var("LL_TRANSPORT_INTEROP_ADDR") else {
        eprintln!("skip dart_server_interop: LL_TRANSPORT_INTEROP_ADDR unset");
        return;
    };
    let fingerprint = std::env::var("LL_TRANSPORT_INTEROP_FINGERPRINT").unwrap();
    let device_id = std::env::var("LL_TRANSPORT_INTEROP_DEVICE_ID").unwrap();
    let token = std::env::var("LL_TRANSPORT_INTEROP_TOKEN").unwrap();
    let addr: SocketAddr = addr.parse().unwrap();

    let client = Client::connect(addr, Some(&fingerprint)).unwrap();
    assert_eq!(client.observed_fingerprint(), fingerprint);
    let call = client
        .call(PATH_SYNC_CHANNEL, &auth_metadata(&device_id, &token))
        .unwrap();

    let hello = Envelope {
        id: "interop-hello".to_string(),
        payload: Some(Payload::Hello(Hello {
            applied_peer_seq: 0,
            epoch: 0,
            present: 0,
            unknown: Vec::new(),
        })),
        present: 1 << 1,
        unknown: Vec::new(),
    };
    call.send(&hello.encode()).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let chat = Envelope {
        id: "interop-chat".to_string(),
        payload: Some(Payload::Chat(ChatMessage {
            msg_id: "interop-msg-1".to_string(),
            op_seq: 1,
            lamport: 1,
            created_at_ms: now_ms,
            text: "hello-from-rust".to_string(),
            present: (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6),
            ..ChatMessage::default()
        })),
        present: 1 << 1,
        unknown: Vec::new(),
    };
    call.send(&chat.encode()).unwrap();

    let mut saw_hello = false;
    let mut saw_ack = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline && !(saw_hello && saw_ack) {
        match call.recv_timeout(Duration::from_secs(5)).unwrap() {
            Some(Recv::Message(bytes)) => {
                let env = Envelope::decode(&bytes).unwrap();
                match env.payload {
                    Some(Payload::Hello(_)) => saw_hello = true,
                    Some(Payload::SyncAck(ack)) if ack.applied_peer_seq >= 1 => {
                        saw_ack = true;
                    }
                    other => eprintln!("interop: other envelope {other:?}"),
                }
            }
            Some(Recv::End(status)) => panic!("channel ended early: {status}"),
            None => {}
        }
    }
    assert!(saw_hello, "did not receive Hello from Dart server");
    assert!(saw_ack, "did not receive SyncAck from Dart server");
    call.finish_send();
}
