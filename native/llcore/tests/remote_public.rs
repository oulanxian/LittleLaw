//! 公网远控真流程集成测试:双 facade transport 引擎
//! (未配对)经 rendezvous 中继完成 9 位 ID 注册/解析 →
//! 验证码校验(错码拒绝)→ 申请 → 被控弹窗确认 →
//! 会话建立 → 键鼠通道 → 断开 → 审计。
//!
//! - `dual_engine_public_remote_via_local_relay`:本地
//!   mock rendezvous(协议帧与 Go 服务端一致:challenge/
//!   hello_ok/presence/signal 转发),CI 常跑。
//! - `dual_engine_public_remote_via_public_relay`:真公网
//!   中继 wss://littlelaw.joywiki.cc:9443/ws,#[ignore]
//!   显式运行(`cargo test -- --ignored`),沙箱/CI 无
//!   公网时不误报。过期/锁定/抢注路径见 remote_public
//!   单元测试。

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use llcore::facade_ffi::{llcore_engine_call, llcore_engine_close, llcore_engine_create};
use llcore::json::{self, Value};

fn create(config: &str) -> *mut c_void {
    let mut handle: *mut c_void = ptr::null_mut();
    let code = unsafe { llcore_engine_create(config.as_ptr(), config.len(), &mut handle) };
    assert_eq!(code, 0, "engine create failed: {config}");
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
        "llcore-remote-public-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(dir: &PathBuf, name: &str, rendezvous_url: &str) -> String {
    format!(
        r#"{{"dataDir":{},"deviceName":"{}","deviceModel":"test","useVault":false,"transport":{{"enabled":true,"grpcPort":0,"bindIp":"127.0.0.1","discoveryEnabled":false,"rendezvousUrl":"{}"}}}}"#,
        Value::str(dir.to_string_lossy()).to_json(),
        name,
        rendezvous_url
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

/// 双端事件泵:live 入站信令在 pollEvents 时才喂状态机,
/// 真实壳持续轮询两端,测试同理后台轮询并汇聚事件。
struct EventPump {
    events: Arc<Mutex<Vec<Value>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl EventPump {
    fn start(handle: *mut c_void) -> EventPump {
        let events = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle_addr = handle as usize;
        let events2 = events.clone();
        let stop2 = stop.clone();
        std::thread::spawn(move || {
            let handle = handle_addr as *mut c_void;
            while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                let out = call(handle, r#"{"method":"engine.pollEvents"}"#);
                if let Some(list) = out.get("events").and_then(|v| v.as_array()) {
                    events2.lock().unwrap().extend(list.iter().cloned());
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        });
        EventPump { events, stop }
    }

    fn wait_remote(&self, ty: &str, verdict: Option<&str>) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            {
                let events = self.events.lock().unwrap();
                for e in events.iter() {
                    if e.get("module").and_then(|m| m.as_str()) == Some("remote")
                        && e.get("type").and_then(|t| t.as_str()) == Some(ty)
                        && verdict
                            .map(|v| e.get("verdict").and_then(|x| x.as_str()) == Some(v))
                            .unwrap_or(true)
                    {
                        return e.clone();
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let seen: Vec<String> = self
            .events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.to_json())
            .collect();
        panic!("wait_remote timeout: {ty} verdict={verdict:?} seen={seen:?}");
    }
}

impl Drop for EventPump {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn run_public_flow(relay_url: &str, tag: &str) {
    let host_dir = temp_dir(&format!("{tag}-host"));
    let ctrl_dir = temp_dir(&format!("{tag}-ctrl"));
    let host = create(&config(&host_dir, "public-host", relay_url));
    let ctrl = create(&config(&ctrl_dir, "public-ctrl", relay_url));
    let host_events = EventPump::start(host);
    let ctrl_events = EventPump::start(ctrl);

    // 双端主中转连接上线。
    for (handle, who) in [(host, "host"), (ctrl, "ctrl")] {
        wait_for(
            &format!("{who} rendezvous connected"),
            Duration::from_secs(20),
            || {
                let info = call(handle, r#"{"method":"engine.info"}"#);
                matches!(info.get("rendezvousConnected"), Some(Value::Bool(true)))
            },
        );
    }

    // 被控开启公网模式:发码 + 别名注册(9 位 ID)。
    let enabled = call(
        host,
        &format!(
            r#"{{"method":"remote.publicEnable","url":"{relay_url}","requireClickConfirm":true,"permissions":{{"view":true,"input":true,"clipboard":true}}}}"#
        ),
    );
    let public_id = s(&enabled, "publicId").to_string();
    let code = s(&enabled, "code").to_string();
    assert_eq!(code.len(), 6);
    wait_for("alias connected", Duration::from_secs(20), || {
        let state = call(host, r#"{"method":"remote.publicState"}"#);
        let public = state.get("public").expect("public state");
        matches!(public.get("aliasConnected"), Some(Value::Bool(true)))
    });

    // 主控解析 ID(订阅 presence)。
    let resolved = call(
        ctrl,
        &format!(r#"{{"method":"remote.publicResolve","deviceId":"{public_id}"}}"#),
    );
    assert!(matches!(
        resolved.get("subscribed"),
        Some(Value::Bool(true))
    ));

    // 错验证码:被拒 wrong_code,不进待授权。
    let wrong = if code == "000000" { "111111" } else { "000000" };
    call(
        ctrl,
        &format!(
            r#"{{"method":"remote.publicRequest","deviceId":"{public_id}","code":"{wrong}","permissions":{{"view":true,"input":true}}}}"#
        ),
    );
    let rejected = ctrl_events.wait_remote("publicCodeRejected", Some("wrong_code"));
    assert_eq!(s(&rejected, "role"), "controller");
    let host_state = call(host, r#"{"method":"remote.publicState"}"#);
    assert!(matches!(
        host_state
            .get("public")
            .and_then(|p| p.get("pendingRequest")),
        Some(Value::Null)
    ));

    // 正确验证码:身份已验 → 被控待授权弹窗事件。
    call(
        ctrl,
        &format!(
            r#"{{"method":"remote.publicRequest","deviceId":"{public_id}","code":"{code}","permissions":{{"view":true,"input":true,"clipboard":true}},"reason":"integration test"}}"#
        ),
    );
    let verified = ctrl_events.wait_remote("publicHostVerified", None);
    assert!(!s(&verified, "safetyCode").is_empty());
    let requested = host_events.wait_remote("publicRequested", None);
    assert_eq!(s(&requested, "peerName"), "public-ctrl");
    assert!(matches!(
        requested.get("clickRequired"),
        Some(Value::Bool(true))
    ));

    // 被控点确认 → 双端会话建立。
    call(
        host,
        r#"{"method":"remote.publicRespond","accept":true,"permissions":{"view":true,"input":true,"clipboard":true}}"#,
    );
    let accepted = ctrl_events.wait_remote("remoteAccepted", None);
    assert!(matches!(accepted.get("public"), Some(Value::Bool(true))));
    wait_for("host session active", Duration::from_secs(10), || {
        let state = call(host, r#"{"method":"remote.publicState"}"#);
        state
            .get("public")
            .and_then(|p| p.get("hostState"))
            .and_then(|v| v.as_str())
            == Some("active")
    });

    // 键鼠通道:主控按键达被控 remoteInput。
    let sent = call(
        ctrl,
        r#"{"method":"remote.publicSendInput","event":{"kind":"keyDown","key":65,"text":"a","modifiers":0}}"#,
    );
    assert!(sent.get("sent").and_then(|v| v.as_i64()).unwrap_or(0) >= 1);
    let input = host_events.wait_remote("remoteInput", None);
    assert!(matches!(input.get("public"), Some(Value::Bool(true))));

    // 主控断开 → 被控会话结束;审计齐全;关公网模式。
    call(ctrl, r#"{"method":"remote.publicEnd"}"#);
    host_events.wait_remote("remoteEnded", None);
    let audit = call(host, r#"{"method":"remote.publicAudit"}"#);
    let types: Vec<&str> = arr(&audit, "audit")
        .iter()
        .filter_map(|a| a.get("type").and_then(|t| t.as_str()))
        .collect();
    for expect in [
        "codeIssued",
        "attemptRejected",
        "sessionAccepted",
        "sessionEnded",
    ] {
        assert!(types.contains(&expect), "audit missing {expect}: {types:?}");
    }
    call(host, r#"{"method":"remote.publicDisable"}"#);

    drop(host_events);
    drop(ctrl_events);
    std::thread::sleep(Duration::from_millis(100));
    unsafe {
        llcore_engine_close(ctrl);
        llcore_engine_close(host);
    }
}

// ------------------------------------------------------------ 本地 mock 中继

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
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
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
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

/// 最小 rendezvous:challenge/hello_ok/presence/signal
/// 按 deviceId 转发(与 Go 服务端帧形状一致;不验签,
/// 真验签路径由公网中继 ignored 测试覆盖)。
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
                        }
                        "subscribe" => {
                            let ids: Vec<String> = value
                                .get("ids")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                        .collect()
                                })
                                .unwrap_or_default();
                            let online: Vec<String> = {
                                let clients = clients.lock().unwrap();
                                ids.iter()
                                    .filter(|id| clients.contains_key(*id))
                                    .map(|id| format!(r#"{{"id":"{id}"}}"#))
                                    .collect()
                            };
                            let offline: Vec<String> = {
                                let clients = clients.lock().unwrap();
                                ids.iter()
                                    .filter(|id| !clients.contains_key(*id))
                                    .map(|id| format!(r#""{id}""#))
                                    .collect()
                            };
                            ws_write(
                                &mut writer.lock().unwrap(),
                                &format!(
                                    r#"{{"type":"presence","online":[{}],"offline":[{}]}}"#,
                                    online.join(","),
                                    offline.join(",")
                                ),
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
                            match target {
                                Some(target) => ws_write(
                                    &mut target.lock().unwrap(),
                                    &format!(
                                        r#"{{"type":"signal","from":"{device_id}","data":"{data}"}}"#
                                    ),
                                ),
                                None => ws_write(
                                    &mut writer.lock().unwrap(),
                                    r#"{"type":"error","message":"peer offline"}"#,
                                ),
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

#[test]
fn dual_engine_public_remote_via_local_relay() {
    let relay = fake_rendezvous();
    run_public_flow(&relay, "local");
}

// ------------------------------------------------------------ 公网中继(sans-IO + 代理隧道)
//
// 沙箱出网经 HTTP CONNECT 代理,真节点直连 wss 会被
// 拦截;此处以 sans-IO facade + 测试侧 WSS 客户端(经
// 环境 https_proxy 隧道,无代理时直连)跑真公网中继
// 全流程,证明别名注册/信令/验证码/授权/键鼠在真
// 服务端(验签+TOFU+限频)下成立。transport 真节点
// 路径由本地中继测试覆盖,两证据互补。

struct ProxyWs {
    tls: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
}

fn pem_certs(path: &str) -> Vec<rustls::pki_types::CertificateDer<'static>> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut certs = Vec::new();
    for block in text.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let Some(end) = block.find("-----END CERTIFICATE-----") else {
            continue;
        };
        let b64: String = block[..end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if let Ok(der) = llcore::util::base64_decode(&b64) {
            certs.push(rustls::pki_types::CertificateDer::from(der));
        }
    }
    certs
}

impl ProxyWs {
    fn connect(host: &str, port: u16, path: &str) -> ProxyWs {
        // 代理隧道(沙箱)或直连。
        let proxy = std::env::var("https_proxy")
            .or_else(|_| std::env::var("HTTPS_PROXY"))
            .unwrap_or_default();
        let sock = if proxy.is_empty() {
            TcpStream::connect((host, port)).expect("tcp connect relay")
        } else {
            let rest = proxy.trim_start_matches("http://").trim_end_matches('/');
            let (auth, authority) = match rest.rsplit_once('@') {
                Some((auth, authority)) => (Some(auth.to_string()), authority.to_string()),
                None => (None, rest.to_string()),
            };
            let mut sock = TcpStream::connect(authority.as_str()).expect("tcp connect proxy");
            let mut req = format!(
                "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Connection: Keep-Alive\r\n"
            );
            if let Some(auth) = auth {
                req.push_str(&format!(
                    "Proxy-Authorization: Basic {}\r\n",
                    llcore::util::base64_encode(auth.as_bytes())
                ));
            }
            req.push_str("\r\n");
            sock.write_all(req.as_bytes()).unwrap();
            let mut response = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                sock.read_exact(&mut byte).expect("proxy response");
                response.push(byte[0]);
                if response.ends_with(b"\r\n\r\n") {
                    break;
                }
                assert!(response.len() < 16384, "proxy response too large");
            }
            let text = String::from_utf8_lossy(&response);
            assert!(text.contains(" 200"), "proxy CONNECT failed: {text}");
            sock
        };
        sock.set_nodelay(true).ok();
        // TLS(rustls + 系统 CA 真校验)。
        let mut roots = rustls::RootCertStore::empty();
        let mut certs = pem_certs("/etc/ssl/certs/ca-certificates.crt");
        if certs.is_empty() {
            certs = pem_certs("/run/hatch/egress-tls/ca-bundle.pem");
        }
        assert!(!certs.is_empty(), "no CA bundle for relay TLS");
        roots.add_parsable_certificates(certs);
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server_name = rustls::pki_types::ServerName::try_from(host.to_string()).unwrap();
        let conn = rustls::ClientConnection::new(Arc::new(config), server_name).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, sock);
        tls.conn
            .complete_io(&mut tls.sock)
            .expect("relay TLS handshake");
        // WS Upgrade。
        let key = llcore::util::base64_encode(&[7u8; 16]);
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        tls.write_all(req.as_bytes()).unwrap();
        tls.flush().unwrap();
        let mut response = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            tls.read_exact(&mut byte).expect("ws upgrade response");
            response.push(byte[0]);
            if response.ends_with(b"\r\n\r\n") {
                break;
            }
            assert!(response.len() < 16384, "ws upgrade response too large");
        }
        let text = String::from_utf8_lossy(&response);
        assert!(text.contains(" 101"), "ws upgrade failed: {text}");
        ProxyWs { tls }
    }

    fn write_text(&mut self, text: &str) {
        let payload = text.as_bytes();
        let mask = [0x5au8, 0xa5, 0x3c, 0xc3];
        let mut header = vec![0x81u8];
        if payload.len() < 126 {
            header.push(0x80 | payload.len() as u8);
        } else if payload.len() <= 0xFFFF {
            header.push(0x80 | 126);
            header.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        header.extend_from_slice(&mask);
        self.tls.write_all(&header).unwrap();
        let masked: Vec<u8> = payload
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i % 4])
            .collect();
        self.tls.write_all(&masked).unwrap();
        self.tls.flush().unwrap();
    }

    /// 读一帧文本;idle 超时返回 None(首字节超时才算
    /// idle,帧中途阻塞读完防半帧损坏)。
    fn read_text(&mut self, idle: Duration) -> Option<String> {
        self.tls.sock.set_read_timeout(Some(idle)).unwrap();
        let mut head = [0u8; 2];
        match self.tls.read_exact(&mut head[..1]) {
            Ok(()) => {}
            Err(_) => return None,
        }
        self.tls
            .sock
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        self.tls.read_exact(&mut head[1..]).ok()?;
        let opcode = head[0] & 0x0F;
        let masked = head[1] & 0x80 != 0;
        let mut len = (head[1] & 0x7F) as u64;
        if len == 126 {
            let mut b = [0u8; 2];
            self.tls.read_exact(&mut b).ok()?;
            len = u16::from_be_bytes(b) as u64;
        } else if len == 127 {
            let mut b = [0u8; 8];
            self.tls.read_exact(&mut b).ok()?;
            len = u64::from_be_bytes(b);
        }
        let mut mask = [0u8; 4];
        if masked {
            self.tls.read_exact(&mut mask).ok()?;
        }
        let mut payload = vec![0u8; len as usize];
        self.tls.read_exact(&mut payload).ok()?;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        match opcode {
            0x9 => {
                // ping -> pong(空载荷掩码帧)。
                self.tls
                    .write_all(&[0x8A, 0x80, 0x5a, 0xa5, 0x3c, 0xc3])
                    .ok()?;
                self.tls.flush().ok()?;
                self.read_text(idle)
            }
            0x1 | 0x2 => String::from_utf8(payload).ok(),
            _ => None,
        }
    }
}

struct SansSide {
    handle: *mut c_void,
    ws: ProxyWs,
    generation: u64,
    host_alias: bool,
    events: Vec<Value>,
}

impl SansSide {
    fn write_outcome(&mut self, outcome: &Value) {
        if let Some(events) = outcome.get("events").and_then(|v| v.as_array()) {
            self.events.extend(events.iter().cloned());
        }
        for key in ["frames", "aliasFrames", "subscribeFrames"] {
            if let Some(frames) = outcome.get(key).and_then(|v| v.as_array()) {
                for frame in frames {
                    if let Some(text) = frame.get("frameText").and_then(|v| v.as_str()) {
                        self.ws.write_text(text);
                    }
                }
            }
        }
    }

    fn call_write(&mut self, req: &str) -> Value {
        let outcome = call(self.handle, req);
        self.write_outcome(&outcome);
        outcome
    }

    fn pump(&mut self) -> bool {
        let Some(frame) = self.ws.read_text(Duration::from_millis(200)) else {
            return false;
        };
        let method = if self.host_alias {
            "remote.publicHandleFrame"
        } else {
            "rendezvous.handleFrame"
        };
        let req = Value::Object(vec![
            ("method".to_string(), Value::str(method)),
            ("generation".to_string(), Value::int(self.generation as i64)),
            ("frameText".to_string(), Value::str(frame)),
        ])
        .to_json();
        let outcome = call(self.handle, &req);
        self.write_outcome(&outcome);
        true
    }

    fn has_remote(&self, ty: &str, verdict: Option<&str>) -> bool {
        self.events.iter().any(|e| {
            e.get("module").and_then(|m| m.as_str()) == Some("remote")
                && e.get("type").and_then(|t| t.as_str()) == Some(ty)
                && verdict
                    .map(|v| e.get("verdict").and_then(|x| x.as_str()) == Some(v))
                    .unwrap_or(true)
        })
    }
}

fn pump_both_until(
    host: &mut SansSide,
    ctrl: &mut SansSide,
    what: &str,
    mut done: impl FnMut(&SansSide, &SansSide) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        if done(host, ctrl) {
            return;
        }
        let a = host.pump();
        let b = ctrl.pump();
        if !a && !b {
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    panic!(
        "pump_both_until timeout: {what}\nhost events: {:?}\nctrl events: {:?}",
        host.events.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
        ctrl.events.iter().map(|e| e.to_json()).collect::<Vec<_>>()
    );
}

/// 真公网中继全流程(圣克拉拉 wss 9443,sans-IO 双引擎
/// + 测试侧 WSS 客户端经代理隧道)。显式运行:
/// cargo test -p llcore --test remote_public -- --ignored
#[test]
#[ignore = "public relay wss://littlelaw.joywiki.cc:9443/ws; run explicitly"]
fn dual_engine_public_remote_via_public_relay() {
    let relay = "wss://littlelaw.joywiki.cc:9443/ws";
    let host_dir = temp_dir("public-host");
    let ctrl_dir = temp_dir("public-ctrl");
    let host_handle = create(&format!(
        r#"{{"dataDir":{},"deviceName":"public-host","deviceModel":"test","useVault":false}}"#,
        Value::str(host_dir.to_string_lossy()).to_json()
    ));
    let ctrl_handle = create(&format!(
        r#"{{"dataDir":{},"deviceName":"public-ctrl","deviceModel":"test","useVault":false}}"#,
        Value::str(ctrl_dir.to_string_lossy()).to_json()
    ));

    // 被控 publicEnable 发码 + 别名注册。
    let enabled = call(
        host_handle,
        &format!(
            r#"{{"method":"remote.publicEnable","url":"{relay}","requireClickConfirm":true,"permissions":{{"view":true,"input":true,"clipboard":true}}}}"#
        ),
    );
    let public_id = s(&enabled, "publicId").to_string();
    let code = s(&enabled, "code").to_string();
    let host_generation = enabled
        .get("aliasGeneration")
        .and_then(|v| v.as_i64())
        .unwrap_or(1) as u64;
    let mut host = SansSide {
        handle: host_handle,
        ws: ProxyWs::connect("littlelaw.joywiki.cc", 9443, "/ws"),
        generation: host_generation,
        host_alias: true,
        events: Vec::new(),
    };
    host.write_outcome(&enabled);

    // 主控主连接上线。
    let started = call(ctrl_handle, r#"{"method":"rendezvous.start"}"#);
    let ctrl_generation = arr(&started, "actions")
        .first()
        .and_then(|a| a.get("generation"))
        .and_then(|v| v.as_i64())
        .unwrap_or(1) as u64;
    let mut ctrl = SansSide {
        handle: ctrl_handle,
        ws: ProxyWs::connect("littlelaw.joywiki.cc", 9443, "/ws"),
        generation: ctrl_generation,
        host_alias: false,
        events: Vec::new(),
    };
    ctrl.write_outcome(&started);

    pump_both_until(&mut host, &mut ctrl, "both connected", |h, c| {
        h.has_remote("publicRendezvous", None)
            && c.events
                .iter()
                .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("connected"))
    });

    // 解析 ID(订阅 presence)。
    ctrl.call_write(&format!(
        r#"{{"method":"remote.publicResolve","deviceId":"{public_id}"}}"#
    ));
    pump_both_until(&mut host, &mut ctrl, "peer online", |_h, c| {
        c.events
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("peerOnline"))
    });

    // 错码拒绝。
    let wrong = if code == "000000" { "111111" } else { "000000" };
    ctrl.call_write(&format!(
        r#"{{"method":"remote.publicRequest","deviceId":"{public_id}","code":"{wrong}","permissions":{{"view":true,"input":true}}}}"#
    ));
    pump_both_until(&mut host, &mut ctrl, "wrong code rejected", |_h, c| {
        c.has_remote("publicCodeRejected", Some("wrong_code"))
    });

    // 正码 → 身份已验 + 被控待授权。
    ctrl.call_write(&format!(
        r#"{{"method":"remote.publicRequest","deviceId":"{public_id}","code":"{code}","permissions":{{"view":true,"input":true,"clipboard":true}},"reason":"public relay test"}}"#
    ));
    pump_both_until(&mut host, &mut ctrl, "requested", |h, c| {
        h.has_remote("publicRequested", None) && c.has_remote("publicHostVerified", None)
    });

    // 被控确认 → 会话建立 → 键鼠 → 断开。
    host.call_write(
        r#"{"method":"remote.publicRespond","accept":true,"permissions":{"view":true,"input":true,"clipboard":true}}"#,
    );
    pump_both_until(&mut host, &mut ctrl, "accepted", |_h, c| {
        c.has_remote("remoteAccepted", None)
    });
    ctrl.call_write(
        r#"{"method":"remote.publicSendInput","event":{"kind":"keyDown","key":65,"text":"a","modifiers":0}}"#,
    );
    pump_both_until(&mut host, &mut ctrl, "input delivered", |h, _c| {
        h.has_remote("remoteInput", None)
    });
    ctrl.call_write(r#"{"method":"remote.publicEnd"}"#);
    pump_both_until(&mut host, &mut ctrl, "ended", |h, _c| {
        h.has_remote("remoteEnded", None)
    });

    let audit = call(host_handle, r#"{"method":"remote.publicAudit"}"#);
    let types: Vec<&str> = arr(&audit, "audit")
        .iter()
        .filter_map(|a| a.get("type").and_then(|t| t.as_str()))
        .collect();
    for expect in [
        "codeIssued",
        "attemptRejected",
        "sessionAccepted",
        "sessionEnded",
    ] {
        assert!(types.contains(&expect), "audit missing {expect}: {types:?}");
    }
    host.call_write(r#"{"method":"remote.publicDisable"}"#);
    eprintln!(
        "public relay flow ok: id={public_id} host_events={} ctrl_events={}",
        host.events.len(),
        ctrl.events.len()
    );
    unsafe {
        llcore_engine_close(ctrl_handle);
        llcore_engine_close(host_handle);
    }
}
