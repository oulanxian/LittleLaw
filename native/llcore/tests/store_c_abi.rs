//! 阶段 3 store C ABI 测试:句柄生命周期 + JSON 分发往返。

use std::ffi::c_void;

use llcore::store_ffi::{
    llcore_store_call, llcore_store_checkpoint, llcore_store_close,
    llcore_store_local_epoch, llcore_store_open, llcore_store_set_self_id,
};

fn call(handle: *mut c_void, request: &str) -> (i32, String) {
    let mut out_len = 0usize;
    let code = unsafe {
        llcore_store_call(
            handle,
            request.as_ptr(),
            request.len(),
            std::ptr::null_mut(),
            0,
            &mut out_len,
        )
    };
    if code != -6 {
        return (code, String::new());
    }
    let mut buf = vec![0u8; out_len];
    let mut len2 = 0usize;
    let code = unsafe {
        llcore_store_call(
            handle,
            request.as_ptr(),
            request.len(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut len2,
        )
    };
    (code, String::from_utf8(buf[..len2].to_vec()).unwrap())
}

#[test]
fn store_c_abi_roundtrip() {
    let mut handle: *mut c_void = std::ptr::null_mut();
    let path = ":memory:";
    let code = unsafe {
        llcore_store_open(path.as_ptr(), path.len(), &mut handle)
    };
    assert_eq!(code, 0);
    assert!(!handle.is_null());
    assert_eq!(unsafe { llcore_store_checkpoint(handle) }, 0);
    assert_eq!(
        unsafe { llcore_store_set_self_id(handle, b"self".as_ptr(), 4) },
        0
    );
    let mut epoch = 0i64;
    assert_eq!(unsafe { llcore_store_local_epoch(handle, &mut epoch) }, 0);
    assert!(epoch > 0);

    let (code, _) = call(
        handle,
        r#"{"method":"upsertPeer","peer":{"deviceId":"p1","deviceName":"P1","platform":"ios","certFingerprint":"aa","token":"t","pairedAtMs":1000}}"#,
    );
    assert_eq!(code, 0);
    let (code, out) = call(handle, r#"{"method":"getPeer","deviceId":"p1"}"#);
    assert_eq!(code, 0);
    assert!(out.contains(r#""deviceName":"P1""#), "{out}");
    assert!(out.contains(r#""certDerBase64":"""#), "{out}");
    let (code, out) = call(handle, r#"{"method":"getPeer","deviceId":"nope"}"#);
    assert_eq!((code, out.as_str()), (0, "null"));

    let (code, out) = call(
        handle,
        r#"{"method":"insertMessage","message":{"msgId":"m1","convId":"p1:self","senderId":"p1","lamport":1,"createdAtMs":100,"kind":0,"text":"hi"}}"#,
    );
    assert_eq!((code, out.as_str()), (0, "true"));
    let (code, out) = call(
        handle,
        r#"{"method":"listMessages","convId":"p1:self"}"#,
    );
    assert_eq!(code, 0);
    assert!(out.contains(r#""text":"hi""#), "{out}");

    // appendOp 序号 + payload base64 往返;未知 peer -> ERR_STORE(-7)。
    let (code, out) = call(
        handle,
        r#"{"method":"appendOp","peerId":"p1","type":"msg","payloadBase64":"AQID"}"#,
    );
    assert_eq!((code, out.as_str()), (0, "1"));
    let (code, out) = call(handle, r#"{"method":"opsSince","peerId":"p1","seq":0}"#);
    assert_eq!(code, 0);
    assert!(out.contains(r#""payloadBase64":"AQID""#), "{out}");
    let (code, _) = call(
        handle,
        r#"{"method":"appendOp","peerId":"ghost","type":"msg","payloadBase64":""}"#,
    );
    assert_eq!(code, -7);
    // 未知方法 / 坏 JSON。
    let (code, _) = call(handle, r#"{"method":"nope"}"#);
    assert_eq!(code, -1);
    let (code, _) = call(handle, "{bad");
    assert_eq!(code, -5);

    unsafe { llcore_store_close(handle) };
    unsafe { llcore_store_close(std::ptr::null_mut()) };
}
