//! llcore: LittleLaw Rust 内核主 crate。
//!
//! 定位:协议/状态机等上层逻辑逐步迁入的内核,经 C ABI(llcore_*)
//! 暴露给 Dart FFI 与各平台壳;密码学原语全部复用 llcrypto
//! (P-256 / SHA-256),本 crate 不自研算法、不重复引密码学依赖。
//!
//! 阶段 1 骨架:生成身份密钥对 → 签名 → 验签、公钥派生、身份 ID。
//! 阶段 2:身份文件/证书(identity)、SecureCodec/FileVault/LLBK/
//! 令牌轮换(crypto)、OOB LLB/LLT/Base45/QR(oob),与 Dart 现版
//! 逐字节兼容,金标向量见 tests/golden/vectors.json。
//! 阶段 3:SQLite store 层(store,rusqlite bundled),与 Dart Store
//! 同库互读,样本库见 tests/golden/store_sample.db。
//! 阶段 4:sync 同步引擎(sync,sans-IO)+ 手写 protobuf 编解码
//! (proto,与 Dart 生成代码逐字节兼容),金标见
//! tests/golden/sync_vectors.json。
//! 阶段 5:discovery/pairing/transfer/rendezvous sans-IO 状态机 +
//! 门面引擎句柄(facade_ffi,聚合六模块的 JSON 前缀分发)。
//! 阶段 6:transport gRPC-over-TLS 真实传输层 + 门面 FFI/远控信令。
//! 阶段 7:engine 编排层,把各模块组装成可运行节点
//! (TLS 服务端/UDP 发现/连出会话/中转 WS/事件汇聚)。
//! webrtc_bridge:通话/远程 DataChannel 建链信令状态机(sans-IO,
//! 媒体与 PeerConnection 在平台层)+ DataChannel 信封分帧。
//! remote_pipeline:远控媒体管线与键鼠 DataChannel 通道骨架
//! (采集→协商/QoS→封装/分片/背压→DataChannel trait,键鼠
//! 序列化→对端解码→注入抽象;真 WebRTC 媒体在独立可选
//! crate llwebrtc(webrtc-rs)实现同一 DataChannel trait +
//! 视频轨 sample writer,llcore 本身不链接 webrtc/tokio
//! 运行时;移动端仍走平台 WebRTC 栈)。
//!
//! 约定与 llcrypto 一致:整块 buffer 进出、调用方分配输出缓冲、
//! 无堆所有权跨边界转移;错误码 0 成功,1 验签不通过(仅 verify),
//! 负数错误(-1 参数无效,-3 随机源/IO,-4 密钥/点无效)。
//! 所有入口 catch_unwind,panic 不跨 FFI 边界。
//! C 头文件:include/llcore.h(与本文件签名保持同步)。

pub mod crypto;
pub mod discovery;
pub mod engine;
pub mod error;
pub mod facade_ffi;
pub mod ffi;
pub mod identity;
pub mod json;
pub mod oob;
pub mod pairing;
pub mod proto;
pub mod remote;
pub mod remote_media;
pub mod remote_pipeline;
pub mod remote_public;
pub mod rendezvous;
pub mod store;
pub mod store_ffi;
pub mod sync;
pub mod sync_ffi;
pub mod transfer;
pub mod transport;
pub mod util;
pub mod webrtc_bridge;

pub use error::{Error, Result};

use std::os::raw::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;

use llcrypto::{P256Error, LL_ERR_ARG, LL_ERR_IO, LL_ERR_KEY, LL_INVALID_SIGNATURE, LL_OK};

/// llcore ABI 版本:调用方据此判断绑定是否匹配。
#[no_mangle]
pub extern "C" fn llcore_abi_version() -> u32 {
    5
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

/// 固定长度输入转数组;指针为空返回 None。
///
/// # Safety
/// ptr 须可读 N 字节。
unsafe fn fixed<const N: usize>(ptr: *const u8) -> Option<[u8; N]> {
    bytes(ptr, N)?.try_into().ok()
}

/// 生成新身份:P-256 密钥对,私钥标量 32B 写 priv_out,
/// 未压缩公钥点 65B(0x04||X||Y)写 pub_out。
/// 私钥的保管/清零由调用方负责。
///
/// # Safety
/// priv_out 可写 32B,pub_out 可写 65B。
#[no_mangle]
pub unsafe extern "C" fn llcore_identity_generate(
    priv_out: *mut u8,
    pub_out: *mut u8,
) -> c_int {
    guard(|| {
        let (Some(priv_out), Some(pub_out)) =
            (out_bytes(priv_out, 32), out_bytes(pub_out, 65))
        else {
            return LL_ERR_ARG;
        };
        let Some((priv_key, pub_key)) = llcrypto::p256_generate_keypair() else {
            return LL_ERR_IO;
        };
        priv_out.copy_from_slice(&priv_key);
        pub_out.copy_from_slice(&pub_key);
        LL_OK
    })
}

/// 由私钥标量 32B 派生公钥点 65B(恢复身份/校验配对)。
///
/// # Safety
/// priv32 可读 32B,pub_out 可写 65B。
#[no_mangle]
pub unsafe extern "C" fn llcore_identity_public_key(
    priv32: *const u8,
    pub_out: *mut u8,
) -> c_int {
    guard(|| {
        let (Some(priv_key), Some(pub_out)) = (fixed::<32>(priv32), out_bytes(pub_out, 65))
        else {
            return LL_ERR_ARG;
        };
        let Some(pub_key) = llcrypto::p256_public_from_scalar(&priv_key) else {
            return LL_ERR_KEY;
        };
        pub_out.copy_from_slice(&pub_key);
        LL_OK
    })
}

/// 身份 ID:公钥点 65B 的 SHA-256 指纹,out 32B。
/// 公钥点无效返回 LL_ERR_KEY,不给垃圾输入算 ID。
///
/// # Safety
/// pub65 可读 65B,out 可写 32B。
#[no_mangle]
pub unsafe extern "C" fn llcore_identity_id(pub65: *const u8, out: *mut u8) -> c_int {
    guard(|| {
        let (Some(pub_key), Some(out)) = (fixed::<65>(pub65), out_bytes(out, 32)) else {
            return LL_ERR_ARG;
        };
        if !llcrypto::p256_is_valid_public(&pub_key) {
            return LL_ERR_KEY;
        }
        out.copy_from_slice(&llcrypto::sha256(&pub_key));
        LL_OK
    })
}

/// 身份签名:ECDSA-P256(SHA-256 内部哈希,RFC6979 确定性 k),
/// sig_out 写 r||s 64B,与 llcrypto ll_p256_sign 逐字节一致。
///
/// # Safety
/// priv32 可读 32B,msg 可读 msg_len 字节(len=0 可为空),sig_out 可写 64B。
#[no_mangle]
pub unsafe extern "C" fn llcore_identity_sign(
    priv32: *const u8,
    msg: *const u8,
    msg_len: usize,
    sig_out: *mut u8,
) -> c_int {
    guard(|| {
        let (Some(priv_key), Some(msg), Some(sig_out)) = (
            fixed::<32>(priv32),
            bytes(msg, msg_len),
            out_bytes(sig_out, 64),
        ) else {
            return LL_ERR_ARG;
        };
        match llcrypto::p256_sign(&priv_key, msg) {
            Ok(sig) => {
                sig_out.copy_from_slice(&sig);
                LL_OK
            }
            Err(P256Error::InvalidKey) => LL_ERR_KEY,
            Err(P256Error::InvalidSignatureFormat) => LL_ERR_ARG,
        }
    })
}

/// 身份验签:0 有效,1 签名不匹配,负数参数/密钥错误。
///
/// # Safety
/// pub65 可读 65B,msg 可读 msg_len 字节(len=0 可为空),sig64 可读 64B。
#[no_mangle]
pub unsafe extern "C" fn llcore_identity_verify(
    pub65: *const u8,
    msg: *const u8,
    msg_len: usize,
    sig64: *const u8,
) -> c_int {
    guard(|| {
        let (Some(pub_key), Some(msg), Some(sig)) = (
            fixed::<65>(pub65),
            bytes(msg, msg_len),
            fixed::<64>(sig64),
        ) else {
            return LL_ERR_ARG;
        };
        match llcrypto::p256_verify(&pub_key, msg, &sig) {
            Ok(true) => LL_OK,
            Ok(false) => LL_INVALID_SIGNATURE,
            Err(P256Error::InvalidKey) => LL_ERR_KEY,
            Err(P256Error::InvalidSignatureFormat) => LL_ERR_ARG,
        }
    })
}
