// llwebrtc JNI 桥(3.1.0):Kotlin LlRtcPeer <-> llrtc C ABI。
//
// 与 llcore_jni 同库(libllcore_jni.so)分发,链接
// libllwebrtc.so(build.sh cargo-ndk 三 ABI 产出,SONAME
// 已打,CMake 用 -l:libllwebrtc.so 记文件名不记路径)。
// 构建时 jniLibs 缺 libllwebrtc.so 则 LL_HAVE_LLWEBRTC
// 未定义,本桥退化为「不可用」桩:nativeAvailable=false,
// Kotlin 层据此如实诊断:远控失败无 JPEG 回退,通话回退
// 帧通道,不假装 WebRTC 可用。
//
// 回调线程:llwebrtc 在其运行时线程回调 event/media,
// 本桥 AttachCurrentThread 后调 Kotlin LlRtcPeer 的
// onNativeEvent/onNativeMedia(全局引用保活,free 时释放)。
// 回调内不阻塞:媒体帧整块拷贝成 ByteArray 交 Kotlin,
// 高频帧的节流/丢弃在 Kotlin 层做。
#include <jni.h>
#include <android/log.h>

#include <cstdint>
#include <cstring>
#include <string>

#if defined(LL_HAVE_LLWEBRTC)
#if __has_include("llrtc.h")
#include "llrtc.h"
#else
#include "llrtc_abi.h"
#endif
#endif

namespace {

JavaVM* g_vm = nullptr;

#if defined(LL_HAVE_LLWEBRTC)
struct PeerCtx {
    jobject kotlin_peer = nullptr;  // 全局引用
    jmethodID on_event = nullptr;
    jmethodID on_media = nullptr;
};

struct LlRtcHandle {
    llrtc_peer_t* peer;
    PeerCtx* ctx;
};

JNIEnv* AttachEnv(bool* attached_here) {
    *attached_here = false;
    if (g_vm == nullptr) return nullptr;
    JNIEnv* env = nullptr;
    jint rc = g_vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6);
    if (rc == JNI_OK) return env;
    if (g_vm->AttachCurrentThread(&env, nullptr) != JNI_OK) return nullptr;
    *attached_here = true;
    return env;
}

void DetachEnv(bool attached_here) {
    if (attached_here && g_vm != nullptr) g_vm->DetachCurrentThread();
}

void EventTrampoline(void* userdata, const char* event_json) {
    auto* ctx = static_cast<PeerCtx*>(userdata);
    if (ctx == nullptr || ctx->kotlin_peer == nullptr) return;
    bool attached = false;
    JNIEnv* env = AttachEnv(&attached);
    if (env == nullptr) return;
    jstring json = env->NewStringUTF(event_json != nullptr ? event_json : "{}");
    if (json != nullptr) {
        env->CallVoidMethod(ctx->kotlin_peer, ctx->on_event, json);
        env->DeleteLocalRef(json);
    }
    if (env->ExceptionCheck()) {
        // Kotlin 回调抛错不能穿回 Rust 运行时:清掉并记日志,
        // 壳侧状态机靠 connectionState/超时兜底。
        env->ExceptionDescribe();
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_ERROR, "llrtc_jni",
                            "onNativeEvent 回调异常已清除");
    }
    DetachEnv(attached);
}

void MediaTrampoline(void* userdata, int kind, int codec, int /*keyframe*/,
                     int width, int height, int64_t /*timestamp_ms*/,
                     const uint8_t* data, size_t len) {
    auto* ctx = static_cast<PeerCtx*>(userdata);
    if (ctx == nullptr || ctx->kotlin_peer == nullptr) return;
    if (data == nullptr || len == 0) return;
    bool attached = false;
    JNIEnv* env = AttachEnv(&attached);
    if (env == nullptr) return;
    jbyteArray bytes = env->NewByteArray(static_cast<jsize>(len));
    if (bytes != nullptr) {
        env->SetByteArrayRegion(bytes, 0, static_cast<jsize>(len),
                                reinterpret_cast<const jbyte*>(data));
        env->CallVoidMethod(ctx->kotlin_peer, ctx->on_media,
                            static_cast<jint>(kind),
                            static_cast<jint>(codec), bytes,
                            static_cast<jint>(width),
                            static_cast<jint>(height));
        env->DeleteLocalRef(bytes);
    }
    if (env->ExceptionCheck()) {
        env->ExceptionDescribe();
        env->ExceptionClear();
        __android_log_print(ANDROID_LOG_ERROR, "llrtc_jni",
                            "onNativeMedia 回调异常已清除");
    }
    DetachEnv(attached);
}

std::string LastErrorText(const char* context, int rc) {
    const char* detail = llrtc_last_error();
    std::string text = std::string(context) + " 失败:rc=" +
                       std::to_string(rc);
    if (detail != nullptr && detail[0] != '\0') {
        text += ":";
        text += detail;
    }
    return text;
}

thread_local std::string g_last_error;

jstring ToJString(JNIEnv* env, const std::string& text) {
    return env->NewStringUTF(text.c_str());
}

std::string FromJString(JNIEnv* env, jstring value) {
    if (value == nullptr) return {};
    const char* chars = env->GetStringUTFChars(value, nullptr);
    if (chars == nullptr) return {};
    std::string out(chars);
    env->ReleaseStringUTFChars(value, chars);
    return out;
}
#endif  // LL_HAVE_LLWEBRTC

}  // namespace

extern "C" {

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM* vm, void*) {
    g_vm = vm;
    return JNI_VERSION_1_6;
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeAvailable(JNIEnv*,
                                                            jobject) {
#if defined(LL_HAVE_LLWEBRTC)
    return JNI_TRUE;
#else
    return JNI_FALSE;
#endif
}

JNIEXPORT jstring JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeLastError(JNIEnv* env,
                                                            jobject) {
#if defined(LL_HAVE_LLWEBRTC)
    return ToJString(env, g_last_error);
#else
    return env->NewStringUTF(
        "libllwebrtc.so 未随包构建(build.sh --core-only 未产出或 "
        "llwebrtc crate 尚无 cdylib),WebRTC 不可用");
#endif
}

// 成功返回句柄(>0);失败返回 0,原因见 nativeLastError。
// this 指针经全局引用保活到 nativeFree,Kotlin 对象在
// close/free 前不得被当作已释放(见 LlRtcPeer 注释)。
JNIEXPORT jlong JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeCreate(
    JNIEnv* env, jobject thiz, jstring config_json) {
#if defined(LL_HAVE_LLWEBRTC)
    std::string config = FromJString(env, config_json);
    auto* ctx = new PeerCtx();
    ctx->kotlin_peer = env->NewGlobalRef(thiz);
    jclass cls = env->GetObjectClass(thiz);
    ctx->on_event = env->GetMethodID(cls, "onNativeEvent",
                                     "(Ljava/lang/String;)V");
    ctx->on_media = env->GetMethodID(cls, "onNativeMedia", "(II[BII)V");
    env->DeleteLocalRef(cls);
    if (ctx->kotlin_peer == nullptr || ctx->on_event == nullptr ||
        ctx->on_media == nullptr) {
        g_last_error = "llrtc_peer_create 失败:JNI 回调方法解析失败";
        if (ctx->kotlin_peer != nullptr) {
            env->DeleteGlobalRef(ctx->kotlin_peer);
        }
        delete ctx;
        return 0;
    }
    llrtc_peer_t* peer = nullptr;
    int rc = llrtc_peer_create(config.c_str(), &EventTrampoline,
                               &MediaTrampoline, ctx, &peer);
    if (rc != 0 || peer == nullptr) {
        g_last_error = LastErrorText("llrtc_peer_create", rc);
        env->DeleteGlobalRef(ctx->kotlin_peer);
        delete ctx;
        return 0;
    }
    // 句柄编码:peer 指针与 ctx 一并交给 Kotlin 的是 peer,
    // ctx 经 userdata 由回调持有;free 时需 ctx 释放全局
    // 引用,故把 ctx 挂在 peer 旁的映射里不划算——直接把
    // 两者打包成堆结构返回,Kotlin 只当不透明 Long。
    auto* handle = new LlRtcHandle{peer, ctx};
    g_last_error.clear();
    return static_cast<jlong>(reinterpret_cast<intptr_t>(handle));
#else
    (void)env;
    (void)thiz;
    (void)config_json;
    return 0;
#endif
}

#if defined(LL_HAVE_LLWEBRTC)
namespace {
LlRtcHandle* AsHandle(jlong handle) {
    return reinterpret_cast<LlRtcHandle*>(static_cast<intptr_t>(handle));
}
}  // namespace
#endif

JNIEXPORT jstring JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeCreateOffer(
    JNIEnv* env, jobject, jlong handle) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0) return nullptr;
    char* sdp = nullptr;
    int rc = llrtc_peer_create_offer(AsHandle(handle)->peer, &sdp);
    if (rc != 0 || sdp == nullptr) {
        g_last_error = LastErrorText("llrtc_peer_create_offer", rc);
        if (sdp != nullptr) llrtc_string_free(sdp);
        return nullptr;
    }
    jstring out = env->NewStringUTF(sdp);
    llrtc_string_free(sdp);
    return out;
#else
    (void)env;
    (void)handle;
    return nullptr;
#endif
}

JNIEXPORT jstring JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeCreateAnswer(
    JNIEnv* env, jobject, jlong handle) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0) return nullptr;
    char* sdp = nullptr;
    int rc = llrtc_peer_create_answer(AsHandle(handle)->peer, &sdp);
    if (rc != 0 || sdp == nullptr) {
        g_last_error = LastErrorText("llrtc_peer_create_answer", rc);
        if (sdp != nullptr) llrtc_string_free(sdp);
        return nullptr;
    }
    jstring out = env->NewStringUTF(sdp);
    llrtc_string_free(sdp);
    return out;
#else
    (void)env;
    (void)handle;
    return nullptr;
#endif
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeSetRemoteDescription(
    JNIEnv* env, jobject, jlong handle, jstring sdp, jboolean is_offer) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0) return JNI_FALSE;
    std::string text = FromJString(env, sdp);
    int rc = llrtc_peer_set_remote_description(
        AsHandle(handle)->peer, text.c_str(), is_offer ? 1 : 0);
    if (rc != 0) {
        g_last_error = LastErrorText("llrtc_peer_set_remote_description", rc);
        return JNI_FALSE;
    }
    return JNI_TRUE;
#else
    (void)env;
    (void)handle;
    (void)sdp;
    (void)is_offer;
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeAddIceCandidate(
    JNIEnv* env, jobject, jlong handle, jstring candidate, jstring sdp_mid,
    jint sdp_mline_index) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0) return JNI_FALSE;
    std::string cand = FromJString(env, candidate);
    std::string mid = FromJString(env, sdp_mid);
    int rc = llrtc_peer_add_ice_candidate(
        AsHandle(handle)->peer, cand.c_str(),
        mid.empty() ? nullptr : mid.c_str(),
        static_cast<int>(sdp_mline_index));
    if (rc != 0) {
        g_last_error = LastErrorText("llrtc_peer_add_ice_candidate", rc);
        return JNI_FALSE;
    }
    return JNI_TRUE;
#else
    (void)env;
    (void)handle;
    (void)candidate;
    (void)sdp_mid;
    (void)sdp_mline_index;
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeSendVideo(
    JNIEnv* env, jobject, jlong handle, jint codec, jbyteArray data,
    jint duration_ms) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0 || data == nullptr) return JNI_FALSE;
    jsize len = env->GetArrayLength(data);
    jbyte* bytes = env->GetByteArrayElements(data, nullptr);
    if (bytes == nullptr) return JNI_FALSE;
    int rc = llrtc_peer_send_video(
        AsHandle(handle)->peer, static_cast<int>(codec),
        reinterpret_cast<const uint8_t*>(bytes), static_cast<size_t>(len),
        static_cast<uint32_t>(duration_ms < 0 ? 0 : duration_ms));
    env->ReleaseByteArrayElements(data, bytes, JNI_ABORT);
    if (rc != 0) {
        g_last_error = LastErrorText("llrtc_peer_send_video", rc);
        return JNI_FALSE;
    }
    return JNI_TRUE;
#else
    (void)env;
    (void)handle;
    (void)codec;
    (void)data;
    (void)duration_ms;
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeSendVideoI420(
    JNIEnv* env, jobject, jlong handle, jbyteArray data, jint width,
    jint height, jint duration_ms) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0 || data == nullptr) return JNI_FALSE;
    jsize len = env->GetArrayLength(data);
    jbyte* bytes = env->GetByteArrayElements(data, nullptr);
    if (bytes == nullptr) return JNI_FALSE;
    int rc = llrtc_peer_send_video_i420(
        AsHandle(handle)->peer, reinterpret_cast<const uint8_t*>(bytes),
        static_cast<size_t>(len), static_cast<int>(width),
        static_cast<int>(height),
        static_cast<uint32_t>(duration_ms < 0 ? 0 : duration_ms));
    env->ReleaseByteArrayElements(data, bytes, JNI_ABORT);
    if (rc != 0) {
        g_last_error = LastErrorText("llrtc_peer_send_video_i420", rc);
        return JNI_FALSE;
    }
    return JNI_TRUE;
#else
    (void)env;
    (void)handle;
    (void)data;
    (void)width;
    (void)height;
    (void)duration_ms;
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeSendAudioPcm16(
    JNIEnv* env, jobject, jlong handle, jbyteArray pcm16_le) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0 || pcm16_le == nullptr) return JNI_FALSE;
    jsize len = env->GetArrayLength(pcm16_le);
    jbyte* bytes = env->GetByteArrayElements(pcm16_le, nullptr);
    if (bytes == nullptr) return JNI_FALSE;
    int rc = llrtc_peer_send_audio_pcm16(
        AsHandle(handle)->peer,
        reinterpret_cast<const int16_t*>(bytes),
        static_cast<size_t>(len / 2), 16000);
    env->ReleaseByteArrayElements(pcm16_le, bytes, JNI_ABORT);
    if (rc != 0) {
        g_last_error = LastErrorText("llrtc_peer_send_audio_pcm16", rc);
        return JNI_FALSE;
    }
    return JNI_TRUE;
#else
    (void)env;
    (void)handle;
    (void)pcm16_le;
    return JNI_FALSE;
#endif
}

JNIEXPORT jboolean JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeSendData(
    JNIEnv* env, jobject, jlong handle, jstring label, jbyteArray data) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0 || data == nullptr) return JNI_FALSE;
    std::string label_text = FromJString(env, label);
    jsize len = env->GetArrayLength(data);
    jbyte* bytes = env->GetByteArrayElements(data, nullptr);
    if (bytes == nullptr) return JNI_FALSE;
    int rc = llrtc_peer_send_data(
        AsHandle(handle)->peer, label_text.c_str(),
        reinterpret_cast<const uint8_t*>(bytes), static_cast<size_t>(len));
    env->ReleaseByteArrayElements(data, bytes, JNI_ABORT);
    if (rc != 0) {
        g_last_error = LastErrorText("llrtc_peer_send_data", rc);
        return JNI_FALSE;
    }
    return JNI_TRUE;
#else
    (void)env;
    (void)handle;
    (void)label;
    (void)data;
    return JNI_FALSE;
#endif
}

JNIEXPORT void JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeClose(JNIEnv*, jobject,
                                                        jlong handle) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle != 0) llrtc_peer_close(AsHandle(handle)->peer);
#else
    (void)handle;
#endif
}

JNIEXPORT void JNICALL
Java_dev_littlelaw_android_webrtc_LlRtcPeer_nativeFree(JNIEnv* env, jobject,
                                                       jlong handle) {
#if defined(LL_HAVE_LLWEBRTC)
    if (handle == 0) return;
    LlRtcHandle* h = AsHandle(handle);
    llrtc_peer_free(h->peer);
    if (h->ctx != nullptr) {
        if (h->ctx->kotlin_peer != nullptr) {
            env->DeleteGlobalRef(h->ctx->kotlin_peer);
        }
        delete h->ctx;
    }
    delete h;
#else
    (void)env;
    (void)handle;
#endif
}

}  // extern "C"
