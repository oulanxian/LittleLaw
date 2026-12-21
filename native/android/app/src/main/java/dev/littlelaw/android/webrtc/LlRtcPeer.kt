package dev.littlelaw.android.webrtc

import android.util.Log
import org.json.JSONArray
import org.json.JSONObject

/**
 * llwebrtc PeerConnection 的 Kotlin 封装(3.1.0)。
 *
 * 一实例一 PeerConnection:远控与通话各建各的,互不共享。
 * 信令不走这里——offer/answer/ICE 由调用方经 llcore
 * facade(remote.webrtcOffer 等 / call.localOffer 等)搬运,
 * 本类只负责 PC 本体、媒体样本与 DataChannel。
 *
 * 线程:回调([Listener])在 llwebrtc 运行时线程触发,
 * 调用方自行切线程;send* 可任意线程调用(JNI 桥同步
 * 拷贝后进 llwebrtc)。[close] 后不可再用,[free] 释放
 * 原生句柄与 JNI 全局引用,两者都幂等。
 *
 * 可用性:libllwebrtc.so 未随包构建时 [isAvailable] 为
 * false,[create] 抛带详细原因的 [LlRtcException],
 * 调用方据此如实回退 JPEG,不假装 WebRTC 可用。
 */
class LlRtcPeer private constructor(
    private val listener: Listener,
) : AutoCloseable {

    interface Listener {
        /** event JSON 原文(iceCandidate/iceComplete/
         *  connectionState/dataChannel/track),解析在
         *  WebRtcSessionManager 统一做。 */
        fun onEvent(eventJson: String)

        /**
         * 远端媒体帧。kind:0=编码样本(codec 0=H264/1=VP8),
         * 1=音频 PCM16 16k 单声道小端,2=I420 原始帧
         * (width/height 有效)。
         */
        fun onMedia(kind: Int, codec: Int, data: ByteArray, width: Int, height: Int)
    }

    /** PC 配置;字段与 llrtc config_json 契约一一对应。 */
    data class Config(
        /** facade webrtc.iceServers 原样数组;取不到传空数组
         *  (仅 host 候选,局域网可通、公网大概率不通,
         *  调用方须如实日志)。 */
        val iceServers: JSONArray = JSONArray(),
        /** 本机发送视频编码:"h264"(MediaCodec 硬编)或
         *  "vp8"(sendVideoI420 软编)。 */
        val sendVideoCodec: String = CODEC_H264,
        val recvVideo: Boolean = false,
        val sendAudio: Boolean = false,
        val recvAudio: Boolean = false,
        val dataChannels: Boolean = false,
        /** true 时对端 VP8 在 llwebrtc 内软解为 I420
         *  (media kind=2)给出;H264 仍以编码样本(kind=0)
         *  给出走 MediaCodec 硬解。 */
        val decodeVp8: Boolean = false,
    ) {
        fun toJson(): JSONObject = JSONObject()
            .put("iceServers", iceServers)
            .put("sendVideoCodec", sendVideoCodec)
            .put("recvVideo", recvVideo)
            .put("sendAudio", sendAudio)
            .put("recvAudio", recvAudio)
            .put("dataChannels", dataChannels)
            .put("decodeVp8", decodeVp8)
    }

    @Volatile
    private var handle: Long = 0

    @Volatile
    private var closed = false

    val isClosed: Boolean get() = closed || handle == 0L

    fun createOffer(): String {
        checkOpen("createOffer")
        return nativeCreateOffer(handle)
            ?: throw LlRtcException("createOffer 失败:${nativeLastError()}")
    }

    fun createAnswer(): String {
        checkOpen("createAnswer")
        return nativeCreateAnswer(handle)
            ?: throw LlRtcException("createAnswer 失败:${nativeLastError()}")
    }

    /** isOffer=true 表示对端 offer(本机将 answer)。 */
    fun setRemoteDescription(sdp: String, isOffer: Boolean) {
        checkOpen("setRemoteDescription")
        if (!nativeSetRemoteDescription(handle, sdp, isOffer)) {
            throw LlRtcException(
                "setRemoteDescription(${if (isOffer) "offer" else "answer"})" +
                    "失败:${nativeLastError()}",
            )
        }
    }

    fun addIceCandidate(candidate: String, sdpMid: String?, sdpMLineIndex: Int) {
        checkOpen("addIceCandidate")
        if (!nativeAddIceCandidate(handle, candidate, sdpMid ?: "", sdpMLineIndex)) {
            // 单个 candidate 失败不致命(其余候选仍可连通),
            // 只记日志不抛,避免信令处理链被一条坏候选打断。
            Log.w(TAG, "addIceCandidate 失败:${nativeLastError()}")
        }
    }

    /** 编码样本上行;codec 0=H264/1=VP8。返回 false=未送出。 */
    fun sendVideo(codec: Int, data: ByteArray, durationMs: Int): Boolean {
        if (isClosed || data.isEmpty()) return false
        return nativeSendVideo(handle, codec, data, durationMs)
    }

    /** I420 原始帧上行(llwebrtc 内 VP8 软编)。 */
    fun sendVideoI420(data: ByteArray, width: Int, height: Int, durationMs: Int): Boolean {
        if (isClosed || data.isEmpty()) return false
        return nativeSendVideoI420(handle, data, width, height, durationMs)
    }

    /** PCM16 16k 单声道小端上行。 */
    fun sendAudioPcm16(pcm16Le: ByteArray): Boolean {
        if (isClosed || pcm16Le.size < 2) return false
        return nativeSendAudioPcm16(handle, pcm16Le)
    }

    /** DataChannel 发送;通道未开/失败返回 false,调用方回退。 */
    fun sendData(label: String, data: ByteArray): Boolean {
        if (isClosed || data.isEmpty()) return false
        return nativeSendData(handle, label, data)
    }

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        val h = handle
        handle = 0
        if (h != 0L) {
            nativeClose(h)
            nativeFree(h)
        }
    }

    private fun checkOpen(op: String) {
        check(!isClosed) { "LlRtcPeer 已关闭,不能再 $op" }
    }

    // ---- JNI 回调入口(llrtc_jni.cpp 按名解析,proguard 保留) ----

    @Suppress("unused")
    fun onNativeEvent(eventJson: String) {
        if (!closed) listener.onEvent(eventJson)
    }

    @Suppress("unused")
    fun onNativeMedia(kind: Int, codec: Int, data: ByteArray, width: Int, height: Int) {
        if (!closed) listener.onMedia(kind, codec, data, width, height)
    }

    // ---- JNI 入口(实现:cpp/llrtc_jni.cpp) ----
    private external fun nativeAvailable(): Boolean
    private external fun nativeLastError(): String
    private external fun nativeCreate(configJson: String): Long
    private external fun nativeCreateOffer(handle: Long): String?
    private external fun nativeCreateAnswer(handle: Long): String?
    private external fun nativeSetRemoteDescription(
        handle: Long, sdp: String, isOffer: Boolean,
    ): Boolean
    private external fun nativeAddIceCandidate(
        handle: Long, candidate: String, sdpMid: String, sdpMLineIndex: Int,
    ): Boolean
    private external fun nativeSendVideo(
        handle: Long, codec: Int, data: ByteArray, durationMs: Int,
    ): Boolean
    private external fun nativeSendVideoI420(
        handle: Long, data: ByteArray, width: Int, height: Int, durationMs: Int,
    ): Boolean
    private external fun nativeSendAudioPcm16(handle: Long, pcm16Le: ByteArray): Boolean
    private external fun nativeSendData(
        handle: Long, label: String, data: ByteArray,
    ): Boolean
    private external fun nativeClose(handle: Long)
    private external fun nativeFree(handle: Long)

    companion object {
        private const val TAG = "LlRtcPeer"

        const val CODEC_H264 = "h264"
        const val CODEC_VP8 = "vp8"
        const val CODEC_NONE = "none"
        const val CODEC_ID_H264 = 0
        const val CODEC_ID_VP8 = 1

        const val MEDIA_ENCODED = 0
        const val MEDIA_AUDIO_PCM16 = 1
        const val MEDIA_I420 = 2

        @Volatile
        private var loadError: String? = null

        @Volatile
        private var loadAttempted = false

        /**
         * 加载 libllwebrtc.so + JNI 桥(libllcore_jni.so 内含
         * llrtc 桥)。任一失败都记录详细原因并返回 false,
         * 不抛:WebRTC 是增强通道,缺失时 JPEG 兜底照常。
         */
        @Synchronized
        fun ensureLoaded(): Boolean {
            if (loadAttempted) return loadError == null
            loadAttempted = true
            loadError = try {
                System.loadLibrary("llwebrtc")
                System.loadLibrary("llcore_jni")
                null
            } catch (e: UnsatisfiedLinkError) {
                "加载 WebRTC 原生库失败(设备 ABI=" +
                    "${android.os.Build.SUPPORTED_ABIS.joinToString()}," +
                    "API=${android.os.Build.VERSION.SDK_INT}):${e.message}"
            }
            if (loadError != null) {
                Log.w(TAG, loadError)
            }
            return loadError == null
        }

        /** .so 在包内且 JNI 桥编入了 llwebrtc 时才可用。 */
        fun isAvailable(): Boolean {
            if (!ensureLoaded()) return false
            // nativeAvailable 是实例方法;用临时实例探活
            // (不建 PC,handle=0)。
            return runCatching {
                LlRtcPeer(object : Listener {
                    override fun onEvent(eventJson: String) = Unit
                    override fun onMedia(
                        kind: Int, codec: Int, data: ByteArray,
                        width: Int, height: Int,
                    ) = Unit
                }).nativeAvailable()
            }.getOrDefault(false)
        }

        fun unavailableReason(): String {
            if (!ensureLoaded()) return loadError ?: "WebRTC 原生库加载失败"
            return runCatching {
                LlRtcPeer(object : Listener {
                    override fun onEvent(eventJson: String) = Unit
                    override fun onMedia(
                        kind: Int, codec: Int, data: ByteArray,
                        width: Int, height: Int,
                    ) = Unit
                }).nativeLastError()
            }.getOrDefault("WebRTC 不可用(原因未知)")
        }

        /** 建 PC;失败抛 [LlRtcException] 带 llrtc_last_error 原文。 */
        fun create(config: Config, listener: Listener): LlRtcPeer {
            if (!ensureLoaded()) {
                throw LlRtcException(unavailableReason())
            }
            val peer = LlRtcPeer(listener)
            if (!peer.nativeAvailable()) {
                throw LlRtcException(peer.nativeLastError())
            }
            val handle = peer.nativeCreate(config.toJson().toString())
            if (handle == 0L) {
                throw LlRtcException(
                    "llrtc_peer_create 失败:${peer.nativeLastError()}",
                )
            }
            peer.handle = handle
            return peer
        }
    }
}

/** WebRTC 建连/信令失败:带详细原因,调用方据此回退并上屏。 */
class LlRtcException(message: String) : Exception(message)
