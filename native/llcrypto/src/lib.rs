//! llcrypto: LittleLaw 原生密码学核心。
//!
//! 只做粗粒度整块 buffer 进出的 C ABI,算法全部来自 RustCrypto
//! 审计过的 crate(sha2 / aes-gcm / pbkdf2 / hmac / p256 / getrandom),
//! 本 crate 不自研任何密码算法,只做参数校验与 FFI 边界。
//!
//! 错误码:0 成功;1 验签不通过(仅 verify);负数错误:
//! -1 参数无效(空指针/长度不对),-2 认证失败(GCM tag),
//! -3 IO 错误,-4 密钥/点无效。
//! 所有入口 catch_unwind,panic 不跨 FFI 边界。

use std::ffi::CStr;
use std::fs::File;
use std::io::Read;
use std::os::raw::{c_char, c_int};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

pub const LL_OK: c_int = 0;
pub const LL_INVALID_SIGNATURE: c_int = 1;
pub const LL_ERR_ARG: c_int = -1;
pub const LL_ERR_AUTH: c_int = -2;
pub const LL_ERR_IO: c_int = -3;
pub const LL_ERR_KEY: c_int = -4;

/// ABI 版本:Dart 侧据此判断绑定是否匹配,不匹配自动回退 Dart 实现。
#[no_mangle]
pub extern "C" fn ll_abi_version() -> u32 {
    1
}

fn guard<F: FnOnce() -> c_int>(f: F) -> c_int {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(_) => LL_ERR_ARG,
    }
}

/// # Safety
/// 调用方保证指针在长度范围内有效;len=0 时指针可为空。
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
/// 同上,out 须可写 len 字节。
unsafe fn out_bytes<'a>(ptr: *mut u8, len: usize) -> Option<&'a mut [u8]> {
    if len == 0 {
        return Some(&mut []);
    }
    if ptr.is_null() {
        return None;
    }
    Some(slice::from_raw_parts_mut(ptr, len))
}

/// SHA-256 整块哈希,out 32 字节。
///
/// # Safety
/// data/out 指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_sha256(data: *const u8, len: usize, out: *mut u8) -> c_int {
    guard(|| {
        let (Some(data), Some(out)) = (bytes(data, len), out_bytes(out, 32)) else {
            return LL_ERR_ARG;
        };
        out.copy_from_slice(&Sha256::digest(data));
        LL_OK
    })
}

/// SHA-256 文件流式哈希(64KiB 分块读,不整文件入内存),out 32 字节。
/// path 为 UTF-8 NUL 结尾字符串。
///
/// # Safety
/// path/out 指针须有效。
#[no_mangle]
pub unsafe extern "C" fn ll_sha256_file(path: *const c_char, out: *mut u8) -> c_int {
    guard(|| {
        if path.is_null() {
            return LL_ERR_ARG;
        }
        let Some(out) = out_bytes(out, 32) else {
            return LL_ERR_ARG;
        };
        let Ok(path) = CStr::from_ptr(path).to_str() else {
            return LL_ERR_ARG;
        };
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(_) => return LL_ERR_IO,
        };
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(_) => return LL_ERR_IO,
            }
        }
        out.copy_from_slice(&hasher.finalize());
        LL_OK
    })
}

/// AES-256-GCM 加密:out 须容纳 pt_len+16 字节(密文||tag)。
///
/// # Safety
/// 所有指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_aes256_gcm_encrypt(
    key: *const u8,
    nonce: *const u8,
    aad: *const u8,
    aad_len: usize,
    plaintext: *const u8,
    pt_len: usize,
    out: *mut u8,
) -> c_int {
    guard(|| {
        let (Some(key), Some(nonce), Some(aad), Some(pt), Some(out)) = (
            bytes(key, 32),
            bytes(nonce, 12),
            bytes(aad, aad_len),
            bytes(plaintext, pt_len),
            out_bytes(out, pt_len + 16),
        ) else {
            return LL_ERR_ARG;
        };
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(<[u8; 32]>::try_from(key).unwrap()));
        match cipher.encrypt(
            &Nonce::from(<[u8; 12]>::try_from(nonce).unwrap()),
            Payload { msg: pt, aad },
        ) {
            Ok(ct) => {
                out.copy_from_slice(&ct);
                LL_OK
            }
            Err(_) => LL_ERR_AUTH,
        }
    })
}

/// AES-256-GCM 解密:输入密文||tag,out 须容纳 ct_tag_len-16 字节。
/// tag 不符返回 LL_ERR_AUTH。
///
/// # Safety
/// 所有指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_aes256_gcm_decrypt(
    key: *const u8,
    nonce: *const u8,
    aad: *const u8,
    aad_len: usize,
    ct_tag: *const u8,
    ct_tag_len: usize,
    out: *mut u8,
) -> c_int {
    guard(|| {
        if ct_tag_len < 16 {
            return LL_ERR_AUTH;
        }
        let (Some(key), Some(nonce), Some(aad), Some(ct), Some(out)) = (
            bytes(key, 32),
            bytes(nonce, 12),
            bytes(aad, aad_len),
            bytes(ct_tag, ct_tag_len),
            out_bytes(out, ct_tag_len - 16),
        ) else {
            return LL_ERR_ARG;
        };
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(<[u8; 32]>::try_from(key).unwrap()));
        match cipher.decrypt(
            &Nonce::from(<[u8; 12]>::try_from(nonce).unwrap()),
            Payload { msg: ct, aad },
        ) {
            Ok(pt) => {
                out.copy_from_slice(&pt);
                LL_OK
            }
            Err(_) => LL_ERR_AUTH,
        }
    })
}

/// PBKDF2-HMAC-SHA256 派生,out_len 字节输出。
///
/// # Safety
/// 所有指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_pbkdf2_hmac_sha256(
    password: *const u8,
    pw_len: usize,
    salt: *const u8,
    salt_len: usize,
    iterations: u32,
    out: *mut u8,
    out_len: usize,
) -> c_int {
    guard(|| {
        if iterations == 0 {
            return LL_ERR_ARG;
        }
        let (Some(pw), Some(salt), Some(out)) = (
            bytes(password, pw_len),
            bytes(salt, salt_len),
            out_bytes(out, out_len),
        ) else {
            return LL_ERR_ARG;
        };
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(pw, salt, iterations, out);
        LL_OK
    })
}

fn secret_from_scalar(scalar: &[u8]) -> Option<SecretKey> {
    SecretKey::from_slice(scalar).ok()
}

fn public_from_sec1(pub65: &[u8]) -> Option<PublicKey> {
    PublicKey::from_sec1_bytes(pub65).ok()
}

/// P-256 ECDH:私钥标量 32B + 对方未压缩公钥点 65B → 共享秘密 32B
/// (与 pointycastle ECDHBasicAgreement 定长输出逐字节一致)。
///
/// # Safety
/// 所有指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_p256_ecdh(
    priv_scalar: *const u8,
    peer_pub65: *const u8,
    out: *mut u8,
) -> c_int {
    guard(|| {
        let (Some(priv_b), Some(pub_b), Some(out)) = (
            bytes(priv_scalar, 32),
            bytes(peer_pub65, 65),
            out_bytes(out, 32),
        ) else {
            return LL_ERR_ARG;
        };
        let (Some(secret), Some(peer)) =
            (secret_from_scalar(priv_b), public_from_sec1(pub_b))
        else {
            return LL_ERR_KEY;
        };
        let shared = p256::ecdh::diffie_hellman(
            secret.to_nonzero_scalar(),
            peer.as_affine(),
        );
        out.copy_from_slice(&shared.raw_secret_bytes());
        LL_OK
    })
}

/// ECDSA-P256 签名(SHA-256 内部哈希,RFC6979 确定性 k),out r||s 64B。
///
/// # Safety
/// 所有指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_p256_sign(
    priv_scalar: *const u8,
    msg: *const u8,
    msg_len: usize,
    out: *mut u8,
) -> c_int {
    guard(|| {
        let (Some(priv_b), Some(msg), Some(out)) = (
            bytes(priv_scalar, 32),
            bytes(msg, msg_len),
            out_bytes(out, 64),
        ) else {
            return LL_ERR_ARG;
        };
        let Ok(key) = SigningKey::from_slice(priv_b) else {
            return LL_ERR_KEY;
        };
        use p256::ecdsa::signature::Signer;
        let sig: Signature = key.sign(msg);
        out.copy_from_slice(&sig.to_bytes());
        LL_OK
    })
}

/// ECDSA-P256 对 32B 摘要直接签名(不二次哈希),out r||s 64B。
///
/// # Safety
/// 所有指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_p256_sign_digest(
    priv_scalar: *const u8,
    digest32: *const u8,
    out: *mut u8,
) -> c_int {
    guard(|| {
        let (Some(priv_b), Some(digest), Some(out)) = (
            bytes(priv_scalar, 32),
            bytes(digest32, 32),
            out_bytes(out, 64),
        ) else {
            return LL_ERR_ARG;
        };
        let Ok(key) = SigningKey::from_slice(priv_b) else {
            return LL_ERR_KEY;
        };
        use p256::ecdsa::signature::hazmat::PrehashSigner;
        match PrehashSigner::<Signature>::sign_prehash(&key, digest) {
            Ok(sig) => {
                out.copy_from_slice(&sig.to_bytes());
                LL_OK
            }
            Err(_) => LL_ERR_KEY,
        }
    })
}

/// ECDSA-P256 验签(SHA-256):0 有效,1 无效,负数参数/密钥错误。
///
/// # Safety
/// 所有指针须在各自长度内有效。
#[no_mangle]
pub unsafe extern "C" fn ll_p256_verify(
    pub65: *const u8,
    msg: *const u8,
    msg_len: usize,
    sig64: *const u8,
) -> c_int {
    guard(|| {
        let (Some(pub_b), Some(msg), Some(sig_b)) = (
            bytes(pub65, 65),
            bytes(msg, msg_len),
            bytes(sig64, 64),
        ) else {
            return LL_ERR_ARG;
        };
        let Ok(key) = VerifyingKey::from_sec1_bytes(pub_b) else {
            return LL_ERR_KEY;
        };
        let Ok(sig) = Signature::from_slice(sig_b) else {
            return LL_ERR_ARG;
        };
        use p256::ecdsa::signature::Verifier;
        if key.verify(msg, &sig).is_ok() {
            LL_OK
        } else {
            LL_INVALID_SIGNATURE
        }
    })
}

/// 安全随机字节(OS CSPRNG)。
///
/// # Safety
/// out 须可写 len 字节。
#[no_mangle]
pub unsafe extern "C" fn ll_random_bytes(out: *mut u8, len: usize) -> c_int {
    guard(|| {
        let Some(out) = out_bytes(out, len) else {
            return LL_ERR_ARG;
        };
        match getrandom::fill(out) {
            Ok(()) => LL_OK,
            Err(_) => LL_ERR_IO,
        }
    })
}

/// 安全 Rust API:供 workspace 内上层 crate(llcore)复用同一套
/// P-256/SHA-256 实现,避免各自再引一份密码学依赖。
/// 字节格式与 C ABI 一致:私钥标量 32B、未压缩公钥点 65B(0x04||X||Y)、
/// 签名 r||s 64B。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum P256Error {
    /// 私钥标量不在 [1, n-1] 或公钥点无效。
    InvalidKey,
    /// 签名字节格式无效(r/s 超出范围)。
    InvalidSignatureFormat,
}

/// SHA-256 整块哈希。
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// 生成 P-256 密钥对:(私钥标量 32B, 未压缩公钥点 65B)。
/// 随机源失败返回 None。私钥由调用方保管/清零。
pub fn p256_generate_keypair() -> Option<([u8; 32], [u8; 65])> {
    p256_generate_keypair_result().ok()
}

/// 同 [`p256_generate_keypair`],但随机源失败带 getrandom 明细,
/// 供上层把「随机源真失败」与文件 IO 失败区分上报。无弱随机
/// fallback:OS CSPRNG 不可用时如实报错,绝不降级时间/计数器种子。
pub fn p256_generate_keypair_result() -> Result<([u8; 32], [u8; 65]), String> {
    // 标量落在 [1, n-1] 的概率极高,循环只是兜底。
    loop {
        let mut scalar = [0u8; 32];
        random_bytes_result(&mut scalar)?;
        if let Ok(secret) = SecretKey::from_slice(&scalar) {
            let public: [u8; 65] = secret
                .public_key()
                .to_sec1_bytes()
                .as_ref()
                .try_into()
                .map_err(|_| "p256 public key encoding failed".to_string())?;
            return Ok((scalar, public));
        }
    }
}

/// 由私钥标量派生未压缩公钥点;标量无效返回 None。
pub fn p256_public_from_scalar(priv_scalar: &[u8; 32]) -> Option<[u8; 65]> {
    let secret = SecretKey::from_slice(priv_scalar).ok()?;
    secret
        .public_key()
        .to_sec1_bytes()
        .as_ref()
        .try_into()
        .ok()
}

/// 公钥点是否有效(在曲线上且格式正确)。
pub fn p256_is_valid_public(pub65: &[u8; 65]) -> bool {
    VerifyingKey::from_sec1_bytes(pub65).is_ok()
}

/// ECDSA-P256 签名(SHA-256 内部哈希,RFC6979),返回 r||s 64B。
pub fn p256_sign(priv_scalar: &[u8; 32], msg: &[u8]) -> Result<[u8; 64], P256Error> {
    let key = SigningKey::from_slice(priv_scalar).map_err(|_| P256Error::InvalidKey)?;
    use p256::ecdsa::signature::Signer;
    let sig: Signature = key.sign(msg);
    Ok(sig.to_bytes().into())
}

/// ECDSA-P256 验签:Ok(true) 有效,Ok(false) 签名不匹配。
pub fn p256_verify(
    pub65: &[u8; 65],
    msg: &[u8],
    sig64: &[u8; 64],
) -> Result<bool, P256Error> {
    let key = VerifyingKey::from_sec1_bytes(pub65).map_err(|_| P256Error::InvalidKey)?;
    let sig = Signature::from_slice(sig64).map_err(|_| P256Error::InvalidSignatureFormat)?;
    use p256::ecdsa::signature::Verifier;
    Ok(key.verify(msg, &sig).is_ok())
}

/// AES-256-GCM 加密,返回密文||tag(16B)。参数长度由类型保证。
pub fn aes256_gcm_encrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    cipher
        .encrypt(&Nonce::from(*nonce), Payload { msg: plaintext, aad })
        .expect("aes-gcm encrypt only fails on oversized input")
}

/// AES-256-GCM 解密(输入密文||tag);认证失败返回 None。
pub fn aes256_gcm_decrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ct_tag: &[u8],
) -> Option<Vec<u8>> {
    if ct_tag.len() < 16 {
        return None;
    }
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key));
    cipher
        .decrypt(&Nonce::from(*nonce), Payload { msg: ct_tag, aad })
        .ok()
}

/// PBKDF2-HMAC-SHA256 派生 32B。iterations 须 >0(调用方校验区间)。
pub fn pbkdf2_hmac_sha256_32(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, salt, iterations, &mut out);
    out
}

/// P-256 ECDH 共享秘密(x 坐标定长 32B);密钥/点无效返回 None。
pub fn p256_ecdh(priv_scalar: &[u8; 32], peer_pub65: &[u8; 65]) -> Option<[u8; 32]> {
    let secret = SecretKey::from_slice(priv_scalar).ok()?;
    let peer = PublicKey::from_sec1_bytes(peer_pub65).ok()?;
    let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), peer.as_affine());
    Some((*shared.raw_secret_bytes()).into())
}

/// ECDSA-P256 对 32B 摘要直接签名(RFC6979,无 low-S 规范化),r||s 64B。
/// 注意:与 Dart pointycastle signDigest 的 k 派生不同(见金标注释),
/// 两边签名互验通过但字节不保证一致;消息签名 p256_sign 则逐字节一致。
pub fn p256_sign_digest(
    priv_scalar: &[u8; 32],
    digest32: &[u8; 32],
) -> Result<[u8; 64], P256Error> {
    let key = SigningKey::from_slice(priv_scalar).map_err(|_| P256Error::InvalidKey)?;
    use p256::ecdsa::signature::hazmat::PrehashSigner;
    PrehashSigner::<Signature>::sign_prehash(&key, digest32)
        .map(|sig| sig.to_bytes().into())
        .map_err(|_| P256Error::InvalidKey)
}

/// ECDSA-P256 对 32B 摘要验签:Ok(true) 有效,Ok(false) 不匹配。
pub fn p256_verify_digest(
    pub65: &[u8; 65],
    digest32: &[u8; 32],
    sig64: &[u8; 64],
) -> Result<bool, P256Error> {
    let key = VerifyingKey::from_sec1_bytes(pub65).map_err(|_| P256Error::InvalidKey)?;
    let sig = Signature::from_slice(sig64).map_err(|_| P256Error::InvalidSignatureFormat)?;
    use p256::ecdsa::signature::hazmat::PrehashVerifier;
    Ok(PrehashVerifier::verify_prehash(&key, digest32, &sig).is_ok())
}

/// 安全随机字节(OS CSPRNG);失败返回 false。
pub fn random_bytes(out: &mut [u8]) -> bool {
    random_bytes_result(out).is_ok()
}

/// 安全随机字节(OS CSPRNG),失败带明细。
///
/// 后端:getrandom 0.3 在 Windows 10+ 走 bcryptprimitives 的
/// ProcessPrng(非旧 BCryptGenRandom),该后端恒返回 Ok——Windows
/// 上随机源实际不会以 -3 失败,-3 必为文件/网络 IO;其它平台
/// (getrandom syscall/getentropy 等)失败时此处给出 OS 错误码,
/// 上层据此与 IO 失败区分。无弱随机 fallback。
pub fn random_bytes_result(out: &mut [u8]) -> Result<(), String> {
    getrandom::fill(out).map_err(|e| format!("random source failed (getrandom): {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha256_known_vector() {
        // FIPS 180-4: SHA-256("abc")
        let mut out = [0u8; 32];
        let rc = unsafe { ll_sha256(b"abc".as_ptr(), 3, out.as_mut_ptr()) };
        assert_eq!(rc, LL_OK);
        assert_eq!(
            hex(&out),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn aes_gcm_roundtrip_and_tamper() {
        let key = [7u8; 32];
        let nonce = [3u8; 12];
        let aad = b"ctx";
        let pt = b"hello littlelaw";
        let mut ct = vec![0u8; pt.len() + 16];
        let rc = unsafe {
            ll_aes256_gcm_encrypt(
                key.as_ptr(),
                nonce.as_ptr(),
                aad.as_ptr(),
                aad.len(),
                pt.as_ptr(),
                pt.len(),
                ct.as_mut_ptr(),
            )
        };
        assert_eq!(rc, LL_OK);
        let mut back = vec![0u8; pt.len()];
        let rc = unsafe {
            ll_aes256_gcm_decrypt(
                key.as_ptr(),
                nonce.as_ptr(),
                aad.as_ptr(),
                aad.len(),
                ct.as_ptr(),
                ct.len(),
                back.as_mut_ptr(),
            )
        };
        assert_eq!(rc, LL_OK);
        assert_eq!(&back, pt);
        ct[0] ^= 1;
        let rc = unsafe {
            ll_aes256_gcm_decrypt(
                key.as_ptr(),
                nonce.as_ptr(),
                aad.as_ptr(),
                aad.len(),
                ct.as_ptr(),
                ct.len(),
                back.as_mut_ptr(),
            )
        };
        assert_eq!(rc, LL_ERR_AUTH);
    }

    #[test]
    fn pbkdf2_known_vector() {
        // RFC 7914: PBKDF2-HMAC-SHA256("password","salt",1,32)
        let mut out = [0u8; 32];
        let rc = unsafe {
            ll_pbkdf2_hmac_sha256(
                b"password".as_ptr(),
                8,
                b"salt".as_ptr(),
                4,
                1,
                out.as_mut_ptr(),
                32,
            )
        };
        assert_eq!(rc, LL_OK);
        assert_eq!(
            hex(&out),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
    }

    #[test]
    fn p256_ecdh_sign_verify() {
        // 固定标量:1 与 2。公钥点由 p256 生成后走 ABI 往返。
        let mut scalar_a = [0u8; 32];
        scalar_a[31] = 1;
        let mut scalar_b = [0u8; 32];
        scalar_b[31] = 2;
        let pub_a = SecretKey::from_slice(&scalar_a)
            .unwrap()
            .public_key()
            .to_sec1_bytes();
        let pub_b = SecretKey::from_slice(&scalar_b)
            .unwrap()
            .public_key()
            .to_sec1_bytes();
        assert_eq!(pub_a.len(), 65);
        let (mut shared_a, mut shared_b) = ([0u8; 32], [0u8; 32]);
        assert_eq!(
            unsafe { ll_p256_ecdh(scalar_a.as_ptr(), pub_b.as_ptr(), shared_a.as_mut_ptr()) },
            LL_OK
        );
        assert_eq!(
            unsafe { ll_p256_ecdh(scalar_b.as_ptr(), pub_a.as_ptr(), shared_b.as_mut_ptr()) },
            LL_OK
        );
        assert_eq!(shared_a, shared_b);
        // 标量 1 的共享秘密 = 2*G 的 x 坐标(已知值)。
        assert_eq!(
            hex(&shared_a),
            "7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978"
        );

        let msg = b"pair-confirm-v1|test";
        let mut sig = [0u8; 64];
        assert_eq!(
            unsafe { ll_p256_sign(scalar_a.as_ptr(), msg.as_ptr(), msg.len(), sig.as_mut_ptr()) },
            LL_OK
        );
        assert_eq!(
            unsafe { ll_p256_verify(pub_a.as_ptr(), msg.as_ptr(), msg.len(), sig.as_ptr()) },
            LL_OK
        );
        assert_eq!(
            unsafe { ll_p256_verify(pub_b.as_ptr(), msg.as_ptr(), msg.len(), sig.as_ptr()) },
            LL_INVALID_SIGNATURE
        );
        // 摘要签名往返:用 verify 的 prehash 等价路径在 Rust 侧核对。
        let digest = Sha256::digest(msg);
        let mut sig2 = [0u8; 64];
        assert_eq!(
            unsafe { ll_p256_sign_digest(scalar_a.as_ptr(), digest.as_ptr(), sig2.as_mut_ptr()) },
            LL_OK
        );
        // RFC6979 确定性:同摘要签名应与消息签名一致。
        assert_eq!(sig, sig2);
    }

    #[test]
    fn random_and_arg_errors() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        assert_eq!(unsafe { ll_random_bytes(a.as_mut_ptr(), 32) }, LL_OK);
        assert_eq!(unsafe { ll_random_bytes(b.as_mut_ptr(), 32) }, LL_OK);
        assert_ne!(a, b);
        assert_eq!(unsafe { ll_sha256(std::ptr::null(), 3, a.as_mut_ptr()) }, LL_ERR_ARG);
        assert_eq!(ll_abi_version(), 1);
    }

    #[test]
    fn safe_api_keypair_sign_verify() {
        let (priv_a, pub_a) = p256_generate_keypair().unwrap();
        let (_priv_b, pub_b) = p256_generate_keypair().unwrap();
        assert_ne!(pub_a, pub_b);
        assert_eq!(pub_a[0], 0x04);
        assert_eq!(p256_public_from_scalar(&priv_a), Some(pub_a));
        assert!(p256_is_valid_public(&pub_a));
        assert!(!p256_is_valid_public(&[0u8; 65]));
        assert_eq!(p256_public_from_scalar(&[0u8; 32]), None);

        let msg = b"identity-v1|hello";
        let sig = p256_sign(&priv_a, msg).unwrap();
        assert_eq!(p256_verify(&pub_a, msg, &sig), Ok(true));
        assert_eq!(p256_verify(&pub_b, msg, &sig), Ok(false));
        assert_eq!(p256_verify(&pub_a, b"tampered", &sig), Ok(false));
        assert_eq!(
            p256_sign(&[0u8; 32], msg),
            Err(P256Error::InvalidKey)
        );
        assert_eq!(
            p256_verify(&[0u8; 65], msg, &sig),
            Err(P256Error::InvalidKey)
        );
        assert_eq!(hex(&sha256(b"abc")), hex(&Sha256::digest(b"abc")));
    }
}
