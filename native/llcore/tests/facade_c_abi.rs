//! 阶段 5 门面引擎 C ABI 冒烟:建引擎、discovery announce 构建/解析、
//! pairing pending 回放 + 两阶段配对、transfer 内存流程、
//! rendezvous 帧、sync sendText(探长不重复副作用)。

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;

use llcore::facade_ffi::{llcore_engine_call, llcore_engine_close, llcore_engine_create};
use llcore::json::{self, Value};
use llcore::util::{base64_decode, base64_encode};

const NOW: i64 = 1_700_000_000_000;

fn create(config: &str) -> *mut c_void {
    let mut handle: *mut c_void = ptr::null_mut();
    let code = unsafe { llcore_engine_create(config.as_ptr(), config.len(), &mut handle) };
    assert_eq!(code, 0, "engine create failed: {config}");
    assert!(!handle.is_null());
    handle
}

/// 探长 + 逐字节相同重试(副作用不重复执行的约定路径)。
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

fn call_code(handle: *mut c_void, req: &str) -> i32 {
    let mut out_len = 0usize;
    unsafe {
        llcore_engine_call(
            handle,
            req.as_ptr(),
            req.len(),
            ptr::null_mut(),
            0,
            &mut out_len,
        )
    }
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

fn has_event(v: &Value, ty: &str) -> bool {
    arr(v, "events")
        .iter()
        .any(|e| e.get("type").and_then(|t| t.as_str()) == Some(ty))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "llcore-facade-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn facade_engine_smoke() {
    assert_eq!(llcore::llcore_abi_version(), 5);

    // 坏配置:无 dataDir/identity、deviceId 与身份不一致。
    let mut bad: *mut c_void = ptr::null_mut();
    let cfg = br#"{"deviceName":"x"}"#;
    assert_ne!(
        unsafe { llcore_engine_create(cfg.as_ptr(), cfg.len(), &mut bad) },
        0
    );

    let dir_a = temp_dir("a");
    let dir_b = temp_dir("b");
    let a = create(&format!(
        r#"{{"dataDir":{},"deviceName":"Alice","grpcPort":47520}}"#,
        Value::str(dir_a.to_string_lossy()).to_json()
    ));
    let b = create(&format!(
        r#"{{"dataDir":{},"deviceName":"Bob","grpcPort":47522}}"#,
        Value::str(dir_b.to_string_lossy()).to_json()
    ));

    let info_a = call(a, r#"{"method":"engine.info"}"#);
    let info_b = call(b, r#"{"method":"engine.info"}"#);
    let (id_a, id_b) = (
        s(&info_a, "deviceId").to_string(),
        s(&info_b, "deviceId").to_string(),
    );
    assert_ne!(id_a, id_b);
    assert_eq!(info_a.get("abiVersion").and_then(|x| x.as_i64()), Some(5));
    assert_eq!(s(&info_a, "fingerprint").len(), 64);
    assert_eq!(
        info_a.get("vaultEnabled"),
        Some(&Value::Bool(false)),
        "默认明文落盘,vault 仅显式开启"
    );

    // 未知模块/方法报错。
    assert_eq!(call_code(a, r#"{"method":"nope.x"}"#), -1);
    assert_eq!(call_code(a, r#"{"method":"discovery.nope"}"#), -1);
    assert_eq!(call_code(a, r#"{"method":"sendText"}"#), -1);

    // ---- discovery:announce 构建 / 解析 / 入向跟踪 ----
    let announce = call(
        a,
        &format!(r#"{{"method":"discovery.buildAnnounce","nowMs":{NOW}}}"#),
    );
    let datagram = s(&announce, "datagramBase64").to_string();
    assert_eq!(arr(&announce, "outgoing").len(), 1);

    let parsed = call(
        b,
        &format!(r#"{{"method":"discovery.parseAnnounce","datagramBase64":"{datagram}"}}"#),
    );
    assert_eq!(parsed.get("valid"), Some(&Value::Bool(true)));
    assert_eq!(
        s(
            parsed.get("packet").unwrap().get("device").unwrap(),
            "deviceId"
        ),
        id_a
    );

    let handle_req = format!(
        r#"{{"method":"discovery.handleDatagram","datagramBase64":"{datagram}","host":"192.168.1.2","srcPort":47521,"nowMs":{NOW}}}"#
    );
    let accepted = call(b, &handle_req);
    assert_eq!(accepted.get("accepted"), Some(&Value::Bool(true)));
    assert_eq!(accepted.get("isNew"), Some(&Value::Bool(true)));
    assert_eq!(accepted.get("replyDue"), Some(&Value::Bool(true)));
    assert!(has_event(&accepted, "deviceAccepted"));
    // 同报文重放被拒(中间隔了其他调用,探长缓存已失效)。
    let replay = call(b, &handle_req);
    assert_eq!(replay.get("accepted"), Some(&Value::Bool(false)));
    assert_eq!(s(&replay, "rejectReason"), "replayOrStaleTimestamp");
    // 自身宣告被拒。
    let self_seen = call(a, &handle_req);
    assert_eq!(s(&self_seen, "rejectReason"), "selfAnnouncement");

    let current = call(b, r#"{"method":"discovery.current"}"#);
    assert_eq!(arr(&current, "devices").len(), 1);

    // ---- pairing:pending 回放 + 两阶段配对 ----
    let begin = call(
        b,
        &format!(
            r#"{{"method":"pairing.beginPairRequest","host":"192.168.1.2","port":47520,"targetDeviceId":"{id_a}"}}"#
        ),
    );
    let request_id = s(&begin, "requestId").to_string();
    let pair_request = s(&begin, "requestBase64").to_string();

    let pending_out = call(
        a,
        &format!(
            r#"{{"method":"pairing.onPairRequest","requestBase64":"{pair_request}","host":"192.168.1.3","nowMs":{NOW}}}"#
        ),
    );
    assert_eq!(s(&pending_out, "status"), "pending");
    assert_eq!(s(pending_out.get("pending").unwrap(), "pin").len(), 6);

    // UI 订阅晚到:pendingRequests 回放。
    let replayed = call(
        a,
        &format!(
            r#"{{"method":"pairing.pendingRequests","nowMs":{}}}"#,
            NOW + 1
        ),
    );
    assert_eq!(arr(&replayed, "pending").len(), 1);
    assert!(has_event(&replayed, "pairRequested"));
    assert_eq!(s(&arr(&replayed, "pending")[0], "requestId"), request_id);

    let responded = call(
        a,
        &format!(
            r#"{{"method":"pairing.respond","requestId":"{request_id}","accept":true,"nowMs":{}}}"#,
            NOW + 2
        ),
    );
    let completions = arr(&responded, "completions");
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].get("response").unwrap().get("accepted"),
        Some(&Value::Bool(true))
    );
    let pair_response = s(&completions[0], "responseBase64").to_string();

    let client = call(
        b,
        &format!(
            r#"{{"method":"pairing.onPairResponse","requestId":"{request_id}","responseBase64":"{pair_response}","observedFingerprint":"{}","host":"192.168.1.2","port":47520}}"#,
            s(&info_a, "fingerprint")
        ),
    );
    assert_eq!(s(&client, "status"), "confirm");
    let confirm_request = s(&client, "requestBase64").to_string();

    let confirmed = call(
        a,
        &format!(
            r#"{{"method":"pairing.onConfirmPair","requestBase64":"{confirm_request}","nowMs":{}}}"#,
            NOW + 3
        ),
    );
    assert_eq!(
        confirmed.get("response").unwrap().get("ok"),
        Some(&Value::Bool(true))
    );
    assert!(has_event(&confirmed, "peerPaired"));
    let confirm_response = s(&confirmed, "responseBase64").to_string();

    let paired = call(
        b,
        &format!(
            r#"{{"method":"pairing.onConfirmResponse","requestId":"{request_id}","responseBase64":"{confirm_response}","nowMs":{}}}"#,
            NOW + 4
        ),
    );
    assert_eq!(s(&paired, "status"), "paired");
    assert!(has_event(&paired, "peerPaired"));

    // store. 转发:双向入账。
    let peers_a = call(a, r#"{"method":"store.allPeers"}"#);
    assert_eq!(peers_a.as_array().unwrap().len(), 1);
    assert_eq!(s(&peers_a.as_array().unwrap()[0], "deviceId"), id_b);
    let peers_b = call(b, r#"{"method":"store.allPeers"}"#);
    assert_eq!(s(&peers_b.as_array().unwrap()[0], "deviceId"), id_a);

    // ---- sync.sendText(探长重试不双写 op) ----
    call(
        a,
        &format!(r#"{{"method":"sync.linkUp","peerId":"{id_b}"}}"#),
    );
    let sent = call(
        a,
        &format!(
            r#"{{"method":"sync.sendText","peerId":"{id_b}","text":"hi","msgId":"facade1","createdAtMs":{NOW}}}"#
        ),
    );
    assert_eq!(arr(&sent, "outgoing").len(), 1);
    assert_eq!(s(sent.get("message").unwrap(), "msgId"), "facade1");
    let ops = call(
        a,
        &format!(r#"{{"method":"store.opsSince","peerId":"{id_b}","seq":0}}"#),
    );
    assert_eq!(ops.as_array().unwrap().len(), 1, "探长重试不得双写");

    // ---- transfer:内存源 → 内存汇全流程 ----
    let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    call(
        a,
        &format!(
            r#"{{"method":"transfer.registerSource","fileId":"file-1","dataBase64":"{}"}}"#,
            base64_encode(&payload)
        ),
    );
    let started = call(
        a,
        &format!(
            r#"{{"method":"transfer.startReceive","peerId":"{id_b}","msgId":"m1","fileId":"file-1","fileName":"hello.bin","fileSize":{},"memory":true,"nowMs":{NOW}}}"#,
            payload.len()
        ),
    );
    assert_eq!(arr(&started, "outgoing").len(), 1, "拉取请求信封");

    let served = call(
        a,
        &format!(
            r#"{{"method":"transfer.handleFetchRequest","peerId":"{id_b}","request":{{"fileId":"file-1","offset":0,"attempt":1}},"nowMs":{NOW}}}"#
        ),
    );
    let frames = arr(&served, "outgoing").to_vec();
    assert!(frames.len() >= 2, "100KB 应多帧: {}", frames.len());
    let mut finished = false;
    for frame in &frames {
        let out = call(
            a,
            &format!(
                r#"{{"method":"transfer.handleFileData","peerId":"{id_b}","envelopeBase64":"{}","nowMs":{}}}"#,
                s(frame, "envelopeBase64"),
                NOW + 10
            ),
        );
        finished |= has_event(&out, "receiveFinished");
    }
    assert!(finished, "收满应产出 receiveFinished");

    let acked = call(
        a,
        &format!(
            r#"{{"method":"transfer.handleFileDataAck","peerId":"{id_b}","ack":{{"fileId":"file-1","ackedOffset":{},"attempt":1}},"nowMs":{}}}"#,
            payload.len(),
            NOW + 11
        ),
    );
    assert!(has_event(&acked, "serveFinished"));

    let memory = call(a, r#"{"method":"transfer.memoryData","fileId":"file-1"}"#);
    assert_eq!(base64_decode(s(&memory, "dataBase64")).unwrap(), payload);

    // ---- rendezvous:start → challenge/hello → hello_ok → 邮箱 ----
    let started = call(
        a,
        &format!(r#"{{"method":"rendezvous.start","nowMs":{NOW}}}"#),
    );
    let actions = arr(&started, "actions");
    assert_eq!(actions.len(), 1);
    assert_eq!(s(&actions[0], "type"), "connect");
    let generation = actions[0]
        .get("generation")
        .and_then(|x| x.as_i64())
        .unwrap();

    let hello = call(
        a,
        &format!(
            r#"{{"method":"rendezvous.handleFrame","generation":{generation},"frameText":"{{\"type\":\"challenge\",\"nonce\":\"abc123\"}}","nowMs":{NOW}}}"#
        ),
    );
    let hello_frames = arr(&hello, "frames");
    assert_eq!(hello_frames.len(), 1);
    let hello_text = s(&hello_frames[0], "frameText");
    assert!(hello_text.contains(r#""type":"hello""#), "{hello_text}");
    assert!(hello_text.contains(&id_a), "{hello_text}");

    let up = call(
        a,
        &format!(
            r#"{{"method":"rendezvous.handleFrame","generation":{generation},"frameText":"{{\"type\":\"hello_ok\",\"serverTime\":123}}","nowMs":{NOW}}}"#
        ),
    );
    assert!(has_event(&up, "connected"));
    let types: Vec<_> = arr(&up, "frames").iter().map(|frame| {
        let message = json::parse(s(frame, "frameText")).unwrap();
        s(&message, "type").to_string()
    }).collect();
    assert_eq!(types, ["subscribe", "mailbox_fetch", "ice_servers"]);

    let state = call(a, r#"{"method":"rendezvous.state"}"#);
    assert_eq!(s(&state, "phase"), "up");
    assert_eq!(state.get("connected"), Some(&Value::Bool(true)));

    // 配对胶水已把 B 的令牌种入 rendezvous,可直接推邮箱。
    let pushed = call(
        a,
        &format!(
            r#"{{"method":"rendezvous.pushMailbox","to":"{id_b}","envelopeBase64":"{}"}}"#,
            base64_encode(b"envelope-bytes")
        ),
    );
    let push_frames = arr(&pushed, "frames");
    assert_eq!(push_frames.len(), 1);
    assert!(s(&push_frames[0], "frameText").contains("mailbox_push"));

    let ack = call(a, r#"{"method":"rendezvous.ackMail","ids":[7]}"#);
    assert!(s(&arr(&ack, "frames")[0], "frameText").contains("mailbox_ack"));

    // engine.tick 合并推进。
    let ticked = call(
        a,
        &format!(
            r#"{{"method":"engine.tick","nowMs":{},"randU32":42}}"#,
            NOW + 1000
        ),
    );
    assert!(ticked.get("frames").is_some());
    assert!(ticked.get("completions").is_some());

    let stopped = call(a, r#"{"method":"rendezvous.stop"}"#);
    assert_eq!(s(&arr(&stopped, "actions")[0], "type"), "close");

    unsafe {
        llcore_engine_close(a);
        llcore_engine_close(b);
        llcore_engine_close(ptr::null_mut());
    }
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

/// Windows 首启 -3 回归:dataDir 不可用时 engine_create 返回
/// LLCORE_ERR_IO 且 last-error 明细带操作与路径(不再只有裸 -3);
/// 成功创建后明细清空。嵌套不存在的 dataDir 须能首建身份。
#[test]
fn engine_create_io_failure_reports_detail() {
    use llcore::error::llcore_last_error_message;

    fn last_error() -> String {
        let mut need = 0usize;
        unsafe { llcore_last_error_message(ptr::null_mut(), 0, &mut need) };
        let mut buf = vec![0u8; need];
        let mut len = 0usize;
        let rc = unsafe {
            llcore_last_error_message(buf.as_mut_ptr(), buf.len(), &mut len)
        };
        assert_eq!(rc, 0);
        String::from_utf8(buf[..len].to_vec()).unwrap()
    }
    // JSON 里 Windows 路径反斜杠须转义;统一用正斜杠(Rust/Qt 均接受)。
    fn json_path(p: &std::path::Path) -> String {
        p.display().to_string().replace('\\', "/")
    }

    let base = temp_dir("iofail");
    let occupied = base.join("occupied");
    std::fs::write(&occupied, b"x").unwrap();
    let cfg = format!(r#"{{"dataDir":"{}"}}"#, json_path(&occupied));
    let mut handle: *mut c_void = ptr::null_mut();
    let rc = unsafe { llcore_engine_create(cfg.as_ptr(), cfg.len(), &mut handle) };
    assert_eq!(rc, -3, "dataDir is a file should be LLCORE_ERR_IO");
    assert!(handle.is_null());
    let detail = last_error();
    assert!(detail.contains("create data dir"), "{detail}");
    assert!(detail.contains("occupied"), "{detail}");

    // 嵌套新目录首建成功(身份三文件 + DB),且明细被清空。
    let nested = base.join("AppData").join("Roaming").join("LittleLaw");
    let cfg = format!(
        r#"{{"dataDir":"{}","deviceName":"Win","deviceModel":"Windows 11"}}"#,
        json_path(&nested)
    );
    let engine = create(&cfg);
    assert!(nested.join("identity.crt").exists());
    assert!(nested.join("identity.key").exists());
    assert!(nested.join("identity.json").exists());
    assert_eq!(last_error(), "");
    unsafe { llcore_engine_close(engine) };
    let _ = std::fs::remove_dir_all(&base);
}
