//! 模拟 C 调用方:只按 include/llcore.h 的声明经 extern "C" 调 ABI,
//! 不使用任何 Rust API,验证身份生成→签名→验签最小通路与错误码。

use std::os::raw::c_int;
use std::ptr;

// 与 llcore.h 一一对应的声明(改头文件时同步改这里)。
extern "C" {
    fn llcore_abi_version() -> u32;
    fn llcore_identity_generate(priv_out: *mut u8, pub_out: *mut u8) -> c_int;
    fn llcore_identity_public_key(priv32: *const u8, pub_out: *mut u8) -> c_int;
    fn llcore_identity_id(pub65: *const u8, out: *mut u8) -> c_int;
    fn llcore_identity_sign(
        priv32: *const u8,
        msg: *const u8,
        msg_len: usize,
        sig_out: *mut u8,
    ) -> c_int;
    fn llcore_identity_verify(
        pub65: *const u8,
        msg: *const u8,
        msg_len: usize,
        sig64: *const u8,
    ) -> c_int;
    fn llcore_cert_build(
        priv32: *const u8,
        device_id: *const u8,
        device_id_len: usize,
        serial: u64,
        not_before_unix: i64,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn llcore_cert_fingerprint(cert_der: *const u8, cert_der_len: usize, out64: *mut u8)
        -> c_int;
    fn llcore_sas_pin(a64: *const u8, b64: *const u8, out6: *mut u8) -> c_int;
    fn llcore_secure_encrypt(
        token: *const u8,
        token_len: usize,
        aad: *const u8,
        aad_len: usize,
        plaintext: *const u8,
        plaintext_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn llcore_secure_decrypt(
        token: *const u8,
        token_len: usize,
        aad: *const u8,
        aad_len: usize,
        packed: *const u8,
        packed_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn llcore_oob_encode(
        api_json: *const u8,
        api_json_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn llcore_oob_decode(
        encoded: *const u8,
        encoded_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn llcore_qr_split(
        payload: *const u8,
        payload_len: usize,
        chunk_size: u32,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn llcore_qr_reassemble(
        frames_json: *const u8,
        frames_json_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn llcore_identity_load_or_create(
        dir: *const u8,
        dir_len: usize,
        device_name: *const u8,
        device_name_len: usize,
        device_model: *const u8,
        device_model_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
}

// 锚点:测试只引用 extern 符号时链接器不会拉入 llcore rlib,
// 引用一个 Rust 路径的函数指针强制整包链入(调用仍全走上面的 extern 声明)。
#[used]
static LLCORE_LINK_ANCHOR: extern "C" fn() -> u32 = llcore::llcore_abi_version;

const OK: c_int = 0;
const INVALID_SIGNATURE: c_int = 1;
const ERR_ARG: c_int = -1;
const ERR_KEY: c_int = -4;
const ERR_BUFFER: c_int = -6;

struct Identity {
    priv_key: [u8; 32],
    pub_key: [u8; 65],
}

fn generate() -> Identity {
    let mut id = Identity {
        priv_key: [0u8; 32],
        pub_key: [0u8; 65],
    };
    let rc = unsafe {
        llcore_identity_generate(id.priv_key.as_mut_ptr(), id.pub_key.as_mut_ptr())
    };
    assert_eq!(rc, OK);
    id
}

#[test]
fn c_caller_identity_sign_verify_roundtrip() {
    assert_eq!(unsafe { llcore_abi_version() }, 5);

    let alice = generate();
    let bob = generate();
    assert_eq!(alice.pub_key[0], 0x04);
    assert_ne!(alice.priv_key, [0u8; 32]);
    assert_ne!(alice.pub_key, bob.pub_key);

    // 公钥可由私钥派生复现(恢复身份)。
    let mut derived = [0u8; 65];
    let rc = unsafe {
        llcore_identity_public_key(alice.priv_key.as_ptr(), derived.as_mut_ptr())
    };
    assert_eq!(rc, OK);
    assert_eq!(derived, alice.pub_key);

    // 身份 ID 稳定且随身份不同。
    let (mut id_a, mut id_a2, mut id_b) = ([0u8; 32], [0u8; 32], [0u8; 32]);
    assert_eq!(
        unsafe { llcore_identity_id(alice.pub_key.as_ptr(), id_a.as_mut_ptr()) },
        OK
    );
    assert_eq!(
        unsafe { llcore_identity_id(derived.as_ptr(), id_a2.as_mut_ptr()) },
        OK
    );
    assert_eq!(
        unsafe { llcore_identity_id(bob.pub_key.as_ptr(), id_b.as_mut_ptr()) },
        OK
    );
    assert_eq!(id_a, id_a2);
    assert_ne!(id_a, id_b);

    // 签名 → 本人公钥验过,他人公钥/篡改消息验不过。
    let msg = b"pair-confirm-v1|alice";
    let mut sig = [0u8; 64];
    let rc = unsafe {
        llcore_identity_sign(
            alice.priv_key.as_ptr(),
            msg.as_ptr(),
            msg.len(),
            sig.as_mut_ptr(),
        )
    };
    assert_eq!(rc, OK);
    assert_eq!(
        unsafe {
            llcore_identity_verify(alice.pub_key.as_ptr(), msg.as_ptr(), msg.len(), sig.as_ptr())
        },
        OK
    );
    assert_eq!(
        unsafe {
            llcore_identity_verify(bob.pub_key.as_ptr(), msg.as_ptr(), msg.len(), sig.as_ptr())
        },
        INVALID_SIGNATURE
    );
    let tampered = b"pair-confirm-v1|mallory";
    assert_eq!(
        unsafe {
            llcore_identity_verify(
                alice.pub_key.as_ptr(),
                tampered.as_ptr(),
                tampered.len(),
                sig.as_ptr(),
            )
        },
        INVALID_SIGNATURE
    );

    // RFC6979 确定性:同钥同消息签名逐字节一致;空消息可签可验。
    let mut sig2 = [0u8; 64];
    assert_eq!(
        unsafe {
            llcore_identity_sign(
                alice.priv_key.as_ptr(),
                msg.as_ptr(),
                msg.len(),
                sig2.as_mut_ptr(),
            )
        },
        OK
    );
    assert_eq!(sig, sig2);
    let mut sig_empty = [0u8; 64];
    assert_eq!(
        unsafe {
            llcore_identity_sign(alice.priv_key.as_ptr(), ptr::null(), 0, sig_empty.as_mut_ptr())
        },
        OK
    );
    assert_eq!(
        unsafe {
            llcore_identity_verify(alice.pub_key.as_ptr(), ptr::null(), 0, sig_empty.as_ptr())
        },
        OK
    );
}

#[test]
fn c_caller_error_codes() {
    let alice = generate();
    let msg = b"x";
    let mut sig = [0u8; 64];
    let mut buf65 = [0u8; 65];
    let mut buf32 = [0u8; 32];

    // 空指针 → ERR_ARG。
    assert_eq!(
        unsafe { llcore_identity_generate(ptr::null_mut(), buf65.as_mut_ptr()) },
        ERR_ARG
    );
    assert_eq!(
        unsafe { llcore_identity_public_key(ptr::null(), buf65.as_mut_ptr()) },
        ERR_ARG
    );
    assert_eq!(
        unsafe {
            llcore_identity_sign(ptr::null(), msg.as_ptr(), msg.len(), sig.as_mut_ptr())
        },
        ERR_ARG
    );
    assert_eq!(
        unsafe {
            llcore_identity_verify(alice.pub_key.as_ptr(), ptr::null(), 3, sig.as_ptr())
        },
        ERR_ARG
    );

    // 无效标量(0)/无效公钥点(全零)→ ERR_KEY。
    let zero_priv = [0u8; 32];
    assert_eq!(
        unsafe { llcore_identity_public_key(zero_priv.as_ptr(), buf65.as_mut_ptr()) },
        ERR_KEY
    );
    assert_eq!(
        unsafe {
            llcore_identity_sign(zero_priv.as_ptr(), msg.as_ptr(), msg.len(), sig.as_mut_ptr())
        },
        ERR_KEY
    );
    let zero_pub = [0u8; 65];
    assert_eq!(
        unsafe { llcore_identity_id(zero_pub.as_ptr(), buf32.as_mut_ptr()) },
        ERR_KEY
    );
    assert_eq!(
        unsafe {
            llcore_identity_verify(zero_pub.as_ptr(), msg.as_ptr(), msg.len(), sig.as_ptr())
        },
        ERR_KEY
    );
}


/// 变长输出探长:先 NULL 探长(ERR_BUFFER + 所需长度),再足量重试。
unsafe fn call_varlen<F>(mut f: F) -> Vec<u8>
where
    F: FnMut(*mut u8, usize, *mut usize) -> c_int,
{
    let mut needed = 0usize;
    let rc = f(ptr::null_mut(), 0, &mut needed);
    assert_eq!(rc, ERR_BUFFER);
    assert!(needed > 0);
    let mut buf = vec![0u8; needed];
    let mut out_len = 0usize;
    let rc = f(buf.as_mut_ptr(), buf.len(), &mut out_len);
    assert_eq!(rc, OK);
    buf.truncate(out_len);
    buf
}

#[test]
fn c_caller_stage2_paths() {
    let alice = generate();
    let device_id = b"00000000-0000-4000-8000-0000000000aa";

    // 证书构建(探长) + 指纹 + SAS。
    let cert = unsafe {
        call_varlen(|out, cap, len| {
            llcore_cert_build(
                alice.priv_key.as_ptr(),
                device_id.as_ptr(),
                device_id.len(),
                1735689600000,
                1735689600,
                out,
                cap,
                len,
            )
        })
    };
    assert_eq!(cert[0], 0x30);
    let mut fp = [0u8; 64];
    assert_eq!(
        unsafe { llcore_cert_fingerprint(cert.as_ptr(), cert.len(), fp.as_mut_ptr()) },
        OK
    );
    assert!(fp.iter().all(|c| c.is_ascii_hexdigit()));
    let mut pin = [0u8; 6];
    assert_eq!(
        unsafe { llcore_sas_pin(fp.as_ptr(), fp.as_ptr(), pin.as_mut_ptr()) },
        OK
    );
    assert!(pin.iter().all(|c| c.is_ascii_digit()));

    // SecureCodec 往返。
    let token = b"c-abi-token";
    let packed = unsafe {
        call_varlen(|out, cap, len| {
            llcore_secure_encrypt(
                token.as_ptr(),
                token.len(),
                ptr::null(),
                0,
                b"hello".as_ptr(),
                5,
                out,
                cap,
                len,
            )
        })
    };
    assert_eq!(packed.len(), 12 + 5 + 16);
    let plain = unsafe {
        call_varlen(|out, cap, len| {
            llcore_secure_decrypt(
                token.as_ptr(),
                token.len(),
                ptr::null(),
                0,
                packed.as_ptr(),
                packed.len(),
                out,
                cap,
                len,
            )
        })
    };
    assert_eq!(plain, b"hello");

    // OOB 编解码(JSON 进出)+ QR 分片重组。
    let api_json = format!(
        "{{\"type\":\"offer\",\"deviceId\":\"{}\",\"deviceName\":\"C\",\"platform\":\"linux\",\"fingerprint\":\"{}\",\"token\":\"tok\",\"createdAtMs\":1735689600000}}",
        String::from_utf8_lossy(device_id),
        String::from_utf8_lossy(&fp),
    );
    let encoded = unsafe {
        call_varlen(|out, cap, len| {
            llcore_oob_encode(api_json.as_ptr(), api_json.len(), out, cap, len)
        })
    };
    let encoded = String::from_utf8(encoded).unwrap();
    assert!(encoded.starts_with("LLB3."));
    let decoded = unsafe {
        call_varlen(|out, cap, len| {
            llcore_oob_decode(encoded.as_ptr(), encoded.len(), out, cap, len)
        })
    };
    let decoded = String::from_utf8(decoded).unwrap();
    assert!(decoded.contains("\"deviceId\""));
    assert!(decoded.contains("\"token\":\"tok\""));

    let frames = unsafe {
        call_varlen(|out, cap, len| {
            llcore_qr_split(encoded.as_ptr(), encoded.len(), 0, out, cap, len)
        })
    };
    let back = unsafe {
        call_varlen(|out, cap, len| {
            llcore_qr_reassemble(frames.as_ptr(), frames.len(), out, cap, len)
        })
    };
    assert_eq!(String::from_utf8(back).unwrap(), encoded);

    // 身份文件加载/创建(JSON 输出)。
    let dir = std::env::temp_dir().join(format!("llcore-cabi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let dir_text = dir.to_string_lossy().to_string();
    let identity_json = unsafe {
        call_varlen(|out, cap, len| {
            llcore_identity_load_or_create(
                dir_text.as_ptr(),
                dir_text.len(),
                b"C Device".as_ptr(),
                8,
                ptr::null(),
                0,
                out,
                cap,
                len,
            )
        })
    };
    let identity_json = String::from_utf8(identity_json).unwrap();
    assert!(identity_json.contains("\"fingerprint\""));
    assert!(dir.join("identity.crt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
