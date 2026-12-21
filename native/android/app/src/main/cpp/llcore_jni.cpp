// llcore JNI 薄桥:只绑门面引擎 llcore_engine_*(ABI v5)。
//
// 设计约束(与 llcore.h 约定对齐):
// - 整块 buffer 进出、调用方分配、无堆所有权跨界;
// - 变长输出探长:缓冲不足返回 LLCORE_ERR_BUFFER 并回写所需长度,
//   须以逐字节相同的 request 连续重试(内核回放缓存结果,
//   副作用不重复执行)。本桥在同一次 JNI 调用内完成重试,
//   中间不插入任何其他内核调用,满足该约定;
// - 错误不吞:失败返回 null/0 并把「错误码+含义+上下文」写进
//   thread_local,经 nativeLastError 取回,Kotlin 层抛带详细原因的异常。
#include <jni.h>
#include <android/log.h>

#include <cstdint>
#include <cstring>
#include <string>
#include <vector>

#include "llcore.h"

namespace {

thread_local std::string g_last_error;
thread_local int g_last_code = 0;

const char* CodeName(int code) {
    switch (code) {
        case LLCORE_OK: return "LLCORE_OK";
        case LLCORE_INVALID_SIGNATURE: return "LLCORE_INVALID_SIGNATURE";
        case LLCORE_ERR_ARG: return "LLCORE_ERR_ARG(参数无效)";
        case LLCORE_ERR_AUTH: return "LLCORE_ERR_AUTH(认证失败/口令错)";
        case LLCORE_ERR_IO: return "LLCORE_ERR_IO(IO/随机源失败)";
        case LLCORE_ERR_KEY: return "LLCORE_ERR_KEY(密钥无效)";
        case LLCORE_ERR_FORMAT: return "LLCORE_ERR_FORMAT(格式/版本不支持)";
        case LLCORE_ERR_BUFFER: return "LLCORE_ERR_BUFFER(输出缓冲不足)";
        case LLCORE_ERR_STORE: return "LLCORE_ERR_STORE(store 数据库错误)";
        default: return "未知错误码";
    }
}

void SetError(int code, const char* context) {
    g_last_code = code;
    g_last_error = std::string(context) + " 失败:code=" +
                   std::to_string(code) + " " + CodeName(code);
    __android_log_print(ANDROID_LOG_ERROR, "llcore_jni", "%s",
                        g_last_error.c_str());
}

// jstring(UTF-8 修改版编码含 NUL 转义)不可靠,统一走 getBytes("UTF-8")
// 的字节数组入口:Kotlin 侧传 ByteArray,这里零拷贝取指针。
struct ByteArrayRef {
    JNIEnv* env;
    jbyteArray array;
    jbyte* data;
    jsize len;
    ByteArrayRef(JNIEnv* e, jbyteArray a) : env(e), array(a), data(nullptr), len(0) {
        if (a != nullptr) {
            len = env->GetArrayLength(a);
            data = env->GetByteArrayElements(a, nullptr);
        }
    }
    ~ByteArrayRef() {
        if (data != nullptr) env->ReleaseByteArrayElements(array, data, JNI_ABORT);
    }
    const uint8_t* ptr() const {
        return reinterpret_cast<const uint8_t*>(data);
    }
    size_t size() const { return static_cast<size_t>(len); }
};

// 变长输出三元组通用调用(OOB/QR/备份等纯函数):缓冲不足按回写
// 长度扩容重试;这些函数无副作用,重试不需回放约定。失败返回
// nullptr 并写 thread_local 错误(同 engine_call 口径)。
// 上限 256MiB:备份整包在内存加解密,超限直接报错不撑爆进程。
template <typename Fn>
jbyteArray CallVariable(JNIEnv* env, const char* context, Fn&& fn) {
    constexpr size_t kMaxOut = 256u * 1024u * 1024u;
    std::vector<uint8_t> out(8192);
    for (int attempt = 0; attempt < 4; ++attempt) {
        size_t out_len = 0;
        int rc = fn(out.data(), out.size(), &out_len);
        if (rc == LLCORE_OK) {
            jbyteArray result = env->NewByteArray(static_cast<jsize>(out_len));
            if (result == nullptr) {
                SetError(LLCORE_ERR_IO, context);
                return nullptr;
            }
            if (out_len > 0) {
                env->SetByteArrayRegion(
                    result, 0, static_cast<jsize>(out_len),
                    reinterpret_cast<const jbyte*>(out.data()));
            }
            g_last_code = 0;
            g_last_error.clear();
            return result;
        }
        if (rc == LLCORE_ERR_BUFFER && out_len > out.size() &&
            out_len <= kMaxOut) {
            out.resize(out_len);
            continue;
        }
        SetError(rc, context);
        return nullptr;
    }
    SetError(LLCORE_ERR_BUFFER, context);
    return nullptr;
}

}  // namespace

extern "C" {

JNIEXPORT jint JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeAbiVersion(JNIEnv*, jobject) {
    return static_cast<jint>(llcore_abi_version());
}

JNIEXPORT jstring JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeLastError(JNIEnv* env, jobject) {
    return env->NewStringUTF(g_last_error.c_str());
}

JNIEXPORT jint JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeLastErrorCode(JNIEnv*, jobject) {
    return g_last_code;
}

// 成功返回句柄(>0);失败返回 0,原因见 nativeLastError。
JNIEXPORT jlong JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeEngineCreate(
    JNIEnv* env, jobject, jbyteArray config_json) {
    ByteArrayRef config(env, config_json);
    if (config.data == nullptr || config.len == 0) {
        SetError(LLCORE_ERR_ARG, "llcore_engine_create(config 为空)");
        return 0;
    }
    llcore_engine_t* handle = nullptr;
    int rc = llcore_engine_create(config.ptr(),
                                  static_cast<size_t>(config.len), &handle);
    if (rc != LLCORE_OK || handle == nullptr) {
        SetError(rc, "llcore_engine_create");
        return 0;
    }
    g_last_code = 0;
    g_last_error.clear();
    return static_cast<jlong>(reinterpret_cast<intptr_t>(handle));
}

JNIEXPORT void JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeEngineClose(
    JNIEnv*, jobject, jlong handle) {
    if (handle == 0) return;
    llcore_engine_close(
        reinterpret_cast<llcore_engine_t*>(static_cast<intptr_t>(handle)));
}

// request JSON -> outcome JSON 字节;失败返回 null,原因见 nativeLastError。
JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeEngineCall(
    JNIEnv* env, jobject, jlong handle, jbyteArray request_json) {
    if (handle == 0) {
        SetError(LLCORE_ERR_ARG, "llcore_engine_call(handle=0,引擎未创建或已关闭)");
        return nullptr;
    }
    ByteArrayRef request(env, request_json);
    if (request.data == nullptr || request.len == 0) {
        SetError(LLCORE_ERR_ARG, "llcore_engine_call(request 为空)");
        return nullptr;
    }
    auto* engine =
        reinterpret_cast<llcore_engine_t*>(static_cast<intptr_t>(handle));

    // 先给 8KiB;不足时按回写长度扩容并以相同 request 立即重试。
    // 上限 64MiB 防内核异常回写超大长度把进程撑爆(文件走路径不走这里)。
    constexpr size_t kMaxOut = 64u * 1024u * 1024u;
    std::vector<uint8_t> out(8192);
    for (int attempt = 0; attempt < 4; ++attempt) {
        size_t out_len = 0;
        int rc = llcore_engine_call(engine, request.ptr(),
                                    static_cast<size_t>(request.len),
                                    out.data(), out.size(), &out_len);
        if (rc == LLCORE_OK) {
            jbyteArray result = env->NewByteArray(static_cast<jsize>(out_len));
            if (result == nullptr) {
                SetError(LLCORE_ERR_IO, "llcore_engine_call(NewByteArray OOM)");
                return nullptr;
            }
            env->SetByteArrayRegion(
                result, 0, static_cast<jsize>(out_len),
                reinterpret_cast<const jbyte*>(out.data()));
            g_last_code = 0;
            g_last_error.clear();
            return result;
        }
        if (rc == LLCORE_ERR_BUFFER && out_len > out.size() &&
            out_len <= kMaxOut) {
            out.resize(out_len);
            continue;  // 逐字节相同 request 连续重试:回放缓存,不重执行
        }
        SetError(rc, "llcore_engine_call");
        return nullptr;
    }
    SetError(LLCORE_ERR_BUFFER, "llcore_engine_call(扩容重试 4 次仍不足)");
    return nullptr;
}

// ---- OOB / QR / 备份纯函数(扫码配对与备份迁移;签名见 llcore.h) ----

JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeOobEncode(
    JNIEnv* env, jobject, jbyteArray api_json) {
    ByteArrayRef in(env, api_json);
    return CallVariable(env, "llcore_oob_encode",
                        [&](uint8_t* out, size_t cap, size_t* len) {
                            return llcore_oob_encode(in.ptr(), in.size(),
                                                     out, cap, len);
                        });
}

JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeOobDecode(
    JNIEnv* env, jobject, jbyteArray encoded) {
    ByteArrayRef in(env, encoded);
    return CallVariable(env, "llcore_oob_decode",
                        [&](uint8_t* out, size_t cap, size_t* len) {
                            return llcore_oob_decode(in.ptr(), in.size(),
                                                     out, cap, len);
                        });
}

JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeQrSplit(
    JNIEnv* env, jobject, jbyteArray payload, jint chunk_size) {
    ByteArrayRef in(env, payload);
    return CallVariable(env, "llcore_qr_split",
                        [&](uint8_t* out, size_t cap, size_t* len) {
                            return llcore_qr_split(
                                in.ptr(), in.size(),
                                static_cast<uint32_t>(chunk_size < 0
                                                          ? 0
                                                          : chunk_size),
                                out, cap, len);
                        });
}

// 非分片帧返回 LLCORE_ERR_FORMAT,Kotlin 层据错误码区分
// 「完整引导码」与真错误,不在此吞掉。
JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeQrParseFrame(
    JNIEnv* env, jobject, jbyteArray frame) {
    ByteArrayRef in(env, frame);
    return CallVariable(env, "llcore_qr_parse_frame",
                        [&](uint8_t* out, size_t cap, size_t* len) {
                            return llcore_qr_parse_frame(in.ptr(), in.size(),
                                                         out, cap, len);
                        });
}

JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeQrReassemble(
    JNIEnv* env, jobject, jbyteArray frames_json) {
    ByteArrayRef in(env, frames_json);
    return CallVariable(env, "llcore_qr_reassemble",
                        [&](uint8_t* out, size_t cap, size_t* len) {
                            return llcore_qr_reassemble(in.ptr(), in.size(),
                                                        out, cap, len);
                        });
}

JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeBackupEncrypt(
    JNIEnv* env, jobject, jbyteArray passphrase, jbyteArray plaintext) {
    ByteArrayRef pass(env, passphrase);
    ByteArrayRef plain(env, plaintext);
    return CallVariable(env, "llcore_backup_encrypt",
                        [&](uint8_t* out, size_t cap, size_t* len) {
                            return llcore_backup_encrypt(
                                pass.ptr(), pass.size(), plain.ptr(),
                                plain.size(), out, cap, len);
                        });
}

JNIEXPORT jbyteArray JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeBackupDecrypt(
    JNIEnv* env, jobject, jbyteArray passphrase, jbyteArray packed) {
    ByteArrayRef pass(env, passphrase);
    ByteArrayRef in(env, packed);
    return CallVariable(env, "llcore_backup_decrypt",
                        [&](uint8_t* out, size_t cap, size_t* len) {
                            return llcore_backup_decrypt(
                                pass.ptr(), pass.size(), in.ptr(),
                                in.size(), out, cap, len);
                        });
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_core_LlCore_nativeVaultDecryptFile(
    JNIEnv* env, jobject, jbyteArray data_dir, jbyteArray enc_path,
    jbyteArray out_path) {
    ByteArrayRef dir(env, data_dir);
    ByteArrayRef enc(env, enc_path);
    ByteArrayRef out(env, out_path);
    uint8_t key[32];
    int rc = llcore_vault_key_open(dir.ptr(), dir.size(), key);
    if (rc != LLCORE_OK) {
        SetError(rc, "llcore_vault_key_open");
        return JNI_FALSE;
    }
    rc = llcore_vault_decrypt_file(key, enc.ptr(), enc.size(),
                                   out.ptr(), out.size());
    // 主密钥用完即清,不留内存副本。
    std::memset(key, 0, sizeof(key));
    if (rc != LLCORE_OK) {
        SetError(rc, "llcore_vault_decrypt_file");
        return JNI_FALSE;
    }
    g_last_code = 0;
    g_last_error.clear();
    return JNI_TRUE;
}

}  // extern "C"
