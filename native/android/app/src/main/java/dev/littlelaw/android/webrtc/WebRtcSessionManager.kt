package dev.littlelaw.android.webrtc

import android.graphics.Bitmap
import android.util.Base64
import android.util.Log
import android.view.Surface
import dev.littlelaw.android.core.CallStateInfo
import dev.littlelaw.android.core.RemoteStateInfo
import dev.littlelaw.android.remote.ScreenCaptureService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

/**
 * WebRTC 会话总控(3.1.0):远控 + 通话两条 PeerConnection
 * 的建连、信令搬运、媒体接线与 JPEG 回退。
 *
 * 媒体策略(双发过渡、真连通才切换):
 * - 远控被控:MediaProjection Bitmap 同时喂 JPEG 帧通道与
 *   MediaCodec H264 硬编 -> sendVideo;WebRTC 真连通
 *   (connectionState=connected)后停 JPEG 省带宽。
 * - 远控主控:offer -> answer,H264 硬解渲染 TextureView
 *   Surface;对端 VP8 时 llwebrtc 内软解 I420 转 Bitmap。
 *   收到第一帧 WebRTC 画面后停 frameLatest 拉帧。
 * - 通话:摄像头 H264 + 麦 PCM16 走 WebRTC;连通前音视频
 *   继续走 call.sendMediaFrame(JPEG/PCM),连通后切换,
 *   对端帧同理(硬解 Surface / I420 Bitmap / PCM 播放)。
 * - 8 秒未连通或连接失败:远控关 PC + webrtcBye 并回退
 *   JPEG(双端自动恢复);通话媒体回退 facade 帧通道,
 *   PC 保留待迟到连通后自动切回。回退原因如实上屏+日志。
 * - 输入:主控优先 DataChannel(label=input,JSON 与
 *   remote.sendInput 的 event 同形),失败/未连通回退
 *   remote.sendInput;被控收到后过 RemoteGate 无障碍注入。
 *
 * 信令:远控经 remote.webrtcOffer/Answer/Ice/IceComplete/
 * Bye,事件 remoteWebRtc*;通话经内核 callActions 驱动
 * (createPeerConnection/createOffer/...),回报
 * call.localOffer/localAnswer/localCandidate/iceState。
 * ICE 服务器取 facade webrtc.iceServers,取不到用空数组
 * 并如实日志(仅 host 候选,公网大概率连不通走回退)。
 */
class WebRtcSessionManager(private val host: Host) {

    interface Host {
        /** 同步 facade 调用(任意线程;失败抛异常带原因)。 */
        fun facadeCall(method: String, fields: JSONObject): JSONObject
        fun log(text: String)
        fun notice(text: String)
        /** DataChannel 输入事件注入(内部过门控+无障碍)。 */
        fun injectInput(event: JSONObject)
        /** 通话对端 PCM16 播放。 */
        fun onCallRemoteAudio(pcm16Le: ByteArray)
        /** 被控截屏帧率(编码器参数)。 */
        fun captureFps(): Int
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    // ---- 对外状态(UI 展示 + 帧通道开关) ----

    private val _remoteStatus = MutableStateFlow("")
    val remoteStatus: StateFlow<String> = _remoteStatus.asStateFlow()

    private val _callStatus = MutableStateFlow("")
    val callStatus: StateFlow<String> = _callStatus.asStateFlow()

    /** I420 软解画面(VP8 对端);H264 走 Surface 不在此。 */
    private val _remoteBitmap = MutableStateFlow<Bitmap?>(null)
    val remoteBitmap: StateFlow<Bitmap?> = _remoteBitmap.asStateFlow()

    private val _callBitmap = MutableStateFlow<Bitmap?>(null)
    val callBitmap: StateFlow<Bitmap?> = _callBitmap.asStateFlow()

    /** WebRTC 视频尺寸(H264 format 变化 / I420 帧尺寸)。 */
    private val _remoteVideoSize = MutableStateFlow<Pair<Int, Int>?>(null)
    val remoteVideoSize: StateFlow<Pair<Int, Int>?> =
        _remoteVideoSize.asStateFlow()

    private val _callVideoSize = MutableStateFlow<Pair<Int, Int>?>(null)
    val callVideoSize: StateFlow<Pair<Int, Int>?> =
        _callVideoSize.asStateFlow()

    // ---- 远控会话 ----

    private class RemoteSession(
        val peerId: String,
        val role: String, // host / controller
        val startedAtMs: Long,
    ) {
        @Volatile var peer: LlRtcPeer? = null
        @Volatile var connected = false
        @Volatile var gotVideo = false
        @Volatile var fallback = false
        @Volatile var jpegResumeRequested = false
        @Volatile var encoder: H264Encoder? = null
        @Volatile var encoderSize: Pair<Int, Int>? = null
        var watchdog: Job? = null
        var disconnectGrace: Job? = null
    }

    @Volatile
    private var remote: RemoteSession? = null

    /** PC 建好前到达的远控信令(事件先于状态刷新)。 */
    private val pendingRemoteSignals = mutableListOf<JSONObject>()

    @Volatile
    private var remoteSurface: Surface? = null
    @Volatile
    private var remoteDecoder: H264Decoder? = null
    @Volatile
    private var pendingRemoteKeyframe: ByteArray? = null

    /** 被控是否还应发 JPEG 帧(WebRTC 真连通后停)。 */
    fun shouldSendRemoteJpeg(): Boolean {
        val session = remote ?: return true
        if (session.role != "host") return true
        return !session.connected || session.fallback ||
            session.jpegResumeRequested
    }

    /** 主控是否还应拉 frameLatest(WebRTC 首帧到后停)。 */
    fun shouldPollRemoteJpeg(): Boolean {
        val session = remote ?: return true
        if (session.role != "controller") return true
        return session.fallback || !(session.connected && session.gotVideo)
    }

    fun remoteWebRtcActive(): Boolean {
        val session = remote ?: return false
        return session.connected && !session.fallback
    }

    /** 随 remote.state 同步启停远控 PC(refreshInternal 调用)。 */
    @Synchronized
    fun syncRemote(state: RemoteStateInfo, publicHostActive: Boolean) {
        val active = state.state == "active" && state.peerId.isNotEmpty() &&
            (state.role == "host" || state.role == "controller")
        if (!active) {
            if (publicHostActive && remote == null) {
                // 公网临时协助无配对会话,facade webrtc 信令
                // 绑不了 session,如实标注走 JPEG。
                _remoteStatus.value =
                    "公网临时协助走 JPEG 帧通道(WebRTC 信令需配对会话)"
            }
            stopRemoteLocked("会话结束")
            return
        }
        val current = remote
        if (current != null && current.peerId == state.peerId &&
            current.role == state.role
        ) {
            return // 已在尝试/已连通/已回退,本会话内不重试
        }
        stopRemoteLocked("会话切换")
        val session = RemoteSession(
            state.peerId, state.role, System.currentTimeMillis(),
        )
        remote = session
        scope.launch { startRemotePeer(session) }
    }

    private fun startRemotePeer(session: RemoteSession) {
        val iceServers = fetchIceServers("远控")
        val config = if (session.role == "host") {
            LlRtcPeer.Config(
                iceServers = iceServers,
                sendVideoCodec = LlRtcPeer.CODEC_H264,
                recvVideo = false,
                dataChannels = true,
            )
        } else {
            LlRtcPeer.Config(
                iceServers = iceServers,
                sendVideoCodec = LlRtcPeer.CODEC_NONE,
                recvVideo = true,
                dataChannels = true,
                decodeVp8 = true,
            )
        }
        val peer = try {
            LlRtcPeer.create(config, remoteListener(session))
        } catch (e: Exception) {
            fallbackRemote(session, "WebRTC 不可用:${e.message}")
            return
        }
        synchronized(this) {
            if (remote !== session) {
                peer.close()
                return
            }
            session.peer = peer
        }
        _remoteStatus.value = if (session.role == "host") {
            "WebRTC 建连中(被控发 offer)…"
        } else {
            "WebRTC 建连中(等待对方 offer)…"
        }
        host.log("远控 WebRTC 建连中(role=${session.role})")
        // 8 秒未真连通回退 JPEG。
        session.watchdog = scope.launch {
            delay(CONNECT_TIMEOUT_MS)
            if (remote === session && !session.connected &&
                !session.fallback
            ) {
                fallbackRemote(
                    session,
                    "8 秒内未连通(ICE 候选不通或对端未响应)",
                )
            }
        }
        if (session.role == "host") {
            scope.launch {
                val offer = runCatching { peer.createOffer() }
                    .getOrElse {
                        fallbackRemote(session, "createOffer 失败:${it.message}")
                        return@launch
                    }
                sendRemoteSignalWithRetry(
                    session, "remote.webrtcOffer",
                    JSONObject().put("sdp", offer),
                )
            }
        }
        // 补放 PC 建好前到达的信令。
        val pending = synchronized(pendingRemoteSignals) {
            val copy = pendingRemoteSignals.toList()
            pendingRemoteSignals.clear()
            copy
        }
        for (event in pending) {
            if (event.optString("peerId") == session.peerId) {
                handleRemoteSignal(event)
            }
        }
    }

    private fun remoteListener(session: RemoteSession) =
        object : LlRtcPeer.Listener {
            override fun onEvent(eventJson: String) {
                val event = runCatching { JSONObject(eventJson) }
                    .getOrNull() ?: return
                when (event.optString("type")) {
                    "iceCandidate" -> {
                        val candidate = event.optString("candidate")
                        if (candidate.isEmpty()) return
                        scope.launch {
                            sendRemoteSignalWithRetry(
                                session, "remote.webrtcIce",
                                JSONObject()
                                    .put("candidate", candidate)
                                    .put(
                                        "sdpMid",
                                        event.optString("sdpMid")
                                            .ifEmpty { JSONObject.NULL },
                                    )
                                    .put(
                                        "sdpMLineIndex",
                                        event.optInt("sdpMLineIndex", 0),
                                    ),
                            )
                        }
                    }
                    "iceComplete" -> scope.launch {
                        sendRemoteSignalWithRetry(
                            session, "remote.webrtcIceComplete", JSONObject(),
                        )
                    }
                    "connectionState" -> onRemoteConnectionState(
                        session, event.optString("state"),
                    )
                    "dataChannel" -> onRemoteDataChannel(session, event)
                    "track" -> host.log(
                        "远控 WebRTC 收到远端轨道:" +
                            event.optString("kind", "video") +
                            "/" + event.optString("codec", "?"),
                    )
                    "error" -> host.log(
                        "远控 WebRTC 提示:" + event.optString("message"),
                    )
                    else -> Log.d(TAG, "远控 PC 事件:$eventJson")
                }
            }

            override fun onMedia(
                kind: Int, codec: Int, data: ByteArray,
                width: Int, height: Int,
            ) {
                if (remote !== session || session.fallback) return
                when (kind) {
                    LlRtcPeer.MEDIA_ENCODED -> {
                        if (codec != LlRtcPeer.CODEC_ID_H264) {
                            // VP8/VP9 样本后紧随 I420(decodeVp8);
                            // 样本本身丢弃等 I420,libvpx 缺失时
                            // 无 I420,8 秒无画面看门狗回退。
                            return
                        }
                        markRemoteVideo(session)
                        feedRemoteDecoder(data)
                    }
                    LlRtcPeer.MEDIA_I420 -> {
                        markRemoteVideo(session)
                        _remoteVideoSize.value = width to height
                        i420ToBitmap(data, width, height)?.let {
                            _remoteBitmap.value = it
                        }
                    }
                    else -> Unit
                }
            }
        }

    private fun markRemoteVideo(session: RemoteSession) {
        if (!session.gotVideo) {
            session.gotVideo = true
            _remoteStatus.value = "WebRTC 已连通 · 画面传输中"
            host.log("远控 WebRTC 首帧到达,停 JPEG 拉帧")
        }
    }

    private fun onRemoteConnectionState(session: RemoteSession, state: String) {
        if (remote !== session) return
        host.log("远控 WebRTC 连接状态:$state")
        when (state) {
            "connected", "completed" -> {
                session.disconnectGrace?.cancel()
                if (!session.connected) {
                    session.connected = true
                    session.watchdog?.cancel()
                    _remoteStatus.value = if (session.role == "host") {
                        "WebRTC 已连通 · H264 硬编传输中"
                    } else {
                        "WebRTC 已连通 · 等待首帧画面…"
                    }
                    session.encoder?.requestKeyframe()
                    // 主控视频看门狗:连通但 8 秒无画面
                    // (对端编码/协商问题)回退 JPEG。
                    if (session.role == "controller") {
                        scope.launch {
                            delay(CONNECT_TIMEOUT_MS)
                            if (remote === session && session.connected &&
                                !session.gotVideo && !session.fallback
                            ) {
                                fallbackRemote(
                                    session,
                                    "WebRTC 已连通但 8 秒无画面帧",
                                )
                            }
                        }
                    }
                }
            }
            "disconnected" -> {
                if (session.connected && !session.fallback) {
                    session.disconnectGrace?.cancel()
                    session.disconnectGrace = scope.launch {
                        delay(DISCONNECT_GRACE_MS)
                        if (remote === session && !session.fallback) {
                            fallbackRemote(
                                session, "WebRTC 连接中断(disconnected)",
                            )
                        }
                    }
                }
            }
            "failed", "closed" -> {
                if (!session.fallback && remote === session) {
                    fallbackRemote(session, "WebRTC 连接$state")
                }
            }
            else -> Unit
        }
    }

    private fun onRemoteDataChannel(session: RemoteSession, event: JSONObject) {
        val label = event.optString("label")
        val data = runCatching {
            Base64.decode(event.optString("dataBase64"), Base64.DEFAULT)
        }.getOrNull() ?: return
        when (label) {
            INPUT_LABEL, POINTER_LABEL -> {
                val input = runCatching {
                    JSONObject(String(data, Charsets.UTF_8))
                }.getOrNull()
                if (input == null) {
                    host.log("DataChannel 输入事件解析失败,已丢弃")
                    return
                }
                if (session.role != "host") return
                if (input.optString("kind") == "fallbackRequest") {
                    // 主控解不了 H264(如 Linux Qt):恢复
                    // JPEG 上行,WebRTC 输入通道保留。
                    session.jpegResumeRequested = true
                    _remoteStatus.value =
                        "对方要求回退 JPEG 画面(WebRTC 输入通道保留)"
                    host.log("主控要求回退 JPEG 画面,已恢复 JPEG 上行")
                    return
                }
                host.injectInput(input)
            }
            FALLBACK_LABEL -> {
                // 主控解不了本机编码要求恢复 JPEG:被控恢复
                // JPEG 上行,WebRTC 保留(输入仍可走 DC)。
                session.jpegResumeRequested = true
                _remoteStatus.value =
                    "对方要求回退 JPEG 画面(WebRTC 输入通道保留)"
                host.log("主控要求回退 JPEG 画面,已恢复 JPEG 上行")
            }
            else -> Log.d(TAG, "远控 DataChannel 未知 label=$label")
        }
    }

    /** remoteWebRtc* 事件入口(pollEvents 分发)。 */
    fun handleRemoteSignal(event: JSONObject) {
        val type = event.optString("type")
        if (type == "remoteWebRtcDropped") {
            host.log(
                "远控 WebRTC 信令被内核丢弃:" +
                    event.optString("message", "原因未知"),
            )
            return
        }
        val session = remote
        if (session == null || session.peer == null ||
            session.peerId != event.optString("peerId")
        ) {
            // PC 还没建好/状态还没刷新:排队待 startRemotePeer
            // 补放,上限防旧会话信令堆积。
            synchronized(pendingRemoteSignals) {
                if (pendingRemoteSignals.size < 64) {
                    pendingRemoteSignals.add(event)
                }
            }
            return
        }
        if (session.fallback) return
        val peer = session.peer ?: return
        scope.launch {
            try {
                when (type) {
                    "remoteWebRtcOffer" -> {
                        if (session.role != "controller") return@launch
                        peer.setRemoteDescription(
                            event.optString("sdp"), isOffer = true,
                        )
                        val answer = peer.createAnswer()
                        sendRemoteSignalWithRetry(
                            session, "remote.webrtcAnswer",
                            JSONObject().put("sdp", answer),
                        )
                    }
                    "remoteWebRtcAnswer" -> {
                        if (session.role != "host") return@launch
                        peer.setRemoteDescription(
                            event.optString("sdp"), isOffer = false,
                        )
                    }
                    "remoteWebRtcIce" -> peer.addIceCandidate(
                        event.optString("candidate"),
                        event.optString("sdpMid").ifEmpty { null },
                        event.optInt("sdpMLineIndex", 0),
                    )
                    "remoteWebRtcIceComplete" -> Unit
                    "remoteWebRtcBye" -> {
                        if (!session.fallback) {
                            fallbackRemote(
                                session,
                                "对方已关闭 WebRTC" +
                                    event.optString("reason")
                                        .ifEmpty { "" }
                                        .let { if (it.isEmpty()) "" else ":$it" },
                                sendBye = false,
                            )
                        }
                    }
                }
            } catch (e: Exception) {
                fallbackRemote(session, "WebRTC 信令处理失败:${e.message}")
            }
        }
    }

    private suspend fun sendRemoteSignalWithRetry(
        session: RemoteSession, method: String, fields: JSONObject,
    ) {
        // 会话刚建立时 facade 可能还没认活动会话,短重试;
        // 仍失败如实日志,8 秒看门狗会触发回退。
        var lastError: String? = null
        repeat(6) { attempt ->
            if (remote !== session || session.fallback) return
            try {
                host.facadeCall(method, fields)
                return
            } catch (e: Exception) {
                lastError = e.message
                if (attempt < 5) delay(500)
            }
        }
        host.log("远控 WebRTC 信令 $method 未发出:$lastError")
    }

    private fun fallbackRemote(
        session: RemoteSession, reason: String, sendBye: Boolean = true,
    ) {
        synchronized(this) {
            if (remote !== session || session.fallback) return
            session.fallback = true
            session.connected = false
        }
        session.watchdog?.cancel()
        session.disconnectGrace?.cancel()
        session.encoder?.stop()
        session.encoder = null
        stopRemoteDecoder()
        _remoteBitmap.value = null
        _remoteStatus.value = "WebRTC 未连通:$reason · 已回退 JPEG 帧通道"
        host.log("远控 WebRTC 回退 JPEG:$reason")
        host.notice("WebRTC 未连通,已回退 JPEG 画面:$reason")
        scope.launch {
            if (sendBye) {
                runCatching {
                    host.facadeCall(
                        "remote.webrtcBye",
                        JSONObject().put("reason", reason),
                    )
                }
            }
            session.peer?.close()
            session.peer = null
        }
    }

    @Synchronized
    private fun stopRemoteLocked(reason: String) {
        val session = remote ?: return
        remote = null
        session.watchdog?.cancel()
        session.disconnectGrace?.cancel()
        session.encoder?.stop()
        stopRemoteDecoder()
        _remoteBitmap.value = null
        _remoteVideoSize.value = null
        if (_remoteStatus.value.isNotEmpty() &&
            !_remoteStatus.value.startsWith("公网")
        ) {
            _remoteStatus.value = ""
        }
        scope.launch { session.peer?.close() }
        Log.d(TAG, "远控 WebRTC 会话停止:$reason")
    }

    /** 会话结束/断开时由 repository 调用。 */
    fun stopRemote(reason: String) {
        synchronized(this) { stopRemoteLocked(reason) }
        synchronized(pendingRemoteSignals) { pendingRemoteSignals.clear() }
    }

    /**
     * 被控截屏 Bitmap 出口(ScreenCaptureService 每帧调用,
     * JPEG 编码前):WebRTC 尝试/连通期间喂 H264 硬编。
     * 返回是否已消费(仅诊断用)。
     */
    fun onCaptureBitmap(bitmap: Bitmap, width: Int, height: Int): Boolean {
        val session = remote ?: return false
        if (session.role != "host" || session.fallback ||
            session.jpegResumeRequested
        ) {
            return false
        }
        val peer = session.peer ?: return false
        var encoder = session.encoder
        if (encoder == null || session.encoderSize != (width to height)) {
            encoder?.stop()
            val fps = host.captureFps().coerceIn(5, 30)
            val created = H264Encoder(
                width = width,
                height = height,
                fps = fps,
                bitrateBps = bitrateFor(width, height, fps),
                keyframeIntervalSec = 1,
                onSample = { data, _ ->
                    peer.sendVideo(
                        LlRtcPeer.CODEC_ID_H264, data, 1000 / fps,
                    )
                },
                onError = { error ->
                    fallbackRemote(session, error)
                },
            )
            val error = created.start()
            if (error != null) {
                fallbackRemote(session, error)
                return false
            }
            session.encoder = created
            session.encoderSize = width to height
            encoder = created
            host.log(
                "远控 H264 硬编启动:${width}x$height@${fps}fps · " +
                    "${bitrateFor(width, height, fps) / 1000}kbps",
            )
        }
        return encoder.drawBitmap(bitmap)
    }

    /**
     * 主控输入优先 DataChannel;返回 true=已走 DC,
     * false=调用方回退 remote.sendInput。
     */
    fun sendRemoteInput(event: JSONObject): Boolean {
        val session = remote ?: return false
        if (session.role != "controller" || !session.connected ||
            session.fallback
        ) {
            return false
        }
        val peer = session.peer ?: return false
        // pointerMove 走无序 ll-pointer(丢旧帧无妨),
        // 其余可靠有序 ll-input。
        val label = if (event.optString("kind") == "pointerMove") {
            POINTER_LABEL
        } else {
            INPUT_LABEL
        }
        return peer.sendData(
            label, event.toString().toByteArray(Charsets.UTF_8),
        )
    }

    fun attachRemoteSurface(surface: Surface) {
        remoteSurface = surface
        ensureRemoteDecoder()
        pendingRemoteKeyframe?.let { keyframe ->
            pendingRemoteKeyframe = null
            remoteDecoder?.feed(keyframe)
        }
    }

    fun detachRemoteSurface(surface: Surface) {
        if (remoteSurface === surface) {
            remoteSurface = null
            stopRemoteDecoder()
        }
    }

    private fun ensureRemoteDecoder() {
        if (remoteDecoder != null) return
        val surface = remoteSurface ?: return
        val decoder = H264Decoder(
            surface = surface,
            nominalWidth = ScreenCaptureService.captureWidth
                .takeIf { it > 0 } ?: 1280,
            nominalHeight = ScreenCaptureService.captureHeight
                .takeIf { it > 0 } ?: 720,
            onSizeChanged = { w, h -> _remoteVideoSize.value = w to h },
            onError = { error ->
                val session = remote
                if (session != null && !session.fallback) {
                    fallbackRemote(session, error)
                }
            },
        )
        val error = decoder.start()
        if (error != null) {
            val session = remote
            if (session != null && !session.fallback) {
                fallbackRemote(session, error)
            } else {
                host.log(error)
            }
            return
        }
        remoteDecoder = decoder
    }

    private fun feedRemoteDecoder(data: ByteArray) {
        val decoder = remoteDecoder
        if (decoder == null) {
            // Surface 还没挂上(UI 未打开):留最近关键帧,
            // 挂上后先喂它尽快出画。
            if (H264Encoder.containsNalType(data, 5) ||
                H264Encoder.containsNalType(data, 7)
            ) {
                pendingRemoteKeyframe = data
            }
            ensureRemoteDecoder()
            remoteDecoder?.feed(data)
            return
        }
        decoder.feed(data)
    }

    private fun stopRemoteDecoder() {
        remoteDecoder?.stop()
        remoteDecoder = null
        pendingRemoteKeyframe = null
    }

    // ---- 通话会话 ----

    private class CallSession(
        val generation: Long,
        val peerId: String,
        val startedAtMs: Long,
    ) {
        @Volatile var peer: LlRtcPeer? = null
        @Volatile var connected = false
        @Volatile var mediaFallback = false
        @Volatile var encoder: H264Encoder? = null
        @Volatile var encoderSize: Pair<Int, Int>? = null
        var watchdog: Job? = null
    }

    @Volatile
    private var call: CallSession? = null

    @Volatile
    private var callCameraOff = false

    @Volatile
    private var callSurface: Surface? = null
    @Volatile
    private var callDecoder: H264Decoder? = null
    @Volatile
    private var pendingCallKeyframe: ByteArray? = null

    fun callWebRtcConnected(): Boolean =
        call?.let { it.connected && !it.mediaFallback } ?: false

    /** 随 call.state 同步: idle 全停,摄像头开关同步编码器。 */
    @Synchronized
    fun syncCall(state: CallStateInfo) {
        callCameraOff = state.cameraOff
        if (state.state == "idle" || state.state == "ended") {
            stopCallLocked("通话结束")
        }
    }

    /** call.* outcome 里的 actions(拨打/接听的直接返回)。 */
    fun handleCallOutcome(outcome: JSONObject) {
        val actions = outcome.optJSONArray("actions") ?: return
        handleCallActions(actions)
    }

    /** callActions 事件 / outcome.actions 统一入口。 */
    fun handleCallActions(actions: JSONArray) {
        for (i in 0 until actions.length()) {
            val action = actions.optJSONObject(i) ?: continue
            if (action.optString("purpose", "call") != "call") continue
            val generation = action.optLong("generation", -1)
            when (action.optString("type")) {
                "createPeerConnection" -> startCallPeer(
                    generation, action.optString("peerId"),
                )
                "closePeerConnection" -> synchronized(this) {
                    if (call?.generation == generation) {
                        stopCallLocked("内核要求关闭 PC")
                    }
                }
                "createOffer" -> scope.launch {
                    val session = callForGeneration(generation)
                        ?: return@launch
                    val peer = awaitCallPeer(session) ?: return@launch
                    runCatching { peer.createOffer() }
                        .onSuccess { sdp ->
                            reportCallSignal(
                                "call.localOffer", generation,
                                JSONObject().put("sdp", sdp),
                            )
                        }
                        .onFailure {
                            host.log("通话 createOffer 失败:${it.message}")
                            fallbackCallMedia(session, "createOffer 失败")
                        }
                }
                "createAnswer" -> scope.launch {
                    val session = callForGeneration(generation)
                        ?: return@launch
                    val peer = awaitCallPeer(session) ?: return@launch
                    runCatching { peer.createAnswer() }
                        .onSuccess { sdp ->
                            reportCallSignal(
                                "call.localAnswer", generation,
                                JSONObject().put("sdp", sdp),
                            )
                        }
                        .onFailure {
                            host.log("通话 createAnswer 失败:${it.message}")
                            fallbackCallMedia(session, "createAnswer 失败")
                        }
                }
                "setRemoteDescription" -> scope.launch {
                    val session = callForGeneration(generation)
                        ?: return@launch
                    val peer = awaitCallPeer(session) ?: return@launch
                    runCatching {
                        peer.setRemoteDescription(
                            action.optString("sdp"),
                            isOffer = action.optString("kind") == "offer",
                        )
                    }.onFailure {
                        host.log(
                            "通话 setRemoteDescription 失败:${it.message}",
                        )
                        fallbackCallMedia(session, "远端 SDP 设置失败")
                    }
                }
                "addIceCandidate" -> {
                    val session = callForGeneration(generation) ?: continue
                    scope.launch {
                        val peer = awaitCallPeer(session) ?: return@launch
                        peer.addIceCandidate(
                            action.optString("candidate"),
                            action.optString("sdpMid").ifEmpty { null },
                            action.optInt("sdpMLineIndex", 0),
                        )
                    }
                }
                "createDataChannel", "closeDataChannel" ->
                    Log.d(TAG, "通话 DataChannel 动作忽略(通话不用 DC)")
                else -> Log.d(
                    TAG, "未知 callAction:${action.optString("type")}",
                )
            }
        }
    }

    @Synchronized
    private fun callForGeneration(generation: Long): CallSession? {
        val session = call ?: return null
        return if (session.generation == generation) session else null
    }

    /** PC 异步创建中时等它就绪(动作可能紧跟 createPC 到达)。 */
    private suspend fun awaitCallPeer(session: CallSession): LlRtcPeer? {
        repeat(40) {
            session.peer?.let { return it }
            if (call !== session) return null
            delay(100)
        }
        host.log("通话 PC 创建超时,信令动作已丢弃")
        return null
    }

    @Synchronized
    private fun startCallPeer(generation: Long, peerId: String) {
        if (generation < 0) return
        val current = call
        if (current != null && current.generation == generation) return
        stopCallLocked("通话 PC 切换")
        val session = CallSession(
            generation, peerId, System.currentTimeMillis(),
        )
        // 接管摄像头先备好的编码器。
        session.encoder = pendingCallEncoder
        session.encoderSize = pendingCallEncoderSize
        pendingCallEncoder = null
        pendingCallEncoderSize = null
        call = session
        scope.launch {
            val iceServers = fetchIceServers("通话")
            val peer = try {
                LlRtcPeer.create(
                    LlRtcPeer.Config(
                        iceServers = iceServers,
                        sendVideoCodec = LlRtcPeer.CODEC_H264,
                        recvVideo = true,
                        sendAudio = true,
                        recvAudio = true,
                        dataChannels = false,
                        decodeVp8 = true,
                    ),
                    callListener(session),
                )
            } catch (e: Exception) {
                fallbackCallMedia(session, "WebRTC 不可用:${e.message}")
                return@launch
            }
            synchronized(this@WebRtcSessionManager) {
                if (call !== session) {
                    peer.close()
                    return@launch
                }
                session.peer = peer
            }
            _callStatus.value = "WebRTC 建连中…"
            host.log("通话 WebRTC 建连中(generation=$generation)")
            session.watchdog = scope.launch {
                delay(CONNECT_TIMEOUT_MS)
                if (call === session && !session.connected &&
                    !session.mediaFallback
                ) {
                    fallbackCallMedia(
                        session, "8 秒内未连通,媒体走帧通道",
                    )
                }
            }
        }
    }

    private fun callListener(session: CallSession) =
        object : LlRtcPeer.Listener {
            override fun onEvent(eventJson: String) {
                val event = runCatching { JSONObject(eventJson) }
                    .getOrNull() ?: return
                when (event.optString("type")) {
                    "iceCandidate" -> {
                        val candidate = event.optString("candidate")
                        if (candidate.isEmpty()) return
                        scope.launch {
                            reportCallSignal(
                                "call.localCandidate", session.generation,
                                JSONObject()
                                    .put("candidate", candidate)
                                    .put(
                                        "sdpMid",
                                        event.optString("sdpMid"),
                                    )
                                    .put(
                                        "sdpMLineIndex",
                                        event.optInt("sdpMLineIndex", 0),
                                    ),
                            )
                        }
                    }
                    "iceComplete" -> scope.launch {
                        reportCallSignal(
                            "call.localCandidate", session.generation,
                            JSONObject()
                                .put("candidate", "")
                                .put("sdpMid", "")
                                .put("sdpMLineIndex", 0),
                        )
                    }
                    "connectionState" -> onCallConnectionState(
                        session, event.optString("state"),
                    )
                    "track" -> host.log(
                        "通话 WebRTC 收到远端轨道:" +
                            event.optString("kind", "video") +
                            "/" + event.optString("codec", "?"),
                    )
                    "error" -> host.log(
                        "通话 WebRTC 提示:" + event.optString("message"),
                    )
                    else -> Log.d(TAG, "通话 PC 事件:$eventJson")
                }
            }

            override fun onMedia(
                kind: Int, codec: Int, data: ByteArray,
                width: Int, height: Int,
            ) {
                if (call !== session) return
                when (kind) {
                    LlRtcPeer.MEDIA_AUDIO_PCM16 ->
                        host.onCallRemoteAudio(data)
                    LlRtcPeer.MEDIA_ENCODED -> {
                        if (codec != LlRtcPeer.CODEC_ID_H264) {
                            // VP8/VP9 等紧随的 I420 帧,样本丢弃。
                            return
                        }
                        feedCallDecoder(data)
                    }
                    LlRtcPeer.MEDIA_I420 -> {
                        _callVideoSize.value = width to height
                        i420ToBitmap(data, width, height)?.let {
                            _callBitmap.value = it
                        }
                    }
                    else -> Unit
                }
            }
        }

    private fun onCallConnectionState(session: CallSession, state: String) {
        if (call !== session) return
        host.log("通话 WebRTC 连接状态:$state")
        // 如实回报内核 ICE 状态机(重连/结束由内核裁决)。
        scope.launch {
            reportCallSignal(
                "call.iceState", session.generation,
                JSONObject().put(
                    "state",
                    if (state == "connecting") "checking" else state,
                ),
            )
        }
        when (state) {
            "connected", "completed" -> {
                if (!session.connected || session.mediaFallback) {
                    session.connected = true
                    session.mediaFallback = false
                    session.watchdog?.cancel()
                    _callStatus.value = "WebRTC 已连通 · 音视频传输中"
                    session.encoder?.requestKeyframe()
                }
            }
            "failed" -> fallbackCallMedia(session, "WebRTC 连接失败")
            "disconnected" -> {
                scope.launch {
                    delay(DISCONNECT_GRACE_MS)
                    if (call === session && session.connected) {
                        // 仍未恢复:媒体切回帧通道,PC 保留待重连。
                        session.connected = false
                        fallbackCallMedia(session, "WebRTC 连接中断")
                    }
                }
            }
            else -> Unit
        }
    }

    private fun reportCallSignal(
        method: String, generation: Long, fields: JSONObject,
    ) {
        try {
            val outcome = host.facadeCall(
                method, fields.put("generation", generation),
            )
            // 回报可能带回新 actions(如 ICE restart 的
            // createOffer),继续执行不丢。
            handleCallOutcome(outcome)
        } catch (e: Exception) {
            host.log("通话信令 $method 未发出:${e.message}")
        }
    }

    private fun fallbackCallMedia(session: CallSession, reason: String) {
        synchronized(this) {
            if (call !== session || session.mediaFallback) return
            session.mediaFallback = true
            session.connected = false
        }
        session.watchdog?.cancel()
        _callStatus.value = "WebRTC 未连通:$reason · 媒体走 JPEG/PCM 帧通道"
        host.log("通话 WebRTC 媒体回退帧通道:$reason")
        // PC 不关:迟到连通时 onCallConnectionState 切回。
    }

    @Synchronized
    private fun stopCallLocked(reason: String) {
        val session = call
        if (session == null) {
            pendingCallEncoder?.stop()
            pendingCallEncoder = null
            pendingCallEncoderSize = null
            return
        }
        call = null
        session.watchdog?.cancel()
        session.encoder?.stop()
        stopCallDecoder()
        _callBitmap.value = null
        _callVideoSize.value = null
        _callStatus.value = ""
        scope.launch { session.peer?.close() }
        Log.d(TAG, "通话 WebRTC 会话停止:$reason")
    }

    fun stopCall(reason: String) {
        synchronized(this) { stopCallLocked(reason) }
    }

    /**
     * 通话摄像头编码器 Surface(Camera2 采集目标)。
     * CallMediaController 建会话前调用;尺寸变化重建。
     * 返回 null=硬编不可用,摄像头只走 JPEG。
     */
    // PC 动作未到时先备好的编码器(摄像头先于信令启动),
    // startCallPeer 时由会话接管。
    @Volatile
    private var pendingCallEncoder: H264Encoder? = null
    @Volatile
    private var pendingCallEncoderSize: Pair<Int, Int>? = null

    @Synchronized
    fun prepareCallEncoder(width: Int, height: Int): Surface? {
        val session = call
        val existing = session?.encoder ?: pendingCallEncoder
        val existingSize = session?.encoderSize ?: pendingCallEncoderSize
        if (existing != null && existingSize == (width to height)) {
            return existing.inputSurface
        }
        existing?.stop()
        val fps = 15
        val encoder = H264Encoder(
            width = width,
            height = height,
            fps = fps,
            bitrateBps = bitrateFor(width, height, fps),
            keyframeIntervalSec = 2,
            onSample = { data, _ ->
                if (!callCameraOff && callWebRtcConnected()) {
                    call?.peer?.sendVideo(
                        LlRtcPeer.CODEC_ID_H264, data, 1000 / fps,
                    )
                }
            },
            onError = { error ->
                host.log("$error,通话视频回退 JPEG")
                call?.let { fallbackCallMedia(it, "H264 硬编出错") }
            },
        )
        val error = encoder.start()
        if (error != null) {
            host.log("$error,通话视频走 JPEG")
            if (session != null) {
                session.encoder = null
                session.encoderSize = null
            } else {
                pendingCallEncoder = null
                pendingCallEncoderSize = null
            }
            return null
        }
        if (session != null) {
            session.encoder = encoder
            session.encoderSize = width to height
        } else {
            pendingCallEncoder = encoder
            pendingCallEncoderSize = width to height
        }
        return encoder.inputSurface
    }

    /** 麦克风 PCM 上行;true=已走 WebRTC,false=走帧通道。 */
    fun sendCallAudio(pcm16Le: ByteArray): Boolean {
        if (!callWebRtcConnected()) return false
        return call?.peer?.sendAudioPcm16(pcm16Le) ?: false
    }

    fun attachCallSurface(surface: Surface) {
        callSurface = surface
        ensureCallDecoder()
        pendingCallKeyframe?.let { keyframe ->
            pendingCallKeyframe = null
            callDecoder?.feed(keyframe)
        }
    }

    fun detachCallSurface(surface: Surface) {
        if (callSurface === surface) {
            callSurface = null
            stopCallDecoder()
        }
    }

    private fun ensureCallDecoder() {
        if (callDecoder != null) return
        val surface = callSurface ?: return
        val decoder = H264Decoder(
            surface = surface,
            nominalWidth = 640,
            nominalHeight = 480,
            onSizeChanged = { w, h -> _callVideoSize.value = w to h },
            onError = { error ->
                host.log("$error,通话视频回退 JPEG")
                call?.let { fallbackCallMedia(it, "H264 硬解出错") }
            },
        )
        val error = decoder.start()
        if (error != null) {
            host.log("$error,通话视频走 JPEG")
            call?.let { fallbackCallMedia(it, "H264 硬解不可用") }
            return
        }
        callDecoder = decoder
    }

    private fun feedCallDecoder(data: ByteArray) {
        val decoder = callDecoder
        if (decoder == null) {
            if (H264Encoder.containsNalType(data, 5) ||
                H264Encoder.containsNalType(data, 7)
            ) {
                pendingCallKeyframe = data
            }
            ensureCallDecoder()
            callDecoder?.feed(data)
            return
        }
        decoder.feed(data)
    }

    private fun stopCallDecoder() {
        callDecoder?.stop()
        callDecoder = null
        pendingCallKeyframe = null
    }

    // ---- 共用 ----

    /**
     * facade webrtc.iceServers(B 路):形状防御式解析
     * ({iceServers:[...]} / {result:{iceServers}} /
     * {servers:[...]});取不到空数组 + 如实日志。
     */
    private fun fetchIceServers(scene: String): JSONArray {
        val outcome = try {
            host.facadeCall("webrtc.iceServers", JSONObject())
        } catch (e: Exception) {
            host.log(
                "$scene ICE 服务器取不到(${e.message})," +
                    "以空数组建连(仅 host 候选,公网可能连不通)",
            )
            return JSONArray()
        }
        val servers = outcome.optJSONArray("iceServers")
            ?: outcome.optJSONObject("result")?.optJSONArray("iceServers")
            ?: outcome.optJSONArray("servers")
            ?: JSONArray()
        if (servers.length() == 0) {
            host.log(
                "$scene ICE 服务器为空,以空数组建连" +
                    "(仅 host 候选,公网可能连不通)",
            )
        } else {
            host.log("$scene ICE 服务器 ${servers.length()} 组")
        }
        return servers
    }

    companion object {
        private const val TAG = "WebRtcSessions"
        private const val CONNECT_TIMEOUT_MS = 8_000L
        private const val DISCONNECT_GRACE_MS = 3_000L
        private const val INPUT_LABEL = "ll-input"
        private const val POINTER_LABEL = "ll-pointer"
        private const val FALLBACK_LABEL = "fallback"

        /** 码率粗估:0.12 bit/像素/帧,夹在 300kbps..4Mbps。 */
        fun bitrateFor(width: Int, height: Int, fps: Int): Int =
            (width.toLong() * height * fps * 12 / 100)
                .coerceIn(300_000, 4_000_000).toInt()
    }
}
