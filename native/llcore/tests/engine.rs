//! engine 编排层集成测试:两 Engine 本机回环互发现 → 配对 →
//! 消息互通 → 文件拉取;直连配对 + 解绑;中转邮箱兜底。
//! 对应 Dart core/test/engine_e2e_test.dart 的核心路径。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use llcore::engine::{Engine, EngineConfig, EngineEvent, SendFileOptions};
use llcore::pairing;
use llcore::rendezvous;
use llcore::store::Message;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "llcore-engine-{tag}-{}-{}",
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

fn base_config(dir: &PathBuf, name: &str) -> EngineConfig {
    let mut config = EngineConfig::new(dir.clone());
    config.grpc_port = 0;
    config.bind_ip = "127.0.0.1".parse().unwrap();
    config.device_name = Some(name.into());
    config.announce_interval_ms = 500;
    config.scan_interval_ms = 5_000;
    config.heartbeat_interval_ms = 2_000;
    config
}

/// 后台自动同意配对请求,返回捕获到的 PIN 句柄。
fn auto_accept(engine: &Arc<Engine>) -> Arc<Mutex<Option<String>>> {
    let pin = Arc::new(Mutex::new(None));
    let rx = engine.take_event_receiver().expect("event receiver");
    let engine2 = engine.clone();
    let pin2 = pin.clone();
    std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            if let EngineEvent::Pairing(pairing::Event::PairRequested(req)) = event {
                *pin2.lock().unwrap() = Some(req.pin.clone());
                let _ = engine2.respond_pair(&req.request_id, true);
            }
        }
    });
    pin
}

#[test]
fn discovery_pair_message_and_file() {
    let dir_a = temp_dir("a");
    let dir_b = temp_dir("b");
    let (port_a, port_b) = (free_udp_port(), free_udp_port());

    let mut config_a = base_config(&dir_a, "设备A");
    config_a.discovery_port = port_a;
    config_a.discovery_targets = vec![format!("127.0.0.1:{port_b}")];
    let mut config_b = base_config(&dir_b, "设备B");
    config_b.discovery_port = port_b;
    config_b.discovery_targets = vec![format!("127.0.0.1:{port_a}")];

    let a = Arc::new(Engine::start(config_a).unwrap());
    let b = Arc::new(Engine::start(config_b).unwrap());
    let (id_a, id_b) = (a.device_id(), b.device_id());
    assert_ne!(id_a, id_b);
    assert!(a.grpc_port() > 0 && b.grpc_port() > 0);

    // 1) UDP 互发现
    wait_for("互相发现", Duration::from_secs(15), || {
        a.discovered_devices().iter().any(|d| d.device_id() == id_b)
            && b.discovered_devices().iter().any(|d| d.device_id() == id_a)
    });
    let b_seen = a
        .discovered_devices()
        .into_iter()
        .find(|d| d.device_id() == id_b)
        .unwrap();
    assert_eq!(b_seen.info.device_name, "设备B");
    assert_eq!(b_seen.info.cert_fingerprint, b.identity().fingerprint);
    assert_eq!(b_seen.port, b.grpc_port() as i32);

    // 2) 配对(B 自动同意),SAS PIN 双端一致,令牌一致
    let pin_on_b = auto_accept(&b);
    // A 的事件也消费掉,防 channel 积压。
    let _ = auto_accept(&a);
    let result = a.request_pair(&b_seen).unwrap();
    assert!(result.accepted, "配对应被接受: {}", result.message);
    assert_eq!(
        a.pin_for(&b.identity().fingerprint),
        pin_on_b.lock().unwrap().clone().unwrap()
    );
    let peer_b_in_a = a.peer_by_id(&id_b).expect("A 应有 B 的信任记录");
    let peer_a_in_b = b.peer_by_id(&id_a).expect("B 应有 A 的信任记录");
    assert_eq!(peer_b_in_a.token, peer_a_in_b.token);

    // 3) 会话自动建立(配对完成触发 ensure_session)
    wait_for("双方在线", Duration::from_secs(15), || {
        a.is_online(&id_b) && b.is_online(&id_a)
    });
    assert_eq!(a.link_kind(&id_b), "direct");

    // 4) 消息互通
    let sent = a.send_text(&id_b, "你好,LittleLaw! hello 123").unwrap();
    wait_for("B 收到消息", Duration::from_secs(10), || {
        b.load_messages(&id_a, 50)
            .unwrap()
            .iter()
            .any(|m| m.msg_id == sent.msg_id && m.text == "你好,LittleLaw! hello 123")
    });
    let reply = b.send_text(&id_a, "收到,回一条").unwrap();
    wait_for("A 收到回复", Duration::from_secs(10), || {
        a.load_messages(&id_b, 50)
            .unwrap()
            .iter()
            .any(|m| m.msg_id == reply.msg_id)
    });

    // 5) 文件:A 发 200KiB,B 自动拉取落盘且内容一致
    let payload: Vec<u8> = (0..200 * 1024)
        .map(|i| ((i * 31 + 7) % 251) as u8)
        .collect();
    let src = dir_a.join("payload.bin");
    std::fs::write(&src, &payload).unwrap();
    let file_msg = a
        .send_file(&id_b, &src, &SendFileOptions::default())
        .unwrap();
    wait_for("B 文件落盘", Duration::from_secs(20), || {
        b.load_messages(&id_a, 50)
            .unwrap()
            .iter()
            .any(|m| m.msg_id == file_msg.msg_id && m.file_state == Message::FILE_STATE_DONE)
    });
    let received = b
        .load_messages(&id_a, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.msg_id == file_msg.msg_id)
        .unwrap();
    let stored = std::fs::read(received.file_path.as_ref().unwrap()).unwrap();
    assert_eq!(stored, payload);

    // 6) 停机后重启:身份/信任/消息持久
    a.shutdown();
    b.shutdown();
    drop(a);
    drop(b);
    let mut config_b2 = base_config(&dir_b, "设备B");
    config_b2.discovery_enabled = false;
    let b2 = Engine::start(config_b2).unwrap();
    assert_eq!(b2.device_id(), id_b);
    assert!(b2.peer_by_id(&id_a).is_some());
    assert!(b2
        .load_messages(&id_a, 50)
        .unwrap()
        .iter()
        .any(|m| m.msg_id == sent.msg_id));
    b2.shutdown();

    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn direct_pair_message_and_unpair() {
    let dir_a = temp_dir("da");
    let dir_b = temp_dir("db");
    let mut config_a = base_config(&dir_a, "直连A");
    config_a.discovery_enabled = false;
    let mut config_b = base_config(&dir_b, "直连B");
    config_b.discovery_enabled = false;
    let a = Arc::new(Engine::start(config_a).unwrap());
    let b = Arc::new(Engine::start(config_b).unwrap());
    let (id_a, id_b) = (a.device_id(), b.device_id());
    let _ = auto_accept(&b);
    let _ = auto_accept(&a);

    let result = a
        .request_pair_at(
            "127.0.0.1",
            b.grpc_port() as i32,
            Some(&id_b),
            Some(&b.identity().fingerprint),
        )
        .unwrap();
    assert!(result.accepted, "直连配对: {}", result.message);
    wait_for("在线", Duration::from_secs(10), || {
        a.is_online(&id_b) && b.is_online(&id_a)
    });
    let sent = b.send_text(&id_a, "直连消息").unwrap();
    wait_for("A 收到", Duration::from_secs(10), || {
        a.load_messages(&id_b, 10)
            .unwrap()
            .iter()
            .any(|m| m.msg_id == sent.msg_id)
    });

    // 解绑:A 本地清 + 通知 B,B 信任记录消失
    a.unpair(&id_b).unwrap();
    assert!(a.peer_by_id(&id_b).is_none());
    wait_for("B 收到解绑", Duration::from_secs(10), || {
        b.peer_by_id(&id_a).is_none()
    });

    a.shutdown();
    b.shutdown();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

// ------------------------------------------------------------ 假中转服务器

/// 最小 WS 中转服务器:challenge/hello_ok + 邮箱存取 +
/// signal 转发(按 hello 的 deviceId 路由到在线连接)。
/// 只实现 engine 测试需要的子集,帧格式与 Go 服务端一致。
struct FakeRendezvous {
    url: String,
}

#[derive(Default)]
struct Mailbox {
    next_id: u64,
    items: HashMap<String, Vec<(u64, String, String)>>, // to -> [(id, from, data)]
}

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

fn ws_server_write(stream: &mut TcpStream, text: &str) {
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

fn ws_server_read(stream: &mut TcpStream) -> Option<String> {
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
        // ping → pong
        let _ = stream.write_all(&[0x8A, 0x00]);
        return ws_server_read(stream);
    }
    String::from_utf8(payload).ok()
}

impl FakeRendezvous {
    fn start() -> FakeRendezvous {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mailbox = Arc::new(Mutex::new(Mailbox::default()));
        let clients: Arc<Mutex<HashMap<String, Arc<Mutex<TcpStream>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mailbox = mailbox.clone();
                let clients = clients.clone();
                std::thread::spawn(move || {
                    // HTTP Upgrade 握手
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
                    // 写端单独加锁:signal 转发线程与本连接线程
                    // 并发写同一 socket 时帧不交错。
                    let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                    ws_server_write(
                        &mut writer.lock().unwrap(),
                        r#"{"type":"challenge","nonce":"test-nonce"}"#,
                    );
                    let mut device_id = String::new();
                    while let Some(frame) = ws_server_read(&mut stream) {
                        let Ok(value) = llcore::json::parse(&frame) else {
                            continue;
                        };
                        let kind = value
                            .get("type")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        match kind {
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
                                ws_server_write(
                                    &mut writer.lock().unwrap(),
                                    r#"{"type":"hello_ok","serverTime":1700000000000}"#,
                                );
                                ws_server_write(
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
                                    ws_server_write(
                                        &mut target.lock().unwrap(),
                                        &format!(
                                            r#"{{"type":"signal","from":"{device_id}","data":"{data}"}}"#
                                        ),
                                    );
                                }
                            }
                            "mailbox_push" => {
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
                                let mut mb = mailbox.lock().unwrap();
                                mb.next_id += 1;
                                let id = mb.next_id;
                                mb.items
                                    .entry(to)
                                    .or_default()
                                    .push((id, device_id.clone(), data));
                            }
                            "mailbox_fetch" => {
                                let items = {
                                    let mb = mailbox.lock().unwrap();
                                    mb.items.get(&device_id).cloned().unwrap_or_default()
                                };
                                let items_json: Vec<String> = items
                                    .iter()
                                    .map(|(id, from, data)| {
                                        format!(r#"{{"id":{id},"from":"{from}","data":"{data}"}}"#)
                                    })
                                    .collect();
                                ws_server_write(
                                    &mut writer.lock().unwrap(),
                                    &format!(
                                        r#"{{"type":"mailbox","items":[{}]}}"#,
                                        items_json.join(",")
                                    ),
                                );
                            }
                            "mailbox_ack" => {
                                let ids: Vec<i64> = value
                                    .get("ids")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
                                    .unwrap_or_default();
                                let mut mb = mailbox.lock().unwrap();
                                if let Some(items) = mb.items.get_mut(&device_id) {
                                    items.retain(|(id, _, _)| !ids.contains(&(*id as i64)));
                                }
                            }
                            _ => {}
                        }
                    }
                    // 断开清理注册表(只删自己这条,重连的新
                    // 连接注册不被旧线程误删)。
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
        FakeRendezvous {
            url: format!("ws://127.0.0.1:{port}/ws"),
        }
    }
}

#[test]
fn rendezvous_mailbox_delivers_when_direct_unreachable() {
    let server = FakeRendezvous::start();
    let dir_a = temp_dir("ra");
    let dir_b = temp_dir("rb");
    let make = |dir: &PathBuf, name: &str| {
        let mut config = base_config(dir, name);
        config.discovery_enabled = false;
        config.rendezvous_url = Some(server.url.clone());
        Arc::new(Engine::start(config).unwrap())
    };
    let a = make(&dir_a, "中转A");
    let b = make(&dir_b, "中转B");
    let (id_a, id_b) = (a.device_id(), b.device_id());
    let _ = auto_accept(&b);
    let _ = auto_accept(&a);
    let result = a
        .request_pair_at(
            "127.0.0.1",
            b.grpc_port() as i32,
            Some(&id_b),
            Some(&b.identity().fingerprint),
        )
        .unwrap();
    assert!(result.accepted, "配对: {}", result.message);
    wait_for("中转双连", Duration::from_secs(10), || {
        a.rendezvous_connected() && b.rendezvous_connected()
    });

    // 双端重启换随机端口:store 里的直连地址全部失效,
    // 只剩邮箱路径。
    a.shutdown();
    b.shutdown();
    drop(a);
    drop(b);
    let a2 = make(&dir_a, "中转A");
    let _ = auto_accept(&a2);
    wait_for("A 中转重连", Duration::from_secs(10), || {
        a2.rendezvous_connected()
    });
    assert_eq!(a2.link_kind(&id_b), "mailbox");
    let sent = a2.send_text(&id_b, "邮箱兜底消息").unwrap();
    // 给 mailbox_push 一点时间落服务器。
    std::thread::sleep(Duration::from_millis(500));

    let b2 = make(&dir_b, "中转B");
    let _ = auto_accept(&b2);
    wait_for("B 经邮箱收到", Duration::from_secs(15), || {
        b2.load_messages(&id_a, 10)
            .unwrap()
            .iter()
            .any(|m| m.msg_id == sent.msg_id && m.text == "邮箱兜底消息")
    });

    a2.shutdown();
    b2.shutdown();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

/// 收集入站 rendezvous signal(同时自动同意配对),供
/// send_signal 真路由断言。
fn collect_signals(engine: &Arc<Engine>) -> Arc<Mutex<Vec<(String, llcore::json::Value)>>> {
    let signals = Arc::new(Mutex::new(Vec::new()));
    let rx = engine.take_event_receiver().expect("event receiver");
    let engine2 = engine.clone();
    let signals2 = signals.clone();
    std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            match event {
                EngineEvent::Pairing(pairing::Event::PairRequested(req)) => {
                    let _ = engine2.respond_pair(&req.request_id, true);
                }
                EngineEvent::Rendezvous(rendezvous::Event::Signal { from, payload }) => {
                    signals2.lock().unwrap().push((from, payload));
                }
                _ => {}
            }
        }
    });
    signals
}

#[test]
fn send_signal_relays_via_rendezvous_and_errors_honestly() {
    let server = FakeRendezvous::start();
    let dir_a = temp_dir("sa");
    let dir_b = temp_dir("sb");
    let make = |dir: &PathBuf, name: &str| {
        let mut config = base_config(dir, name);
        config.discovery_enabled = false;
        config.rendezvous_url = Some(server.url.clone());
        Arc::new(Engine::start(config).unwrap())
    };
    let a = make(&dir_a, "信令A");
    let b = make(&dir_b, "信令B");
    let (id_a, id_b) = (a.device_id(), b.device_id());
    let signals_b = collect_signals(&b);
    let _ = auto_accept(&a);
    let result = a
        .request_pair_at(
            "127.0.0.1",
            b.grpc_port() as i32,
            Some(&id_b),
            Some(&b.identity().fingerprint),
        )
        .unwrap();
    assert!(result.accepted, "配对: {}", result.message);
    wait_for("中转双连", Duration::from_secs(10), || {
        a.rendezvous_connected() && b.rendezvous_connected()
    });

    // 真路由:A send_signal → 假中转转发 → B 事件流收到
    // 解密后的 Signal(from=A,载荷原样)。
    let payload = llcore::json::parse(r#"{"kind":"remote","v":1,"messageBase64":"AA=="}"#).unwrap();
    a.send_signal(&id_b, &payload).unwrap();
    wait_for("B 收到信令", Duration::from_secs(10), || {
        !signals_b.lock().unwrap().is_empty()
    });
    {
        let signals = signals_b.lock().unwrap();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].0, id_a);
        assert_eq!(
            signals[0].1.get("kind").and_then(|v| v.as_str()),
            Some("remote")
        );
        assert_eq!(
            signals[0].1.get("messageBase64").and_then(|v| v.as_str()),
            Some("AA==")
        );
    }

    // 错误如实:未知对端、载荷非对象均 Err,不假装发出。
    assert!(a.send_signal("unknown-peer", &payload).is_err());
    assert!(a
        .send_signal(&id_b, &llcore::json::Value::str("not-an-object"))
        .is_err());
    assert_eq!(signals_b.lock().unwrap().len(), 1);

    // 未配置中转:明确 Err(调用方排队/报错,不静默丢弃)。
    let dir_c = temp_dir("sc");
    let mut config_c = base_config(&dir_c, "无中转C");
    config_c.discovery_enabled = false;
    let c = Engine::start(config_c).unwrap();
    let err = c.send_signal(&id_b, &payload).unwrap_err();
    assert!(
        err.to_string().contains("rendezvous not configured"),
        "未配置中转应明确报错: {err}"
    );
    c.shutdown();

    a.shutdown();
    b.shutdown();
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
    let _ = std::fs::remove_dir_all(&dir_c);
}
