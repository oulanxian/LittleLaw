//! 阶段 4 sync C ABI 测试:store+sync 句柄、JSON 分发、探长不重复执行。

use std::ffi::c_void;
use std::ptr;

use llcore::json::{self, Value};
use llcore::store_ffi::{llcore_store_call, llcore_store_close, llcore_store_open};
use llcore::sync_ffi::{llcore_sync_call, llcore_sync_close, llcore_sync_create};

fn call(
    f: unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut u8, usize, *mut usize) -> i32,
    handle: *mut c_void,
    req: &str,
) -> Value {
    let mut out_len = 0usize;
    let code = unsafe {
        f(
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
        f(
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

#[test]
fn sync_c_abi_roundtrip_and_probe_no_double_send() {
    let path = b":memory:";
    let mut store: *mut c_void = ptr::null_mut();
    assert_eq!(
        unsafe { llcore_store_open(path.as_ptr(), path.len(), &mut store) },
        0
    );
    // 配对 peer 入库。
    call(
        llcore_store_call,
        store,
        r#"{"method":"upsertPeer","peer":{"deviceId":"dev-b","deviceName":"B","platform":"test","certFingerprint":"ff","token":"tok","pairedAtMs":1}}"#,
    );
    let mut sync: *mut c_void = ptr::null_mut();
    let me = b"dev-a";
    assert_eq!(
        unsafe { llcore_sync_create(store, me.as_ptr(), me.len(), &mut sync) },
        0
    );
    assert_eq!(llcore::llcore_abi_version(), 5);

    let up = call(
        llcore_sync_call,
        sync,
        r#"{"method":"linkUp","peerId":"dev-b"}"#,
    );
    assert_eq!(up.get("outgoing").unwrap().as_array().unwrap().len(), 1);

    // 探长+重试同一 sendText:只产生一条 op/一条 outgoing。
    let sent = call(
        llcore_sync_call,
        sync,
        r#"{"method":"sendText","peerId":"dev-b","text":"hi","msgId":"c1","createdAtMs":1000}"#,
    );
    assert_eq!(sent.get("outgoing").unwrap().as_array().unwrap().len(), 1);
    assert_eq!(
        sent.get("message").unwrap().get("msgId").unwrap().as_str(),
        Some("c1")
    );
    let ops = call(
        llcore_store_call,
        store,
        r#"{"method":"opsSince","peerId":"dev-b","seq":0}"#,
    );
    assert_eq!(ops.as_array().unwrap().len(), 1);

    // handleIncoming:对端 ACK seq=1 → 送达事件。
    // SyncAck(applied=1) 信封字节由 Rust proto 构造后 base64。
    let ack = llcore::proto::Envelope {
        id: "ack1".into(),
        payload: Some(llcore::proto::Payload::SyncAck(llcore::proto::SyncAck {
            envelope_ids: Vec::new(),
            applied_peer_seq: 1,
            present: 0,
            unknown: Vec::new(),
        })),
        present: 0,
        unknown: Vec::new(),
    };
    let req = format!(
        r#"{{"method":"handleIncoming","peerId":"dev-b","envelopeBase64":"{}"}}"#,
        llcore::util::base64_encode(&ack.encode())
    );
    let got = call(llcore_sync_call, sync, &req);
    let events = got.get("events").unwrap().as_array().unwrap();
    assert!(events
        .iter()
        .any(|e| { e.get("type").and_then(|t| t.as_str()) == Some("messageStateChanged") }));

    // 未知 peer 入向报错。
    let mut out_len = 0usize;
    let bad = r#"{"method":"handleIncoming","peerId":"dev-x","envelopeBase64":""}"#;
    let code = unsafe {
        llcore_sync_call(
            sync,
            bad.as_ptr(),
            bad.len(),
            ptr::null_mut(),
            0,
            &mut out_len,
        )
    };
    assert_eq!(code, -7);

    unsafe {
        llcore_sync_close(sync);
        llcore_store_close(store);
    }
}
