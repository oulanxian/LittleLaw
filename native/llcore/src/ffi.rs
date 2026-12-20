//! C ABI 增补(阶段 2):身份文件/证书、SecureCodec、FileVault、
//! LLBK 备份、OOB 编解码、Base45、QR 分片、令牌轮换。
//!
//! 约定与 llcore.h 一致:整块 buffer 进出、调用方分配输出缓冲、
//! 无堆所有权跨边界;变长输出走 (out, out_cap, out_len) 三元组,
//! 缓冲不足返回 LLCORE_ERR_BUFFER 并在 *out_len 回写所需长度
//! (可先以 out=NULL,out_cap=0 探长);文本输出不带 NUL 终止符,
//! 长度以 *out_len 为准。字符串入参为 UTF-8 指针+长度。

use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::slice;

use crate::crypto::{rotate_session_token, BackupCodec, FileVault, SecureCodec};
use crate::error::{Error, Result, LLCORE_ERR_ARG, LLCORE_ERR_BUFFER, LLCORE_OK};
use crate::identity::{self, Identity};
use crate::json::{self, Value};
use crate::oob::{self, LanOobPayload, OobBlob, QrReassembler};

fn guard<F: FnOnce() -> c_int>(f: F) -> c_int {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(_) => LLCORE_ERR_ARG,
    }
}

/// # Safety
/// ptr 须可读 len 字节;len=0 时可为空。
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() {
        return None;
    }
    Some(slice::from_raw_parts(ptr, len))
}

/// # Safety
/// 同上,且内容须为 UTF-8。
unsafe fn text<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    std::str::from_utf8(bytes(ptr, len)?).ok()
}

/// # Safety
/// ptr 须可读 N 字节。
unsafe fn fixed<const N: usize>(ptr: *const u8) -> Option<[u8; N]> {
    bytes(ptr, N)?.try_into().ok()
}

/// 把变长结果写入调用方缓冲;不足时回写所需长度并返回 ERR_BUFFER。
///
/// # Safety
/// out 须可写 out_cap 字节(out_cap=0 时可为空),out_len 须可写。
unsafe fn write_out(
    result: Result<Vec<u8>>,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    if out_len.is_null() {
        return LLCORE_ERR_ARG;
    }
    match result {
        Ok(data) => {
            *out_len = data.len();
            if out_cap < data.len() {
                return LLCORE_ERR_BUFFER;
            }
            if !data.is_empty() {
                if out.is_null() {
                    return LLCORE_ERR_ARG;
                }
                slice::from_raw_parts_mut(out, data.len()).copy_from_slice(&data);
            }
            LLCORE_OK
        }
        Err(e) => e.code(),
    }
}

macro_rules! arg {
    ($e:expr) => {
        match $e {
            Some(v) => v,
            None => return LLCORE_ERR_ARG,
        }
    };
}

// ------------------------------------------------------------ 证书/私钥

/// 构建自签证书 DER(device_id 为 CN;serial/not_before 由调用方给,
/// 生产路径取当前毫秒/秒)。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_cert_build(
    priv32: *const u8,
    device_id: *const u8,
    device_id_len: usize,
    serial: u64,
    not_before_unix: i64,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let priv32 = arg!(fixed::<32>(priv32));
        let device_id = arg!(text(device_id, device_id_len));
        write_out(
            identity::build_cert_der(&priv32, device_id, serial, not_before_unix),
            out,
            out_cap,
            out_len,
        )
    })
}

/// 证书 DER → PEM(CRLF 行间形态)。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_cert_pem_encode(
    cert_der: *const u8,
    cert_der_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let der = arg!(bytes(cert_der, cert_der_len));
        write_out(
            Ok(identity::cert_pem_encode(der).into_bytes()),
            out,
            out_cap,
            out_len,
        )
    })
}

/// 证书 PEM → DER。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_cert_pem_decode(
    cert_pem: *const u8,
    cert_pem_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let pem = arg!(text(cert_pem, cert_pem_len));
        write_out(identity::der_of_cert_pem(pem), out, out_cap, out_len)
    })
}

/// 证书指纹 hex 写 out64(64 字符,无 NUL)。
///
/// # Safety
/// 指针须在各自长度内有效,out 可写 64B。
#[no_mangle]
pub unsafe extern "C" fn llcore_cert_fingerprint(
    cert_der: *const u8,
    cert_der_len: usize,
    out64: *mut u8,
) -> c_int {
    guard(|| {
        let der = arg!(bytes(cert_der, cert_der_len));
        if out64.is_null() {
            return LLCORE_ERR_ARG;
        }
        let fp = identity::fingerprint_of_cert_der(der);
        slice::from_raw_parts_mut(out64, 64).copy_from_slice(fp.as_bytes());
        LLCORE_OK
    })
}

/// 证书公钥点 65B 写 pub_out。
///
/// # Safety
/// 指针须在各自长度内有效,pub_out 可写 65B。
#[no_mangle]
pub unsafe extern "C" fn llcore_cert_public_key(
    cert_der: *const u8,
    cert_der_len: usize,
    pub_out: *mut u8,
) -> c_int {
    guard(|| {
        let der = arg!(bytes(cert_der, cert_der_len));
        if pub_out.is_null() {
            return LLCORE_ERR_ARG;
        }
        match identity::public_point65_of_cert_der(der) {
            Ok(pub65) => {
                slice::from_raw_parts_mut(pub_out, 65).copy_from_slice(&pub65);
                LLCORE_OK
            }
            Err(e) => e.code(),
        }
    })
}

/// 证书 subject CN(deviceId)。变长输出三元组;无 CN 返回 ERR_FORMAT。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_cert_device_id(
    cert_der: *const u8,
    cert_der_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let der = arg!(bytes(cert_der, cert_der_len));
        let result = identity::parse_cert_der(der).and_then(|info| {
            info.subject_cn
                .map(|cn| cn.into_bytes())
                .ok_or(Error::Format("cert has no subject CN"))
        });
        write_out(result, out, out_cap, out_len)
    })
}

/// SAS 6 位数字写 out6(无 NUL);入参为两个 64 字符指纹 hex。
///
/// # Safety
/// 指针须在各自长度内有效,out6 可写 6B。
#[no_mangle]
pub unsafe extern "C" fn llcore_sas_pin(
    fingerprint_a64: *const u8,
    fingerprint_b64: *const u8,
    out6: *mut u8,
) -> c_int {
    guard(|| {
        let a = arg!(text(fingerprint_a64, 64));
        let b = arg!(text(fingerprint_b64, 64));
        if out6.is_null() {
            return LLCORE_ERR_ARG;
        }
        let pin = identity::compute_sas_pin(a, b);
        slice::from_raw_parts_mut(out6, 6).copy_from_slice(pin.as_bytes());
        LLCORE_OK
    })
}

/// 私钥标量 → SEC1 PEM。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_key_pem_encode(
    priv32: *const u8,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let priv32 = arg!(fixed::<32>(priv32));
        write_out(
            identity::key_pem_encode(&priv32).map(|s| s.into_bytes()),
            out,
            out_cap,
            out_len,
        )
    })
}

/// 私钥 PEM(SEC1/PKCS#8)→ 标量 32B 写 priv_out。
///
/// # Safety
/// 指针须在各自长度内有效,priv_out 可写 32B。
#[no_mangle]
pub unsafe extern "C" fn llcore_key_pem_parse(
    key_pem: *const u8,
    key_pem_len: usize,
    priv_out: *mut u8,
) -> c_int {
    guard(|| {
        let pem = arg!(text(key_pem, key_pem_len));
        if priv_out.is_null() {
            return LLCORE_ERR_ARG;
        }
        match identity::key_pem_parse(pem) {
            Ok(scalar) => {
                slice::from_raw_parts_mut(priv_out, 32).copy_from_slice(&scalar);
                LLCORE_OK
            }
            Err(e) => e.code(),
        }
    })
}

// ------------------------------------------------------------ 身份文件

/// 加载或创建身份三文件(dir 下 identity.crt/.key/.json)。
/// name/model 长度为 0 表示缺省。输出 JSON:
/// {deviceId,deviceName,deviceModel,certPem,keyPem,fingerprint}。
/// 变长输出三元组(探长调用也会真实执行加载/创建,幂等)。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_identity_load_or_create(
    dir: *const u8,
    dir_len: usize,
    device_name: *const u8,
    device_name_len: usize,
    device_model: *const u8,
    device_model_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let dir = arg!(text(dir, dir_len));
        let name = arg!(text(device_name, device_name_len));
        let model = arg!(text(device_model, device_model_len));
        let result = Identity::load_or_create(
            Path::new(dir),
            if name.is_empty() { None } else { Some(name) },
            if model.is_empty() { None } else { Some(model) },
        )
        .map(|id| {
            Value::Object(vec![
                ("deviceId".into(), Value::str(id.device_id)),
                ("deviceName".into(), Value::str(id.device_name)),
                ("deviceModel".into(), Value::str(id.device_model)),
                ("certPem".into(), Value::str(id.cert_pem)),
                ("keyPem".into(), Value::str(id.key_pem)),
                ("fingerprint".into(), Value::str(id.fingerprint)),
            ])
            .to_json()
            .into_bytes()
        });
        write_out(result, out, out_cap, out_len)
    })
}

/// 持久化改名(只改 identity.json 的 deviceName)。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_identity_rename(
    dir: *const u8,
    dir_len: usize,
    new_name: *const u8,
    new_name_len: usize,
) -> c_int {
    guard(|| {
        let dir = arg!(text(dir, dir_len));
        let name = arg!(text(new_name, new_name_len));
        match identity::rename_in_dir(Path::new(dir), name) {
            Ok(()) => LLCORE_OK,
            Err(e) => e.code(),
        }
    })
}

// ------------------------------------------------------------ ECDH/轮换

/// ECDH 共享秘密 32B 写 out。
///
/// # Safety
/// 指针须在各自长度内有效,out 可写 32B。
#[no_mangle]
pub unsafe extern "C" fn llcore_ecdh(
    priv32: *const u8,
    peer_pub65: *const u8,
    out32: *mut u8,
) -> c_int {
    guard(|| {
        let priv32 = arg!(fixed::<32>(priv32));
        let peer = arg!(fixed::<65>(peer_pub65));
        if out32.is_null() {
            return LLCORE_ERR_ARG;
        }
        match llcrypto::p256_ecdh(&priv32, &peer) {
            Some(shared) => {
                slice::from_raw_parts_mut(out32, 32).copy_from_slice(&shared);
                LLCORE_OK
            }
            None => Error::Key.code(),
        }
    })
}

/// 对 32B 摘要直接签名,sig_out 写 r||s 64B。
///
/// # Safety
/// 指针须在各自长度内有效,sig_out 可写 64B。
#[no_mangle]
pub unsafe extern "C" fn llcore_sign_digest(
    priv32: *const u8,
    digest32: *const u8,
    sig_out: *mut u8,
) -> c_int {
    guard(|| {
        let priv32 = arg!(fixed::<32>(priv32));
        let digest = arg!(fixed::<32>(digest32));
        if sig_out.is_null() {
            return LLCORE_ERR_ARG;
        }
        match llcrypto::p256_sign_digest(&priv32, &digest) {
            Ok(sig) => {
                slice::from_raw_parts_mut(sig_out, 64).copy_from_slice(&sig);
                LLCORE_OK
            }
            Err(_) => Error::Key.code(),
        }
    })
}

/// 令牌轮换结果 hex 写 out64(64 字符,无 NUL)。
///
/// # Safety
/// 指针须在各自长度内有效,out64 可写 64B。
#[no_mangle]
pub unsafe extern "C" fn llcore_token_rotate(
    priv32: *const u8,
    peer_cert_der: *const u8,
    peer_cert_der_len: usize,
    offer_token: *const u8,
    offer_token_len: usize,
    out64: *mut u8,
) -> c_int {
    guard(|| {
        let priv32 = arg!(fixed::<32>(priv32));
        let cert = arg!(bytes(peer_cert_der, peer_cert_der_len));
        let offer = arg!(text(offer_token, offer_token_len));
        if out64.is_null() {
            return LLCORE_ERR_ARG;
        }
        match rotate_session_token(&priv32, cert, offer) {
            Ok(rotated) => {
                slice::from_raw_parts_mut(out64, 64).copy_from_slice(rotated.as_bytes());
                LLCORE_OK
            }
            Err(e) => e.code(),
        }
    })
}

// ------------------------------------------------------------ SecureCodec

/// SecureCodec 加密:输出 nonce12||ct||tag16。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效(len=0 可为空)。
#[no_mangle]
pub unsafe extern "C" fn llcore_secure_encrypt(
    token: *const u8,
    token_len: usize,
    aad: *const u8,
    aad_len: usize,
    plaintext: *const u8,
    plaintext_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let token = arg!(text(token, token_len));
        let aad = arg!(bytes(aad, aad_len));
        let pt = arg!(bytes(plaintext, plaintext_len));
        write_out(
            SecureCodec::new(token).encrypt(pt, aad),
            out,
            out_cap,
            out_len,
        )
    })
}

/// SecureCodec 解密;认证失败返回 LLCORE_ERR_AUTH。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效(len=0 可为空)。
#[no_mangle]
pub unsafe extern "C" fn llcore_secure_decrypt(
    token: *const u8,
    token_len: usize,
    aad: *const u8,
    aad_len: usize,
    packed: *const u8,
    packed_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let token = arg!(text(token, token_len));
        let aad = arg!(bytes(aad, aad_len));
        let packed = arg!(bytes(packed, packed_len));
        write_out(
            SecureCodec::new(token).decrypt(packed, aad),
            out,
            out_cap,
            out_len,
        )
    })
}

// ------------------------------------------------------------ FileVault

/// 打开/创建 dir/vault.key,主密钥 32B 写 key_out。
///
/// # Safety
/// 指针须在各自长度内有效,key_out 可写 32B。
#[no_mangle]
pub unsafe extern "C" fn llcore_vault_key_open(
    dir: *const u8,
    dir_len: usize,
    key_out: *mut u8,
) -> c_int {
    guard(|| {
        let dir = arg!(text(dir, dir_len));
        if key_out.is_null() {
            return LLCORE_ERR_ARG;
        }
        // 经 FileVault::open 落盘后回读密钥字节(裸 32B 文件)。
        let path = Path::new(dir);
        match FileVault::open(path).and_then(|_| {
            std::fs::read(path.join("vault.key")).map_err(Error::from)
        }) {
            Ok(key) if key.len() == 32 => {
                slice::from_raw_parts_mut(key_out, 32).copy_from_slice(&key);
                LLCORE_OK
            }
            Ok(_) => Error::Format("vault.key corrupted").code(),
            Err(e) => e.code(),
        }
    })
}

/// 内存版 vault 加密(v2)。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_vault_encrypt(
    key32: *const u8,
    plaintext: *const u8,
    plaintext_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let key = arg!(fixed::<32>(key32));
        let pt = arg!(bytes(plaintext, plaintext_len));
        write_out(
            FileVault::from_key(key).encrypt_bytes(pt),
            out,
            out_cap,
            out_len,
        )
    })
}

/// 内存版 vault 解密(兼容 v1/v2)。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_vault_decrypt(
    key32: *const u8,
    packed: *const u8,
    packed_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let key = arg!(fixed::<32>(key32));
        let packed = arg!(bytes(packed, packed_len));
        write_out(
            FileVault::from_key(key).decrypt_bytes(packed),
            out,
            out_cap,
            out_len,
        )
    })
}

/// 文件版 vault 加密(流式分块,原子落盘)。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_vault_encrypt_file(
    key32: *const u8,
    plain_path: *const u8,
    plain_path_len: usize,
    out_path: *const u8,
    out_path_len: usize,
) -> c_int {
    guard(|| {
        let key = arg!(fixed::<32>(key32));
        let plain = arg!(text(plain_path, plain_path_len));
        let out = arg!(text(out_path, out_path_len));
        match FileVault::from_key(key).encrypt_file(Path::new(plain), Path::new(out)) {
            Ok(()) => LLCORE_OK,
            Err(e) => e.code(),
        }
    })
}

/// 文件版 vault 解密(兼容 v1/v2,校验通过才落目标文件)。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_vault_decrypt_file(
    key32: *const u8,
    enc_path: *const u8,
    enc_path_len: usize,
    out_path: *const u8,
    out_path_len: usize,
) -> c_int {
    guard(|| {
        let key = arg!(fixed::<32>(key32));
        let enc = arg!(text(enc_path, enc_path_len));
        let out = arg!(text(out_path, out_path_len));
        match FileVault::from_key(key).decrypt_file(Path::new(enc), Path::new(out)) {
            Ok(()) => LLCORE_OK,
            Err(e) => e.code(),
        }
    })
}

// ------------------------------------------------------------ 备份

/// LLBK v2 备份加密(600000 轮)。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_backup_encrypt(
    passphrase: *const u8,
    passphrase_len: usize,
    plaintext: *const u8,
    plaintext_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let pass = arg!(text(passphrase, passphrase_len));
        let pt = arg!(bytes(plaintext, plaintext_len));
        write_out(BackupCodec::encrypt(pt, pass), out, out_cap, out_len)
    })
}

/// LLBK 备份解密(兼容 v1/v2);口令错误返回 LLCORE_ERR_AUTH。
/// 变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_backup_decrypt(
    passphrase: *const u8,
    passphrase_len: usize,
    packed: *const u8,
    packed_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let pass = arg!(text(passphrase, passphrase_len));
        let packed = arg!(bytes(packed, packed_len));
        write_out(BackupCodec::decrypt(packed, pass), out, out_cap, out_len)
    })
}

// ------------------------------------------------------------ OOB

/// OOB 结构化 JSON → LLB3. 文本。变长输出三元组。
/// JSON 字段见 llcore.h(llcore_oob_encode)。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_oob_encode(
    api_json: *const u8,
    api_json_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let text_in = arg!(text(api_json, api_json_len));
        let result = json::parse(text_in)
            .and_then(|v| OobBlob::from_api_json(&v))
            .and_then(|blob| blob.encode())
            .map(|s| s.into_bytes());
        write_out(result, out, out_cap, out_len)
    })
}

/// LLB1/2/3 文本 → OOB 结构化 JSON。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_oob_decode(
    encoded: *const u8,
    encoded_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let text_in = arg!(text(encoded, encoded_len));
        let result = OobBlob::decode(text_in).map(|b| b.to_api_json().to_json().into_bytes());
        write_out(result, out, out_cap, out_len)
    })
}

/// LAN 结构化 JSON → LLT1. 文本。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_lan_oob_encode(
    api_json: *const u8,
    api_json_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let text_in = arg!(text(api_json, api_json_len));
        let result = json::parse(text_in)
            .and_then(|v| LanOobPayload::from_api_json(&v))
            .map(|p| p.encode().into_bytes());
        write_out(result, out, out_cap, out_len)
    })
}

/// LLT1. 文本 → LAN 结构化 JSON。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_lan_oob_decode(
    encoded: *const u8,
    encoded_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let text_in = arg!(text(encoded, encoded_len));
        let result =
            LanOobPayload::decode(text_in).map(|p| p.to_api_json().to_json().into_bytes());
        write_out(result, out, out_cap, out_len)
    })
}

/// Base45 编码(RFC 9285)。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_base45_encode(
    data: *const u8,
    data_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let data = arg!(bytes(data, data_len));
        write_out(Ok(oob::base45_encode(data).into_bytes()), out, out_cap, out_len)
    })
}

/// Base45 解码。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_base45_decode(
    encoded: *const u8,
    encoded_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let text_in = arg!(text(encoded, encoded_len));
        write_out(oob::base45_decode(text_in), out, out_cap, out_len)
    })
}

/// QR 分片:输出 JSON 字符串数组(LLQ3 帧,chunk_size=0 取默认 200)。
/// 变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_qr_split(
    payload: *const u8,
    payload_len: usize,
    chunk_size: u32,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let payload = arg!(text(payload, payload_len));
        let chunk = if chunk_size == 0 {
            oob::QR_DEFAULT_CHUNK_SIZE
        } else {
            chunk_size as usize
        };
        let result = oob::qr_split(payload, chunk, None).map(|frames| {
            Value::Array(frames.into_iter().map(Value::str).collect())
                .to_json()
                .into_bytes()
        });
        write_out(result, out, out_cap, out_len)
    })
}

/// 解析单帧:输出 JSON {total,seq,payload,batch,digest};
/// 非分片帧返回 LLCORE_ERR_FORMAT。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_qr_parse_frame(
    frame: *const u8,
    frame_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let frame = arg!(text(frame, frame_len));
        let result = oob::qr_parse_frame(frame)
            .map(|f| {
                Value::Object(vec![
                    ("total".into(), Value::int(f.total as i64)),
                    ("seq".into(), Value::int(f.seq as i64)),
                    ("payload".into(), Value::str(f.payload)),
                    (
                        "batch".into(),
                        f.batch.map(Value::str).unwrap_or(Value::Null),
                    ),
                    (
                        "digest".into(),
                        f.digest.map(Value::str).unwrap_or(Value::Null),
                    ),
                ])
                .to_json()
                .into_bytes()
            })
            .ok_or(Error::Format("not a QR chunk frame"));
        write_out(result, out, out_cap, out_len)
    })
}

/// 批量重组:入参 JSON 字符串数组(任意顺序帧),输出原载荷;
/// 不齐套/终检失败返回 LLCORE_ERR_FORMAT。变长输出三元组。
///
/// # Safety
/// 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn llcore_qr_reassemble(
    frames_json: *const u8,
    frames_json_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> c_int {
    guard(|| {
        let text_in = arg!(text(frames_json, frames_json_len));
        let result = json::parse(text_in).and_then(|v| {
            let frames = v
                .as_array()
                .ok_or(Error::Arg("frames must be a JSON array"))?;
            let mut reassembler = QrReassembler::new();
            for frame in frames {
                if let Some(f) = frame.as_str() {
                    reassembler.add(f);
                }
            }
            reassembler
                .payload()
                .map(|p| p.into_bytes())
                .ok_or(Error::Format("QR frames incomplete or digest mismatch"))
        });
        write_out(result, out, out_cap, out_len)
    })
}
