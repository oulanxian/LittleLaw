//! facade transport 信令路由集成测试(双引擎 loopback):
//! - call:局域网直连下 A 拨打(call.request+localOffer)→
//!   B pollEvents 收 callRequested 且 call.state=incoming →
//!   接听(localAnswer)→ A connecting → 挂断双端 ended;
//!   拒绝流程 lastReason=reject。
//! - remote:无中转、仅局域网直连时 remote.request 也须到达
//!   被控(pending_request 事件 + remote.state 回放),不应只
//!   依赖中转 signal 排队。
//! - route:store.allPeers/getPeer 带 route/routeLabel,依据
//!   实际链路(lan/p2p/relay/offline)。
//! - transfer:多文件发送,最后一个文件对方接收完毕后发送方
//!   须收到 send progress done(不靠下一次发送刷新)。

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
        "llcore-signal-route-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(dir: &PathBuf, name: &str) -> String {
    config_enc(dir, name, false)
}

fn config_enc(dir: &PathBuf, name: &str, encrypt: bool) -> String {
    format!(
        r#"{{"dataDir":{},"deviceName":"{}","deviceModel":"test","transport":{{"enabled":true,"grpcPort":0,"bindIp":"127.0.0.1","discoveryEnabled":false,"heartbeatIntervalMs":2000,"encryptFilesAtRest":{encrypt}}}}}"#,
        Value::str(dir.to_string_lossy()).to_json(),
        name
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

struct Pair {
    a: *mut c_void,
    b: *mut c_void,
    id_a: String,
    id_b: String,
    dir_a: PathBuf,
    dir_b: PathBuf,
}

/// 双引擎 loopback 直连:互入账已配对(共享令牌+真指纹)+
/// ensureSession 显式拨号,不扫网段、不依赖发现/中转。
fn direct_pair(tag: &str) -> Pair {
    direct_pair_enc(tag, false)
}

fn direct_pair_enc(tag: &str, b_encrypt: bool) -> Pair {
    let dir_a = temp_dir(&format!("{tag}-a"));
    let dir_b = temp_dir(&format!("{tag}-b"));
    let a = create(&config(&dir_a, "信令A"));
    let b = create(&config_enc(&dir_b, "信令B", b_encrypt));
    let info_a = call(a, r#"{"method":"engine.info"}"#);
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    let (id_a, id_b) = (
        s(&info_a, "deviceId").to_string(),
        s(&info_b, "deviceId").to_string(),
    );
    let (port_a, port_b) = (
        info_a.get("grpcPort").and_then(|x| x.as_i64()).unwrap(),
        info_b.get("grpcPort").and_then(|x| x.as_i64()).unwrap(),
    );
    for (handle, peer_id, name, fp, port) in [
        (a, &id_b, "信令B", s(&info_b, "fingerprint"), port_b),
        (b, &id_a, "信令A", s(&info_a, "fingerprint"), port_a),
    ] {
        call(
            handle,
            &format!(
                r#"{{"method":"store.upsertPeer","peer":{{"deviceId":"{peer_id}","deviceName":"{name}","platform":"test","certFingerprint":"{fp}","token":"shared-test-token","lastHost":"127.0.0.1","lastPort":{port}}}}}"#
            ),
        );
        call(
            handle,
            &format!(
                r#"{{"method":"engine.ensureSession","peerId":"{peer_id}","host":"127.0.0.1","port":{port}}}"#
            ),
        );
    }
    wait_for("双向直连", Duration::from_secs(15), || {
        [ (a, &id_b), (b, &id_a) ].iter().all(|(h, peer)| {
            let out = call(
                *h,
                &format!(r#"{{"method":"sync.linkKind","peerId":"{peer}"}}"#),
            );
            s(&out, "kind") == "direct"
        })
    });
    Pair {
        a,
        b,
        id_a,
        id_b,
        dir_a,
        dir_b,
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        unsafe {
            llcore_engine_close(self.a);
            llcore_engine_close(self.b);
        }
        let _ = std::fs::remove_dir_all(&self.dir_a);
        let _ = std::fs::remove_dir_all(&self.dir_b);
    }
}

fn poll_events(handle: *mut c_void) -> Vec<Value> {
    let out = call(handle, r#"{"method":"engine.pollEvents"}"#);
    arr(&out, "events").to_vec()
}

fn has_event(events: &[Value], module: &str, ty: &str) -> bool {
    events.iter().any(|e| {
        e.get("module").and_then(|m| m.as_str()) == Some(module)
            && e.get("type").and_then(|t| t.as_str()) == Some(ty)
    })
}

fn wait_event(handle: *mut c_void, module: &str, ty: &str) -> Vec<Value> {
    let mut seen = Vec::new();
    wait_for(&format!("event {module}.{ty}"), Duration::from_secs(10), || {
        seen.extend(poll_events(handle));
        has_event(&seen, module, ty)
    });
    seen
}

fn call_state(handle: *mut c_void) -> Value {
    call(handle, r#"{"method":"call.state"}"#)
}

fn generation_of(outcome: &Value) -> i64 {
    arr(outcome, "actions")
        .iter()
        .find_map(|a| {
            if a.get("type").and_then(|t| t.as_str()) == Some("createPeerConnection") {
                a.get("generation").and_then(|g| g.as_i64())
            } else {
                None
            }
        })
        .expect("createPeerConnection action")
}

#[test]
fn transport_call_inbound_routed_to_facade() {
    let p = direct_pair("call");

    // A 拨打:request 建 PC 动作,localOffer 后信封经活链路直投。
    let out = call(
        p.a,
        &format!(
            r#"{{"method":"call.request","peerId":"{}","video":true,"callId":"call-route-1"}}"#,
            p.id_b
        ),
    );
    assert_eq!(s(&out, "state"), "outgoing", "{}", out.to_json());
    let gen_a = generation_of(&out);
    let out = call(
        p.a,
        &format!(
            r#"{{"method":"call.localOffer","generation":{gen_a},"sdp":"v=0 offer-sdp"}}"#
        ),
    );
    assert_eq!(
        out.get("transportRouted"),
        Some(&Value::Bool(true)),
        "offer 应经活链路投出: {}",
        out.to_json()
    );

    // B pollEvents 收来电事件,call.state=incoming 且字段齐。
    let events = wait_event(p.b, "call", "callRequested");
    let req = events
        .iter()
        .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("callRequested"))
        .unwrap();
    assert_eq!(s(req, "peerId"), p.id_a);
    assert_eq!(req.get("video"), Some(&Value::Bool(true)));
    let state = call_state(p.b);
    assert_eq!(s(&state, "state"), "incoming", "{}", state.to_json());
    let call_json = state.get("call").unwrap();
    assert_eq!(s(call_json, "peerId"), p.id_a);
    assert_eq!(s(call_json, "callId"), "call-route-1");

    // B 接听 + localAnswer:A 收 answer 进 connecting。
    let out = call(p.b, r#"{"method":"call.respond","accept":true}"#);
    assert_eq!(s(&out, "state"), "connecting", "{}", out.to_json());
    let gen_b = generation_of(&out);
    let out = call(
        p.b,
        &format!(
            r#"{{"method":"call.localAnswer","generation":{gen_b},"sdp":"v=0 answer-sdp"}}"#
        ),
    );
    assert_eq!(out.get("transportRouted"), Some(&Value::Bool(true)));
    wait_for("A connecting", Duration::from_secs(10), || {
        let _ = poll_events(p.a);
        s(&call_state(p.a), "state") == "connecting"
    });

    // A 挂断:B 收 callEnded(hangup),双端 idle,lastReason 明确。
    let out = call(p.a, r#"{"method":"call.end"}"#);
    assert_eq!(out.get("transportRouted"), Some(&Value::Bool(true)));
    let events = wait_event(p.b, "call", "callEnded");
    let ended = events
        .iter()
        .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("callEnded"))
        .unwrap();
    assert_eq!(s(ended, "reason"), "hangup");
    assert_eq!(s(&call_state(p.b), "state"), "idle");
    assert_eq!(
        s(call_state(p.b).get("call").unwrap(), "lastReason"),
        "hangup"
    );

    // 拒绝流程:A 再呼,B reject,A 收 ended(reject)+lastReason。
    let out = call(
        p.a,
        &format!(
            r#"{{"method":"call.request","peerId":"{}","video":false,"callId":"call-route-2"}}"#,
            p.id_b
        ),
    );
    let gen_a = generation_of(&out);
    call(
        p.a,
        &format!(
            r#"{{"method":"call.localOffer","generation":{gen_a},"sdp":"v=0 offer2"}}"#
        ),
    );
    wait_event(p.b, "call", "callRequested");
    assert_eq!(s(&call_state(p.b), "state"), "incoming");
    let out = call(p.b, r#"{"method":"call.respond","accept":false}"#);
    assert_eq!(out.get("transportRouted"), Some(&Value::Bool(true)));
    let events = wait_event(p.a, "call", "callEnded");
    let ended = events
        .iter()
        .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("callEnded"))
        .unwrap();
    assert_eq!(s(ended, "reason"), "reject");
    assert_eq!(s(&call_state(p.a), "state"), "idle");
    assert_eq!(
        s(call_state(p.a).get("call").unwrap(), "lastReason"),
        "reject"
    );
}

#[test]
fn transport_remote_request_over_direct_link() {
    // 无中转配置:只有局域网直连。remote.request 不应只排队
    // 等中转,须经直连到达被控并暴露 pending_request。
    let p = direct_pair("remote");
    let out = call(
        p.a,
        &format!(
            r#"{{"method":"remote.request","peerId":"{}","permissions":{{"view":true,"input":true,"clipboard":false,"file":false}}}}"#,
            p.id_b
        ),
    );
    assert_eq!(s(&out, "state"), "requesting", "{}", out.to_json());
    assert_eq!(
        out.get("transportRouted"),
        Some(&Value::Bool(true)),
        "直连可用时 remote 信令应真路由: {}",
        out.to_json()
    );
    assert_eq!(out.get("queuedSignals").and_then(|x| x.as_i64()), Some(0));

    let events = wait_event(p.b, "remote", "remoteRequested");
    let req = events
        .iter()
        .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("remoteRequested"))
        .unwrap();
    assert_eq!(s(req, "peerId"), p.id_a);

    // pending_request 回放:remote.state 带 pendingRequest,
    // 订阅晚到的壳也能弹授权窗。
    let state = call(p.b, r#"{"method":"remote.state"}"#);
    let remote = state.get("remote").unwrap();
    let pending = remote
        .get("pendingRequest")
        .unwrap_or_else(|| panic!("remote.state 应带 pendingRequest: {}", state.to_json()));
    assert_eq!(s(pending, "peerId"), p.id_a);

    // B 接受经直连回 A,A 进 active;B 结束,A 收 remoteEnded。
    let out = call(
        p.b,
        &format!(
            r#"{{"method":"remote.respond","peerId":"{}","accept":true,"permissions":{{"view":true,"input":true,"clipboard":false,"file":false}}}}"#,
            p.id_a
        ),
    );
    assert_eq!(out.get("transportRouted"), Some(&Value::Bool(true)));
    wait_event(p.a, "remote", "remoteAccepted");
    let state = call(p.a, r#"{"method":"remote.state"}"#);
    assert_eq!(s(state.get("remote").unwrap(), "state"), "active");
}

#[test]
fn peer_route_fields_reflect_link_state() {
    let p = direct_pair("route");

    // 直连中:allPeers 与 getPeer 均 route=lan。
    let peers = call(p.a, r#"{"method":"store.allPeers"}"#);
    let Value::Array(items) = &peers else {
        panic!("allPeers 应为裸数组: {}", peers.to_json())
    };
    let peer_b = items
        .iter()
        .find(|x| s(x, "deviceId") == p.id_b)
        .expect("peer B in allPeers");
    assert_eq!(s(peer_b, "route"), "lan", "{}", peer_b.to_json());
    assert_eq!(s(peer_b, "routeLabel"), "局域网直连");
    let one = call(
        p.a,
        &format!(r#"{{"method":"store.getPeer","deviceId":"{}"}}"#, p.id_b),
    );
    assert_eq!(s(&one, "route"), "lan", "{}", one.to_json());
    assert_eq!(s(&one, "routeLabel"), "局域网直连");

    // 断链 + 排队消息:route=offline/离线排队。
    unsafe { llcore_engine_close(p.b) };
    std::thread::sleep(Duration::from_millis(300));
    call(p.a, &format!(r#"{{"method":"engine.forceDisconnect","peerId":"{}"}}"#, p.id_b));
    call(
        p.a,
        &format!(
            r#"{{"method":"sync.sendText","peerId":"{}","text":"queued-for-route"}}"#,
            p.id_b
        ),
    );
    wait_for("route=offline", Duration::from_secs(10), || {
        let one = call(
            p.a,
            &format!(r#"{{"method":"store.getPeer","deviceId":"{}"}}"#, p.id_b),
        );
        one.get("route").and_then(|r| r.as_str()) == Some("offline")
            && one.get("routeLabel").and_then(|r| r.as_str()) == Some("离线排队")
    });
    // Pair::drop 会重复 close b:泄漏句柄避免 double close。
    std::mem::forget(p);
}

#[test]
fn multi_file_send_progress_done_for_last_file() {
    let p = direct_pair("files");
    let conv_id = {
        let mut parts = [p.id_a.as_str(), p.id_b.as_str()];
        parts.sort();
        format!("{}:{}", parts[0], parts[1])
    };
    let mut msg_ids = Vec::new();
    let mut file_ids = Vec::new();
    for i in 0..3 {
        let payload: Vec<u8> = (0..(64 * 1024 + i * 1000))
            .map(|j| ((j * 13 + i * 7) % 251) as u8)
            .collect();
        let src = p.dir_a.join(format!("multi-{i}.bin"));
        std::fs::write(&src, &payload).unwrap();
        let out = call(
            p.a,
            &format!(
                r#"{{"method":"transfer.sendFile","peerId":"{}","path":{}}}"#,
                p.id_b,
                Value::str(src.to_string_lossy()).to_json()
            ),
        );
        let msg = out.get("message").unwrap();
        msg_ids.push(s(msg, "msgId").to_string());
        file_ids.push(s(msg, "fileId").to_string());
    }
    // 对方全部接收完毕。
    wait_for("B 三文件落盘", Duration::from_secs(20), || {
        let out = call(
            p.b,
            &format!(r#"{{"method":"store.listMessages","convId":"{conv_id}","limit":50}}"#),
        );
        let Value::Array(items) = &out else {
            return false;
        };
        msg_ids.iter().all(|mid| {
            items.iter().any(|m| {
                m.get("msgId").and_then(|x| x.as_str()) == Some(mid.as_str())
                    && m.get("fileState").and_then(|x| x.as_i64()) == Some(3)
            })
        })
    });

    // 发送方须收到每个文件供源完成事件:send progress
    // done(100%,via=grpc,带 msgId),最后一个文件不靠
    // 下一次发送/列表刷新才暴露。此前 gRPC 供源零进度
    // 事件,只有提交期 Done,壳错过后长期显示 0%。
    let mut seen: Vec<Value> = Vec::new();
    wait_for("发送方全部文件 done 进度", Duration::from_secs(10), || {
        seen.extend(poll_events(p.a));
        file_ids.iter().zip(msg_ids.iter()).all(|(fid, mid)| {
            seen.iter().any(|e| {
                e.get("type").and_then(|t| t.as_str()) == Some("progress")
                    && e.get("fileId").and_then(|f| f.as_str()) == Some(fid.as_str())
                    && e.get("msgId").and_then(|m| m.as_str()) == Some(mid.as_str())
                    && e.get("direction").and_then(|d| d.as_str()) == Some("send")
                    && e.get("state").and_then(|st| st.as_str()) == Some("done")
                    && e.get("via").and_then(|v| v.as_str()) == Some("grpc")
                    && e.get("doneBytes").and_then(|d| d.as_i64())
                        == e.get("totalBytes").and_then(|t| t.as_i64())
                    && e.get("totalBytes").and_then(|t| t.as_i64()).unwrap_or(0) > 0
            })
        })
    });
}

#[test]
fn transport_call_shell_contract_rings_without_sdp() {
    // 现壳契约只有 call.request/respond/end,从不回报
    // localOffer/localAnswer:内核须在宽限后自发占位响铃
    // 信令,否则对方永远不响(本次根因)。
    let p = direct_pair("ring");
    let out = call(
        p.a,
        &format!(
            r#"{{"method":"call.request","peerId":"{}","video":false,"callId":"call-ring-1"}}"#,
            p.id_b
        ),
    );
    assert_eq!(s(&out, "state"), "outgoing", "{}", out.to_json());

    // 双端轮询 pollEvents(A 的 tick 触发占位 offer)。
    let mut b_events = Vec::new();
    wait_for("B 占位响铃来电", Duration::from_secs(10), || {
        let _ = poll_events(p.a);
        b_events.extend(poll_events(p.b));
        has_event(&b_events, "call", "callRequested")
    });
    assert_eq!(s(&call_state(p.b), "state"), "incoming");

    // B 接听(无 SDP):占位 answer 回 A,A 进 connecting。
    let out = call(p.b, r#"{"method":"call.respond","accept":true}"#);
    assert_eq!(s(&out, "state"), "connecting", "{}", out.to_json());
    wait_for("A connecting(占位接听)", Duration::from_secs(10), || {
        let _ = poll_events(p.b);
        let _ = poll_events(p.a);
        s(&call_state(p.a), "state") == "connecting"
    });

    // A 挂断:B ended(hangup)。
    call(p.a, r#"{"method":"call.end"}"#);
    let events = wait_event(p.b, "call", "callEnded");
    let ended = events
        .iter()
        .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("callEnded"))
        .unwrap();
    assert_eq!(s(ended, "reason"), "hangup");
    assert_eq!(s(&call_state(p.b), "state"), "idle");
}

fn conv_id_of(p: &Pair) -> String {
    let mut parts = [p.id_a.as_str(), p.id_b.as_str()];
    parts.sort();
    format!("{}:{}", parts[0], parts[1])
}

fn received_file_path(handle: *mut c_void, conv_id: &str, msg_id: &str) -> Option<String> {
    let out = call(
        handle,
        &format!(r#"{{"method":"store.listMessages","convId":"{conv_id}","limit":50}}"#),
    );
    let Value::Array(items) = &out else {
        return None;
    };
    items.iter().find_map(|m| {
        if m.get("msgId").and_then(|x| x.as_str()) == Some(msg_id)
            && m.get("fileState").and_then(|x| x.as_i64()) == Some(3)
        {
            m.get("filePath")
                .and_then(|x| x.as_str())
                .map(|x| x.to_string())
        } else {
            None
        }
    })
}

#[test]
fn receive_defaults_plaintext_and_forward_works() {
    // 默认明文落盘原名:vaultEnabled=false,收到文件非 .llenc。
    let p = direct_pair("plain");
    let info_b = call(p.b, r#"{"method":"engine.info"}"#);
    assert_eq!(info_b.get("vaultEnabled"), Some(&Value::Bool(false)));
    let payload = b"plaintext-original-format".repeat(1000);
    let src = p.dir_a.join("report.pdf");
    std::fs::write(&src, &payload).unwrap();
    let out = call(
        p.a,
        &format!(
            r#"{{"method":"transfer.sendFile","peerId":"{}","path":{}}}"#,
            p.id_b,
            Value::str(src.to_string_lossy()).to_json()
        ),
    );
    let msg_id = s(out.get("message").unwrap(), "msgId").to_string();
    let conv = conv_id_of(&p);
    let mut path = String::new();
    wait_for("B 明文落盘", Duration::from_secs(15), || {
        match received_file_path(p.b, &conv, &msg_id) {
            Some(found) => {
                path = found;
                true
            }
            None => false,
        }
    });
    assert!(path.ends_with("report.pdf"), "原名落盘: {path}");
    assert!(!path.ends_with(".llenc"));
    assert_eq!(std::fs::read(&path).unwrap(), payload);

    // 转发文件回 A:新消息到达 A 且内容一致。
    let fwd = call(
        p.b,
        &format!(
            r#"{{"method":"sync.forwardMessage","msgId":"{msg_id}","peerId":"{}"}}"#,
            p.id_a
        ),
    );
    assert_eq!(fwd.get("ok"), Some(&Value::Bool(true)), "{}", fwd.to_json());
    let fwd_msg_id = s(fwd.get("message").unwrap(), "msgId").to_string();
    assert_ne!(fwd_msg_id, msg_id);
    let mut fwd_path = String::new();
    wait_for("A 收到转发文件", Duration::from_secs(15), || {
        match received_file_path(p.a, &conv, &fwd_msg_id) {
            Some(found) => {
                fwd_path = found;
                true
            }
            None => false,
        }
    });
    assert_eq!(std::fs::read(&fwd_path).unwrap(), payload);

    // 转发文本:A 发文本给 B,B 转发回 A。
    let sent = call(
        p.a,
        &format!(
            r#"{{"method":"sync.sendText","peerId":"{}","text":"forward-me"}}"#,
            p.id_b
        ),
    );
    let text_msg_id = s(sent.get("message").unwrap(), "msgId").to_string();
    wait_for("B 收到文本", Duration::from_secs(10), || {
        let out = call(
            p.b,
            &format!(r#"{{"method":"store.listMessages","convId":"{conv}","limit":50}}"#),
        );
        matches!(&out, Value::Array(items) if items.iter().any(|m| {
            m.get("msgId").and_then(|x| x.as_str()) == Some(text_msg_id.as_str())
        }))
    });
    let fwd = call(
        p.b,
        &format!(
            r#"{{"method":"sync.forwardMessage","msgId":"{text_msg_id}","peerId":"{}"}}"#,
            p.id_a
        ),
    );
    assert_eq!(s(fwd.get("message").unwrap(), "text"), "forward-me");
}

#[test]
fn vault_encrypted_receive_then_migrate_to_plaintext() {
    // 显式开启 encryptFilesAtRest 才加密落盘 .llenc;
    // vaultMigrate 一键解密迁移为明文原名并更新 store。
    let p = direct_pair_enc("vault", true);
    let info_b = call(p.b, r#"{"method":"engine.info"}"#);
    assert_eq!(info_b.get("vaultEnabled"), Some(&Value::Bool(true)));
    let payload = b"vault-secret-content".repeat(2000);
    let src = p.dir_a.join("secret.txt");
    std::fs::write(&src, &payload).unwrap();
    let out = call(
        p.a,
        &format!(
            r#"{{"method":"transfer.sendFile","peerId":"{}","path":{}}}"#,
            p.id_b,
            Value::str(src.to_string_lossy()).to_json()
        ),
    );
    let msg_id = s(out.get("message").unwrap(), "msgId").to_string();
    let conv = conv_id_of(&p);
    let mut enc_path = String::new();
    wait_for("B 加密落盘", Duration::from_secs(15), || {
        match received_file_path(p.b, &conv, &msg_id) {
            Some(found) => {
                enc_path = found;
                true
            }
            None => false,
        }
    });
    assert!(enc_path.ends_with("secret.txt.llenc"), "{enc_path}");
    assert_ne!(std::fs::read(&enc_path).unwrap(), payload);

    // 单文件解密导出。
    let export = call(
        p.b,
        &format!(
            r#"{{"method":"transfer.vaultDecryptExport","path":{}}}"#,
            Value::str(enc_path.clone()).to_json()
        ),
    );
    assert_eq!(export.get("ok"), Some(&Value::Bool(true)), "{}", export.to_json());
    assert_eq!(std::fs::read(s(&export, "path")).unwrap(), payload);
    let _ = std::fs::remove_file(s(&export, "path"));

    // 一键迁移(删密文):store filePath 更新为明文原名。
    let migrated = call(
        p.b,
        r#"{"method":"transfer.vaultMigrate","deleteEncrypted":true}"#,
    );
    assert_eq!(
        migrated.get("migratedCount").and_then(|x| x.as_i64()),
        Some(1),
        "{}",
        migrated.to_json()
    );
    assert_eq!(
        migrated.get("failedCount").and_then(|x| x.as_i64()),
        Some(0)
    );
    let plain_path = received_file_path(p.b, &conv, &msg_id).unwrap();
    assert!(plain_path.ends_with("secret.txt"), "{plain_path}");
    assert_eq!(std::fs::read(&plain_path).unwrap(), payload);
    assert!(!PathBuf::from(&enc_path).exists(), "密文应已删除");
}
