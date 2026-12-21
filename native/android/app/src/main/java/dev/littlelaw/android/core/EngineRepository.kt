package dev.littlelaw.android.core

import android.content.Context
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.provider.OpenableColumns
import dev.littlelaw.android.remote.KeepAliveService
import dev.littlelaw.android.remote.RemoteGate
import dev.littlelaw.android.remote.RemoteInvite
import dev.littlelaw.android.media.CallMediaController
import dev.littlelaw.android.remote.RemoteSessionController
import dev.littlelaw.android.webrtc.WebRtcSessionManager
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** 本机身份(engine.info 的子集)。 */
data class SelfInfo(
    val deviceId: String,
    val deviceName: String,
    val deviceModel: String,
    val fingerprint: String,
    val abiVersion: Int,
    val dataDir: String = "",
    val vaultEnabled: Boolean = false,
)

/** 已配对设备(store.allPeers 的子集;不带 token 进界面层)。 */
data class PeerInfo(
    val deviceId: String,
    val deviceName: String,
    val platform: String,
    val deviceModel: String = "",
    val certFingerprint: String = "",
    val isSelf: Boolean,
    val lastHost: String = "",
    val lastPort: Int = 0,
    val pairedAtMs: Long = 0,
    val lastSeenMs: Long,
    /** sync.linkKind 真状态:direct/mailbox/offline。 */
    val linkKind: String = "offline",
    /** 内核契约连接模式:lan/p2p/relay/offline(peer.route)。 */
    val route: String = "",
    /** 内核给的模式文案(peer.routeLabel),优先原样展示。 */
    val routeLabel: String = "",
    /** pairing.pinFor 安全码原文 6 位,无则空。 */
    val safetyCode: String = "",
) {
    val displayName: String
        get() = deviceName.ifEmpty { deviceId.take(8) + "…" }
    /** 有效模式:route 缺失(旧内核)时由 linkKind 兜底推导。 */
    val effectiveRoute: String
        get() = route.ifEmpty {
            when (linkKind) {
                "direct" -> "lan"
                "mailbox" -> "relay"
                else -> "offline"
            }
        }
    val online: Boolean
        get() = effectiveRoute != "offline" ||
            linkKind == "direct" || linkKind == "mailbox"
    /** 连接模式徽标文案:routeLabel 原样优先,否则按 route 映射。 */
    val routeText: String
        get() = routeLabel.ifEmpty {
            when (effectiveRoute) {
                "lan" -> "局域网直连"
                "p2p" -> "P2P直连"
                "relay" -> "中继"
                else -> "离线排队"
            }
        }
    val linkText: String get() = routeText
}

/** 局域网发现到的设备(discovery.current 的子集)。 */
data class DiscoveredInfo(
    val deviceId: String,
    val deviceName: String,
    val platform: String = "",
    val deviceModel: String = "",
    val certFingerprint: String = "",
    val host: String,
    val port: Int,
    val lastSeenMs: Long,
) {
    val displayName: String
        get() = deviceName.ifEmpty { deviceId.take(8) + "…" }
}

/** 群组(store.allGroups)。 */
data class GroupInfo(
    val id: String,
    val name: String,
    val memberIds: List<String> = emptyList(),
)

/**
 * 会话列表项:conversationSummaries 摘要 + 命名解析。
 * 无消息的已配对设备/群也补入口(preview「还没有消息」),
 * 与 Qt 壳 loadRealData 口径一致,方便发第一条。
 */
data class ConversationItem(
    val convId: String,
    val name: String,
    val preview: String,
    val atMs: Long,
    val unread: Int,
    val isGroup: Boolean,
    val peerId: String? = null,
    val groupId: String? = null,
) {
    /** sync.markRead 的 convKey:私聊 peerId、群聊 groupId。 */
    val convKey: String get() = groupId ?: peerId ?: ""
}

/**
 * store message 字段子集。kind:0 文本 1 图片 2 文件 3 视频 4 语音
 * 5 系统;sendState:0 已送达 1 发送中 2 失败 3 已入队待投递;
 * fileState:0 无 1 待传输 2 传输中 3 已完成 4 失败。
 */
data class ChatMessage(
    val msgId: String,
    val convId: String,
    val senderId: String,
    val createdAtMs: Long,
    val kind: Int,
    val text: String,
    val fileId: String = "",
    val fileName: String = "",
    val fileSize: Long = -1,
    val filePath: String = "",
    val fileState: Int = 0,
    val durationMs: Long = 0,
    val read: Boolean = false,
    val sendState: Int = 0,
    val edited: Boolean = false,
) {
    val isSystem: Boolean get() = kind == 5
    val isFileLike: Boolean get() = kind in 1..4
}

/** 待处理配对请求(pairing.pendingRequests 的 pending 项)。 */
data class PendingPairRequest(
    val requestId: String,
    val requesterId: String,
    val requesterName: String,
    val requesterPlatform: String = "",
    val pin: String = "",
    val host: String = "",
    val deadlineMs: Long = 0,
) {
    val displayName: String get() = requesterName.ifEmpty { "未知设备" }
}

/** remote.state 的 remote 对象子集。 */
data class RemoteStateInfo(
    val state: String = "idle",
    val role: String = "",
    val peerId: String = "",
    val capability: String = "",
    val pendingPeerName: String = "",
    val pendingSafetyCode: String = "",
    val queuedSignals: Int = 0,
    val transportRouted: Boolean = true,
    /** 会话已授予权限(host/controllerSession.permissions)。 */
    val permInput: Boolean = false,
    val permClipboard: Boolean = false,
    val permFile: Boolean = false,
    val pendingDeadlineMs: Long = 0,
)

/** 待授权协助申请(remoteRequested 事件 / remote.state 回放)。 */
data class RemoteIncoming(
    val peerId: String,
    val peerName: String,
    val safetyCode: String = "",
    val reason: String = "",
    /** 对方申请的权限(requestedPermissions);状态回放时内核
     *  pendingRequest 不带权限,requestedKnown=false,弹窗按
     *  本机默认开关预选并明示。 */
    val requestedInput: Boolean = false,
    val requestedClipboard: Boolean = true,
    val requestedFile: Boolean = true,
    val requestedKnown: Boolean = false,
    val deadlineMs: Long = 0,
)

/** 公网临时协助状态(remote.publicInfo 的 public 对象子集)。 */
data class PublicRemoteInfo(
    val publicId: String = "",
    val aliasConnected: Boolean = false,
    val codeIssued: Boolean = false,
    val codeExpiresMs: Long = 0,
    val requireClickConfirm: Boolean = true,
    val hostState: String = "idle",
)

/**
 * 通话状态(约定 facade call.state -> {call{...}},与 Apple 壳
 * 同名同形;内核尚未提供 call.* 时 state 恒 idle 且 [unavailable]
 * 带内核报错原文,界面如实展示,不假装已拨通)。
 */
data class CallStateInfo(
    /** idle/outgoing/incoming/connecting/active(内核 call.state)。 */
    val state: String = "idle",
    val peerId: String = "",
    val video: Boolean = false,
    val startedAtMs: Long = 0,
    val unavailable: String? = null,
    val muted: Boolean = false,
    val cameraOff: Boolean = false,
    /** 上次结束/失败原因(lastReason:rejected/timeout/…)。 */
    val lastReason: String = "",
    val callId: String = "",
) {
    val inCall: Boolean get() = state != "idle"
}

/** 一帧远控画面(约定 remote.frameLatest -> {frame|null})。 */
data class RemoteFrameInfo(
    val width: Int,
    val height: Int,
    val format: String,
    val dataBase64: String,
    val atMs: Long = 0,
)

/** 扫码/粘贴引导码处理结果;answerBlob 非空表示需对方扫应答码兜底。 */
data class ScanPairOutcome(
    val message: String,
    val answerBlob: String? = null,
)

sealed interface EngineState {
    data object Loading : EngineState
    data class Ready(
        val self: SelfInfo,
        val peers: List<PeerInfo> = emptyList(),
        val groups: List<GroupInfo> = emptyList(),
        val conversations: List<ConversationItem> = emptyList(),
        val discovered: List<DiscoveredInfo> = emptyList(),
        val pendingPairRequests: List<PendingPairRequest> = emptyList(),
        val fileMessages: List<ChatMessage> = emptyList(),
        val fileStatsCount: Long = 0,
        val fileStatsBytes: Long = 0,
        /** fileId -> [doneBytes,totalBytes](transfer progress 事件)。 */
        val transferProgress: Map<String, List<Long>> = emptyMap(),
        val remote: RemoteStateInfo = RemoteStateInfo(),
        val publicRemote: PublicRemoteInfo = PublicRemoteInfo(),
        val remoteLog: List<String> = emptyList(),
        /** 单项拉取失败原因拼接(逐项如实标注,不静默)。 */
        val loadError: String? = null,
        /** transport 运行状态(engine.info),与配置分开如实展示。 */
        val transport: TransportStatus = TransportStatus(),
    ) : EngineState {
        val totalUnread: Int get() = conversations.sumOf { it.unread }
        /** 发现到但未配对的设备(设备页「配对」入口)。 */
        val unpairedDiscovered: List<DiscoveredInfo>
            get() {
                val paired = peers.map { it.deviceId }.toSet()
                return discovered.filter {
                    it.deviceId !in paired && it.deviceId != self.deviceId
                }
            }

        fun peerName(deviceId: String): String {
            if (deviceId == self.deviceId) return self.deviceName
            peers.firstOrNull { it.deviceId == deviceId }
                ?.let { return it.displayName }
            discovered.firstOrNull { it.deviceId == deviceId }
                ?.let { return it.displayName }
            return if (deviceId.isEmpty()) "未知设备" else deviceId.take(8) + "…"
        }
    }

    /** 失败带详细原因直接展示,不吞成「加载失败」。 */
    data class Failed(val detail: String) : EngineState
}

/**
 * 引擎持有者:进程级单例,由 LittleLawApp 创建。
 *
 * 真数据口径与 Qt 壳 loadRealData 一致:store.allPeers +
 * sync.linkKind + pairing.pinFor、store.allGroups、
 * store.conversationSummaries、store.listFileMessages +
 * fileStorageStats、pairing.pendingRequests、discovery.current、
 * remote.state。空库真实空状态,演示数据不默认出现。
 *
 * transport 生命周期:
 * - 启动时从 SharedPreferences 读 [TransportSettings] 传入 engine
 *   create,内核真节点随引擎起停;设置页改配置走
 *   [applyTransportSettings] 持久化 + 重建引擎。
 * - 前台([onForeground]):组播锁、pollEvents 收割、rescanDiscovery
 *   重扫、恢复 drain 循环;事件驱动 refresh(新消息/在线/配对/
 *   发现集合变化),配对/协助请求经 [pairAlert]/[remoteAlert] 弹窗。
 * - 后台([onBackground]):开了后台保活则前台服务常驻;没开则释放
 *   组播锁、停 drain,引擎不关,回前台收割(含 pendingRequests
 *   回放,配对弹窗不丢)。
 */
class EngineRepository(context: Context) {
    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _state = MutableStateFlow<EngineState>(EngineState.Loading)
    val state: StateFlow<EngineState> = _state.asStateFlow()

    private val _transportSettings =
        MutableStateFlow(TransportSettings.load(appContext))
    val transportSettings: StateFlow<TransportSettings> =
        _transportSettings.asStateFlow()

    /** 配对请求弹窗(新请求到达时置位,接受/拒绝后清)。 */
    private val _pairAlert = MutableStateFlow<PendingPairRequest?>(null)
    val pairAlert: StateFlow<PendingPairRequest?> = _pairAlert.asStateFlow()

    /** 协助授权弹窗(remoteRequested 到达时置位)。 */
    private val _remoteAlert = MutableStateFlow<RemoteIncoming?>(null)
    val remoteAlert: StateFlow<RemoteIncoming?> = _remoteAlert.asStateFlow()

    /**
     * 邀请控制预授权(分享我的屏幕邀请对方操作):限时、只认
     * 被邀请设备,对方发来 remote.request 时自动 remote.respond
     * 接受(见 RemoteInvite)。null 表示没有待生效邀请。
     */
    private val _remoteInvite = MutableStateFlow<RemoteInvite?>(null)
    val remoteInvite: StateFlow<RemoteInvite?> =
        _remoteInvite.asStateFlow()

    /** 预授权自动接受进行中的 peerId,防状态回放重复 respond/弹窗。 */
    @Volatile private var remoteInviteRespondingPeerId: String? = null

    /** 一次性提示(配对/发送结果与失败原因),App 层 Snackbar 展示。 */
    private val _notice = MutableStateFlow<String?>(null)
    val notice: StateFlow<String?> = _notice.asStateFlow()

    /** 通话状态(call.state 约定;内核未提供时带 unavailable 原因)。 */
    private val _callState = MutableStateFlow(CallStateInfo())
    val callState: StateFlow<CallStateInfo> = _callState.asStateFlow()

    /** 来电弹窗(callRequested 事件的 peerId;接听/拒绝后清)。 */
    private val _callAlert = MutableStateFlow<String?>(null)
    val callAlert: StateFlow<String?> = _callAlert.asStateFlow()

    /** 协助权限开关(随 remote.request/respond 的 permissions 发出,
     *  与 Qt 壳默认一致:操作关、剪贴板/文件开)。 */
    @Volatile var permInput: Boolean = false
    @Volatile var permClipboard: Boolean = true
    @Volatile var permFile: Boolean = true

    /** 通话媒体采集/播放(AudioRecord/AudioTrack/Camera2)。 */
    val callMedia = CallMediaController(appContext, this)

    /**
     * WebRTC 会话总控(远控/通话 PeerConnection,3.1.0):
     * 信令经 facade 搬运,媒体双发过渡、8 秒未连通回退
     * JPEG/PCM 帧通道。状态文案供远控/通话页展示。
     */
    val webrtc = WebRtcSessionManager(object : WebRtcSessionManager.Host {
        override fun facadeCall(
            method: String, fields: JSONObject,
        ): JSONObject {
            val current = engine
                ?: throw LlCoreException(-102, method, "引擎未启动")
            return current.call(method, fields)
        }

        override fun log(text: String) = appendRemoteLog(text)

        override fun notice(text: String) = showNotice(text)

        override fun injectInput(event: JSONObject) =
            injectRemoteInput(event)

        override fun onCallRemoteAudio(pcm16Le: ByteArray) =
            callMedia.playRemotePcm(pcm16Le)

        override fun captureFps(): Int =
            this@EngineRepository.captureFps
    })

    /** 被控截屏编码参数(主控工具栏 mediaConfigure 同步更新)。 */
    @Volatile var captureMaxWidth: Int = 1280
    @Volatile var captureMaxHeight: Int = 720
    @Volatile var captureFps: Int = 15

    init {
        // 截屏服务帧出口:JPEG 帧直送内核 remote.sendMediaFrame,
        // 内核自动投递给主控(frameLatest jpeg),壳不搬运分片。
        RemoteSessionController.frameSink = { jpeg, w, h, seq ->
            remoteSendMediaFrame(jpeg, w, h, seq)
        }
        // 截屏 Bitmap 先喂 WebRTC H264 硬编;JPEG 是否还需
        // 编码由 WebRTC 连通状态决定(真连通后停 JPEG)。
        RemoteSessionController.bitmapSink = { bitmap, w, h ->
            webrtc.onCaptureBitmap(bitmap, w, h)
        }
        RemoteSessionController.jpegNeeded = {
            webrtc.shouldSendRemoteJpeg()
        }
        RemoteSessionController.onDisconnectRequest = { remoteEnd() }
    }

    @Volatile
    private var engine: LlCore.Engine? = null
    private var pollJob: Job? = null

    @Volatile
    private var foreground = false
    private var foregroundMulticastLock: WifiManager.MulticastLock? = null

    private val shownPairIds = mutableSetOf<String>()
    private val transferProgress = mutableMapOf<String, List<Long>>()
    private val remoteLogLines = mutableListOf<String>()
    @Volatile private var remoteInputLogged = false
    /** DataChannel 拖动起点(pointerDown 记,pointerUp 成 swipe)。 */
    @Volatile private var dragStart: Pair<Float, Float>? = null
    @Volatile private var refreshing = false
    @Volatile private var refreshAgain = false

    fun start() {
        if (engine != null) return
        scope.launch { restartEngine() }
    }

    fun consumeNotice() {
        _notice.value = null
    }

    private fun showNotice(text: String) {
        _notice.value = text
    }

    /**
     * 设置页保存 transport 配置:校验 -> 持久化 -> 重建引擎。
     * 返回 null 表示已应用;否则返回可展示的原因
     * (校验失败不落盘、不动正在运行的引擎)。须在前台调用。
     */
    fun applyTransportSettings(
        settings: TransportSettings,
        onResult: (String?) -> Unit,
    ) {
        val error = settings.validationError()
        if (error != null) {
            onResult(error)
            return
        }
        val normalized = settings.copy(
            rendezvousUrl = settings.normalizedRendezvousUrl,
        )
        normalized.save(appContext)
        _transportSettings.value = normalized
        syncKeepAliveService()
        scope.launch {
            restartEngine()
            withContext(Dispatchers.Main) {
                onResult((_state.value as? EngineState.Failed)?.detail)
            }
        }
    }

    /** 回到前台:组播锁 + 收割事件 + 重扫 + 恢复 drain。 */
    fun onForeground() {
        foreground = true
        syncKeepAliveService()
        acquireForegroundMulticastLock()
        val current = engine ?: return
        scope.launch {
            runCatching { handleEvents(current.call("engine.pollEvents")) }
            runCatching { current.call("engine.rescanDiscovery") }
            refreshInternal()
        }
        startPollLoop()
    }

    /** 进后台:按保活开关决定组播锁与 drain 循环去留(见类注释)。 */
    fun onBackground() {
        foreground = false
        releaseForegroundMulticastLock()
        if (!(_transportSettings.value.keepAliveInBackground &&
                _transportSettings.value.enabled)
        ) {
            pollJob?.cancel()
            pollJob = null
        }
    }

    /** 重建引擎(阻塞调用,须在 IO 线程);同步防启动/保存并发重建。 */
    @Synchronized
    private fun restartEngine() {
        pollJob?.cancel()
        pollJob = null
        engine?.close()
        engine = null
        try {
            val dataDir = File(appContext.filesDir, "littlelaw").apply { mkdirs() }
            val settings = _transportSettings.value
            val config = JSONObject()
                .put("dataDir", dataDir.absolutePath)
                .put("platform", "android")
                .put("deviceName", Build.MODEL ?: "Android")
                .put("deviceModel", "${Build.MANUFACTURER} ${Build.MODEL}".trim())
                .put("grpcPort", TransportSettings.DEFAULT_GRPC_PORT)
                // 保险库只在用户显式开启时加密;默认明文原名。
                .put("useVault", settings.encryptFilesAtRest)
                .put("transport", settings.toJson())
            engine = LlCore.createEngine(config)
            refreshInternal()
            if (foreground || settings.keepAliveInBackground) {
                startPollLoop()
            }
        } catch (e: Exception) {
            _state.value = EngineState.Failed(
                "引擎启动失败:${e.message}\n" +
                    "若为原生库缺失,先执行 native/android/build.sh --core-only 构建 libllcore.so。",
            )
        }
    }

    /**
     * 事件 drain 循环:transport 模式推进在内核维护线程,壳每 500ms
     * engine.pollEvents 收割事件;事件驱动 refresh,每约 5 秒兜底
     * 刷新一次快照(在线/中继中间态也要如实显示)。
     * transport 关闭(sans-IO)时 pollEvents 内核报错,改走
     * engine.tick 推进四状态机,事件形状一致。
     */
    private fun startPollLoop() {
        if (pollJob?.isActive == true) return
        val current = engine ?: return
        pollJob = scope.launch {
            var rounds = 0
            while (isActive) {
                // 通话/远控媒体帧经 pollEvents 到达:会话期间
                // 50ms drain,否则音频帧被 500ms 批量卡顿;
                // 平时 500ms 省电。全量 refresh 仍按轮次节流。
                val mediaActive = _callState.value.state in
                    setOf("connecting", "active") ||
                    (_state.value as? EngineState.Ready)
                        ?.remote?.state == "active"
                delay(if (mediaActive) 50 else 500)
                if (engine !== current) break
                val outcome = runCatching {
                    current.call("engine.pollEvents")
                }.getOrElse {
                    runCatching { current.call("engine.tick") }.getOrNull()
                }
                rounds++
                val relevant = outcome?.let { handleEvents(it) } ?: false
                if (relevant || rounds % (if (mediaActive) 100 else 10) == 0) {
                    refreshInternal()
                }
            }
        }
    }

    /**
     * 处理 outcome.events:弹窗/提示/日志在此分发。
     * 返回是否值得全量 refresh(发现宣告每 3 秒一份,只在集合
     * 变化时刷新,避免打断输入;progress 只更新进度表)。
     */
    private fun handleEvents(outcome: JSONObject): Boolean {
        val events = outcome.optJSONArray("events") ?: return false
        var relevant = false
        for (i in 0 until events.length()) {
            val event = events.optJSONObject(i) ?: continue
            when (event.optString("type")) {
                "pairRequested" -> {
                    if (!foreground) {
                        val pending = event.optJSONObject("pending")
                        val name = pending?.optJSONObject("requester")
                            ?.optString("deviceName")?.ifEmpty { null }
                            ?: "未知设备"
                        notifyIfEnabled(
                            NotificationPrefs.KEY_PAIR,
                            "配对请求", "「$name」请求与你配对,打开 LittleLaw 核对安全码",
                        )
                    }
                    relevant = true
                }
                "messageAdded" -> {
                    if (!foreground) {
                        notifyIfEnabled(
                            NotificationPrefs.KEY_MESSAGE,
                            "新消息", "你有一条新消息,打开 LittleLaw 查看",
                        )
                    }
                    relevant = true
                }
                "pairCompleted" -> {
                    val accepted = event.optBoolean("accepted")
                    showNotice(
                        if (accepted) "配对成功,设备已在线"
                        else "配对失败:${event.optString("message")}",
                    )
                    relevant = true
                }
                "unpairCompleted" -> {
                    showNotice(
                        if (event.optBoolean("ok")) "已解除配对"
                        else "解除配对失败:${event.optString("message")}",
                    )
                    relevant = true
                }
                "answerDeliveryResult" -> {
                    // 扫码配对直连回传应答的结果(异步拨号回报)。
                    showNotice(
                        if (event.optBoolean("ok")) {
                            "配对应答已直连回传对方"
                        } else {
                            "应答直连回传失败:${event.optString("message")};" +
                                "请让对方扫应答码完成双向配对"
                        },
                    )
                    relevant = true
                }
                "callMediaFrame" -> {
                    // 对端音/视频帧:直送播放器,不触发全量 refresh
                    // (高频事件,refresh 会把界面刷卡)。WebRTC
                    // 已连通时帧走 PC,facade 帧忽略防双份播放。
                    if (!webrtc.callWebRtcConnected()) {
                        callMedia.onRemoteFrame(event)
                    }
                }
                "callActions" -> {
                    // 内核通话状态机驱动建 PC/SDP/ICE(见
                    // WebRtcSessionManager.handleCallActions)。
                    event.optJSONArray("actions")?.let {
                        webrtc.handleCallActions(it)
                    }
                }
                "remoteWebRtcOffer", "remoteWebRtcAnswer",
                "remoteWebRtcIce", "remoteWebRtcIceComplete",
                "remoteWebRtcBye", "remoteWebRtcDropped" -> {
                    webrtc.handleRemoteSignal(event)
                }
                "remoteMediaFrame" -> {
                    // 主控画面走 frameLatest 拉取,事件帧不重复渲染。
                }
                "callRequested", "callAccepted", "callRejected",
                "callEnded", "callStateChanged", "callMediaChanged",
                "callGlare", "callIceRestarting", "callSignalDropped",
                "callSignalUndelivered" -> {
                    // 内核 call 事件:来电弹窗以事件触发、call.state
                    // 回放兜底(见 refreshInternal);结束带 reason
                    // 明示失败原因,不只报「已结束」。
                    val peerId = event.optString("peerId")
                    val reason = event.optString("reason")
                    when (event.optString("type")) {
                        "callRequested" -> {
                            _callAlert.value = peerId
                            if (!foreground) {
                                notifyIfEnabled(
                                    NotificationPrefs.KEY_REMOTE,
                                    "来电",
                                    "「${peerNameOf(peerId)}」请求与你通话," +
                                        "打开 LittleLaw 接听",
                                )
                            }
                            showNotice("${peerNameOf(peerId)} 请求通话")
                        }
                        "callAccepted" -> {
                            _callAlert.value = null
                            showNotice("对方已接听")
                        }
                        "callRejected" -> {
                            _callAlert.value = null
                            showNotice("对方拒绝了通话")
                        }
                        "callEnded" -> {
                            _callAlert.value = null
                            showNotice(callEndText(reason))
                        }
                        "callStateChanged" -> {
                            when (event.optString("state")) {
                                "incoming" -> _callAlert.value = peerId
                                "idle", "ended" -> {
                                    _callAlert.value = null
                                    if (reason.isNotEmpty()) {
                                        showNotice(callEndText(reason))
                                    }
                                }
                                "active" -> _callAlert.value = null
                            }
                        }
                        "callMediaChanged" -> {
                            _callState.value = _callState.value.copy(
                                muted = event.optBoolean(
                                    "muted", _callState.value.muted,
                                ),
                                cameraOff = event.optBoolean(
                                    "cameraOff", _callState.value.cameraOff,
                                ),
                            )
                        }
                        "callGlare" -> showNotice(
                            "双方同时拨打,已保留本机呼叫",
                        )
                        "callIceRestarting" -> showNotice(
                            "通话连接中断,正在重连…",
                        )
                        "callSignalDropped", "callSignalUndelivered" ->
                            showNotice(
                                "通话信令未送达" +
                                    if (reason.isEmpty()) {
                                        ":对方可能离线或中转未连接"
                                    } else {
                                        ":$reason"
                                    },
                            )
                    }
                    refreshCallState()
                    relevant = true
                }
                "remoteRequested" -> {
                    val peerId = event.optString("peerId")
                    val name = event.optString("peerName")
                        .ifEmpty { peerNameOf(peerId) }
                    val requested = event.optJSONObject(
                        "requestedPermissions",
                    ) ?: event.optJSONObject("permissions")
                    // 邀请控制:被邀请设备按约发来请求控制时按
                    // 预授权自动接受,不再弹授权窗;其余照常弹窗。
                    val autoAccepted = tryAutoAcceptInvite(
                        peerId = peerId,
                        peerName = name,
                        requestedKnown = requested != null,
                        requestedInput =
                            requested?.optBoolean("input") ?: false,
                        requestedClipboard =
                            requested?.optBoolean("clipboard") ?: false,
                        requestedFile =
                            requested?.optBoolean("file") ?: false,
                    )
                    if (!autoAccepted) {
                        appendRemoteLog(
                            "收到 $name 的请求控制(请求操作你的屏幕),等待你授权",
                        )
                        if (!foreground) {
                            notifyIfEnabled(
                                NotificationPrefs.KEY_REMOTE,
                                "请求控制",
                                "「$name」请求操作你的屏幕,打开 LittleLaw 授权",
                            )
                        }
                        _remoteAlert.value = RemoteIncoming(
                            peerId = peerId,
                            peerName = name,
                            safetyCode = event.optString("safetyCode"),
                            reason = event.optString("reason"),
                            requestedInput =
                                requested?.optBoolean("input") ?: permInput,
                            requestedClipboard =
                                requested?.optBoolean("clipboard")
                                    ?: permClipboard,
                            requestedFile =
                                requested?.optBoolean("file") ?: permFile,
                            requestedKnown = requested != null,
                            deadlineMs = event.optLong("deadlineMs"),
                        )
                        // 壳侧第二道门:仅已配对设备进待授权(内核
                        // 已卡,这里再卡一道,解绑后旧列表不放行)。
                        registerRemoteGateRequest(peerId)
                    }
                    relevant = true
                }
                "remoteAccepted" -> {
                    _remoteAlert.value = null
                    remoteInputLogged = false
                    appendRemoteLog("对方已接受协助,会话进行中")
                    showNotice("协助会话已建立,可在远控界面查看对方屏幕")
                    relevant = true
                }
                "publicRequested" -> {
                    // 公网临时协助申请:协助页 hostState=incoming
                    // 处确认;这里先弹窗式提示,不让申请无声过期。
                    val name = event.optString("peerName")
                        .ifEmpty { "临时协助申请人" }
                    appendRemoteLog("收到 $name 的临时协助申请,等待你确认")
                    showNotice("「$name」请求临时协助,请到协助页确认")
                    relevant = true
                }
                "remoteRejected" -> {
                    _remoteAlert.value = null
                    val reason = event.optString("message")
                        .ifEmpty { event.optString("reason") }
                    appendRemoteLog(
                        "对方拒绝了协助请求" +
                            if (reason.isEmpty()) "" else ":$reason",
                    )
                    showNotice(
                        "对方拒绝了协助请求" +
                            if (reason.isEmpty()) "" else ":$reason",
                    )
                    relevant = true
                }
                "remoteEnded", "remoteRequestExpired", "remoteRequestRejected" -> {
                    val message = event.optString("message")
                    appendRemoteLog(
                        "协助会话已结束" + if (message.isEmpty()) "" else ":$message",
                    )
                    _remoteAlert.value = null
                    relevant = true
                }
                "remoteInput" -> {
                    // 内核门控通过的键鼠事件交壳侧注入:再过
                    // RemoteGate(Active sessionId)后无障碍注入。
                    injectRemoteInput(event.optJSONObject("event"))
                }
                "progress" -> {
                    // 进度只更新进度表即时上屏;终态(done/failed/
                    // cancelled)必须触发全量 refresh 让 fileState
                    // 落到已完成——此前终态不刷新,多文件最后一个
                    // 收完仍停在旧百分比,要发下一个才被带刷新。
                    val fileId = event.optString("fileId")
                    if (fileId.isNotEmpty()) {
                        val total = event.optLong("totalBytes")
                        val done = event.optLong("doneBytes")
                        val state = event.optString("state")
                        transferProgress[fileId] = listOf(
                            if (state == "done" && total > 0) total
                            else done.coerceIn(0, maxOf(total, done)),
                            total,
                        )
                        publishProgress()
                        if (state == "done" || state == "failed" ||
                            state == "cancelled"
                        ) {
                            relevant = true
                        }
                    }
                }
                "serveStarted", "serveFinished", "receiveFinished" -> {
                    // 发送侧完成以 serveFinished 为准(无 fileState
                    // 变更事件);此前落 else 被吞,最后一个文件
                    // 对方已收完本机仍显示 0%/传输中。
                    val fileId = event.optString("fileId")
                    val total = event.optLong("totalBytes")
                    if (fileId.isNotEmpty() && total > 0) {
                        val done = if (
                            event.optString("type") == "serveStarted"
                        ) {
                            transferProgress[fileId]?.getOrNull(0) ?: 0L
                        } else {
                            total
                        }
                        transferProgress[fileId] = listOf(done, total)
                        publishProgress()
                    }
                    relevant = true
                }
                "deviceDiscovered" -> {
                    val deviceId = event.optJSONObject("device")
                        ?.optJSONObject("info")?.optString("deviceId")
                    val known = (_state.value as? EngineState.Ready)
                        ?.discovered?.any { it.deviceId == deviceId } ?: false
                    if (!deviceId.isNullOrEmpty() && !known) relevant = true
                }
                "peersChanged", "peerPaired", "peerRemoved",
                "messagesDeleted", "receiptsUpdated",
                "reactionsChanged", "messageStateChanged", "profileReceived",
                "groupSynced", "groupAvatarReceived", "unpairNoticeReceived",
                "fileMessageArrived", "fileCancelled", "fileStateChanged",
                "receiveFailed", "serveAborted", "deviceExpired",
                "connected", "disconnected", "peerOnline", "peerOffline",
                "peerStatusChanged", "clipboardReceived" -> relevant = true
                else -> Unit
            }
        }
        return relevant
    }

    private fun publishProgress() {
        val ready = _state.value as? EngineState.Ready ?: return
        _state.value = ready.copy(transferProgress = transferProgress.toMap())
    }

    /** 通话结束原因文案(lastReason/reason 原值映射 + 原文兜底)。 */
    private fun callEndText(reason: String): String = when (reason) {
        "", "hangup", "ended", "normal" -> "通话已结束"
        "rejected", "declined", "busy" -> "对方拒绝了通话"
        "timeout", "noAnswer", "ringTimeout" ->
            "对方未接听(响铃超时),通话已结束"
        "cancelled", "canceled" -> "通话已取消"
        "offline", "peerOffline", "undelivered" ->
            "通话未接通:对方离线或信令未送达"
        "iceFailed", "connectionFailed", "failed" ->
            "通话连接失败(网络/ICE),已结束"
        else -> "通话已结束:$reason"
    }

    private fun peerNameOf(deviceId: String): String =
        (_state.value as? EngineState.Ready)?.peerName(deviceId)
            ?: deviceId.take(8) + "…"

    private fun appendRemoteLog(text: String) {
        val time = SimpleDateFormat("HH:mm:ss", Locale.US).format(Date())
        synchronized(remoteLogLines) {
            remoteLogLines.add("$time  $text")
            while (remoteLogLines.size > 50) remoteLogLines.removeAt(0)
        }
    }

    /** 重新拉全量真数据快照。 */
    fun refresh() {
        scope.launch { refreshInternal() }
    }

    private fun refreshInternal() {
        val current = engine ?: return
        if (refreshing) {
            refreshAgain = true
            return
        }
        refreshing = true
        try {
            val errors = mutableListOf<String>()
            fun <T> fetch(label: String, fallback: T, block: () -> T): T =
                try {
                    block()
                } catch (e: Exception) {
                    errors.add("$label:${e.message}")
                    fallback
                }

            val info = fetch("engine.info", JSONObject()) {
                current.call("engine.info")
            }
            val self = SelfInfo(
                deviceId = info.optString("deviceId"),
                deviceName = info.optString("deviceName"),
                deviceModel = info.optString("deviceModel"),
                fingerprint = info.optString("fingerprint"),
                abiVersion = info.optInt("abiVersion"),
                dataDir = info.optString("dataDir"),
                vaultEnabled = info.optBoolean("vaultEnabled"),
            )
            val rawPeers = fetch("store.allPeers", emptyList()) {
                parsePeers(current.call("store.allPeers"))
            }
            // 链路与安全码逐台拉(已配对设备量级小;失败按离线/无码)。
            val peers = rawPeers.map { peer ->
                // route/routeLabel 契约在 peer 上;linkKind 结果
                // 若也带 route 则以更新的为准。
                val link = runCatching {
                    current.call(
                        "sync.linkKind",
                        JSONObject().put("peerId", peer.deviceId),
                    )
                }.getOrNull()
                val kind = link?.optString("kind", "offline") ?: "offline"
                val pin = if (peer.certFingerprint.length == 64) {
                    runCatching {
                        current.call(
                            "pairing.pinFor",
                            JSONObject().put("peerFingerprint", peer.certFingerprint),
                        ).optString("pin")
                    }.getOrDefault("")
                } else {
                    ""
                }
                peer.copy(
                    linkKind = kind,
                    safetyCode = pin,
                    route = link?.optString("route")
                        ?.ifEmpty { null } ?: peer.route,
                    routeLabel = link?.optString("routeLabel")
                        ?.ifEmpty { null } ?: peer.routeLabel,
                )
            }.sortedByDescending { it.online }
            val groups = fetch("store.allGroups", emptyList()) {
                parseGroups(current.call("store.allGroups"))
            }
            val conversations = fetch("store.conversationSummaries", emptyList()) {
                buildConversations(
                    self.deviceId, peers, groups,
                    current.call(
                        "store.conversationSummaries",
                        JSONObject().put("myDeviceId", self.deviceId),
                    ),
                )
            }
            val fileMessages = fetch("store.listFileMessages", emptyList()) {
                parseMessages(
                    current.call(
                        "store.listFileMessages",
                        JSONObject().put("limit", 200),
                    ),
                )
            }
            val stats = fetch("store.fileStorageStats", JSONObject()) {
                current.call("store.fileStorageStats")
            }
            val pending = fetch("pairing.pendingRequests", emptyList()) {
                parsePending(current.call("pairing.pendingRequests"))
            }
            val discovered = fetch("discovery.current", emptyList()) {
                parseDiscovered(current.call("discovery.current"))
            }
            // remote/call 状态回放失败不污染 loadError:
            // 旧内核无此方法时界面已在通话/远控页如实报错。
            val remote = runCatching {
                parseRemoteState(current.call("remote.state"))
            }.getOrDefault(
                (_state.value as? EngineState.Ready)?.remote ?: RemoteStateInfo(),
            )
            val publicRemote = fetch("remote.publicInfo", PublicRemoteInfo()) {
                parsePublicRemote(current.call("remote.publicInfo"))
            }
            // 通话状态回放:来电事件若在后台/弹窗前错过,靠
            // call.state=incoming 把来电弹窗补上,不靠事件单点。
            val call = runCatching {
                parseCallState(current.call("call.state"))
            }.getOrDefault(_callState.value)
            _callState.value = call
            callMedia.sync(call)
            webrtc.syncCall(call)
            webrtc.syncRemote(
                remote, publicRemote.hostState == "active",
            )
            if (call.state == "incoming" && call.peerId.isNotEmpty()) {
                if (_callAlert.value != call.peerId) {
                    _callAlert.value = call.peerId
                }
            } else if (_callAlert.value != null &&
                call.state != "incoming"
            ) {
                _callAlert.value = null
            }
            _state.value = EngineState.Ready(
                self = self,
                peers = peers,
                groups = groups,
                conversations = conversations,
                discovered = discovered,
                pendingPairRequests = pending,
                fileMessages = fileMessages,
                fileStatsCount = stats.optLong("count"),
                fileStatsBytes = stats.optLong("bytes"),
                transferProgress = transferProgress.toMap(),
                remote = remote,
                publicRemote = publicRemote,
                remoteLog = synchronized(remoteLogLines) { remoteLogLines.toList() },
                loadError = errors.takeIf { it.isNotEmpty() }?.joinToString(";"),
                transport = TransportStatus.fromInfo(info),
            )
            surfacePairAlertIfNeeded(pending)
            surfaceRemoteAlertIfNeeded(remote)
        } catch (e: Exception) {
            _state.value = EngineState.Failed("读取引擎状态失败:${e.message}")
        } finally {
            refreshing = false
            if (refreshAgain) {
                refreshAgain = false
                scope.launch { refreshInternal() }
            }
        }
    }

    private fun surfacePairAlertIfNeeded(pending: List<PendingPairRequest>) {
        synchronized(shownPairIds) {
            shownPairIds.retainAll(pending.map { it.requestId }.toSet())
            if (_pairAlert.value == null) {
                pending.firstOrNull { it.requestId !in shownPairIds }?.let {
                    shownPairIds.add(it.requestId)
                    _pairAlert.value = it
                }
            }
        }
    }

    /** 壳侧门控登记待授权请求(仅已配对设备,内核之外再卡一道)。 */
    private fun registerRemoteGateRequest(peerId: String) {
        val ready = _state.value as? EngineState.Ready ?: return
        RemoteSessionController.onRemoteRequest(
            peerId,
            ready.peers.map {
                RemoteGate.PairedPeer(
                    it.deviceId, it.displayName, it.certFingerprint,
                )
            },
        )
    }

    /** 邀请控制预授权过期即撤销并留日志,不长期敞开。 */
    private fun expireRemoteInviteIfNeeded() {
        val invite = _remoteInvite.value ?: return
        if (invite.isExpired(System.currentTimeMillis())) {
            _remoteInvite.value = null
            appendRemoteLog(
                "邀请控制预授权已过期(等待 ${invite.peerName} 超时),已撤销",
            )
            showNotice("邀请控制已过期,预授权已撤销")
        }
    }

    /**
     * 邀请控制自动接受:对方 remote.request 与预授权匹配时
     * 按授予交集 remote.respond 接受,返回 true 表示已处理
     * (含自动接受进行中),调用方不再弹授权窗。
     */
    private fun tryAutoAcceptInvite(
        peerId: String,
        peerName: String,
        requestedKnown: Boolean,
        requestedInput: Boolean,
        requestedClipboard: Boolean,
        requestedFile: Boolean,
    ): Boolean {
        if (remoteInviteRespondingPeerId == peerId) return true
        expireRemoteInviteIfNeeded()
        val grant = _remoteInvite.value?.autoGrant(
            fromPeerId = peerId,
            nowMs = System.currentTimeMillis(),
            requestedKnown = requestedKnown,
            requestedInput = requestedInput,
            requestedClipboard = requestedClipboard,
            requestedFile = requestedFile,
        ) ?: return false
        remoteInviteRespondingPeerId = peerId
        registerRemoteGateRequest(peerId)
        appendRemoteLog(
            "$peerName 已按邀请发起请求控制,按预授权自动接受" +
                "(查看屏幕${if (grant.input) "、操作" else ""}" +
                "${if (grant.clipboard) "、剪贴板" else ""}" +
                "${if (grant.file) "、文件" else ""})",
        )
        showNotice(
            "「$peerName」已接受邀请,正在建立被控会话;" +
                "屏幕共享仍需你在被控界面经系统授权开启",
        )
        remoteRespond(
            peerId, accept = true,
            input = grant.input,
            clipboard = grant.clipboard,
            file = grant.file,
        )
        return true
    }

    private fun surfaceRemoteAlertIfNeeded(remote: RemoteStateInfo) {
        expireRemoteInviteIfNeeded()
        // 事件没赶上时靠 remote.state 回放:邀请控制先按预授权
        // 自动接受(申请权限明细未知,按预授权授予),其余弹窗不丢。
        if (remote.state == "incoming" && remote.peerId.isNotEmpty() &&
            tryAutoAcceptInvite(
                peerId = remote.peerId,
                peerName = remote.pendingPeerName
                    .ifEmpty { peerNameOf(remote.peerId) },
                requestedKnown = false,
                requestedInput = false,
                requestedClipboard = false,
                requestedFile = false,
            )
        ) {
            return
        }
        if (_remoteAlert.value == null && remote.state == "incoming" &&
            remote.peerId.isNotEmpty()
        ) {
            _remoteAlert.value = RemoteIncoming(
                peerId = remote.peerId,
                peerName = remote.pendingPeerName.ifEmpty { peerNameOf(remote.peerId) },
                safetyCode = remote.pendingSafetyCode,
                requestedInput = permInput,
                requestedClipboard = permClipboard,
                requestedFile = permFile,
                requestedKnown = false,
                deadlineMs = remote.pendingDeadlineMs,
            )
        }
    }

    // ---- 动作(发送/配对/附件/协助);结果经 notice 回报 ----

    private fun permissionsJson(
        input: Boolean = permInput,
        clipboard: Boolean = permClipboard,
        file: Boolean = permFile,
    ): JSONObject = JSONObject()
        .put("view", true)
        .put("input", input)
        .put("clipboard", clipboard)
        .put("file", file)

    private fun engineOrNotice(): LlCore.Engine? {
        val current = engine
        if (current == null) showNotice("内核未连接,见工作台错误提示")
        return current
    }

    /** 发文本:真落库投递。onResult(ok,message);失败保留输入。 */
    fun sendText(
        conversation: ConversationItem,
        text: String,
        onResult: (Boolean, String) -> Unit,
    ) {
        val current = engineOrNotice()
            ?: return onResult(false, "内核未连接,无法发送")
        scope.launch {
            val result = runCatching {
                if (conversation.isGroup) {
                    val groupId = conversation.groupId
                    check(!groupId.isNullOrEmpty()) { "群会话缺少 groupId,无法发送" }
                    current.call(
                        "sync.sendGroupText",
                        JSONObject().put("groupId", groupId).put("text", text),
                    )
                    "已发送给群成员(离线成员上线后补投)"
                } else {
                    val peerId = conversation.peerId
                    check(!peerId.isNullOrEmpty()) { "会话缺少对端 deviceId,无法发送" }
                    val outcome = current.call(
                        "sync.sendText",
                        JSONObject().put("peerId", peerId).put("text", text),
                    )
                    when (outcome.optString("linkKind")) {
                        "direct" -> "已直连发送"
                        "mailbox" -> "已发送(经中继)"
                        else -> {
                            val sendState = outcome.optJSONObject("message")
                                ?.optInt("sendState", -1) ?: -1
                            if (sendState == 3) {
                                "对方离线,已排队,上线后自动补投"
                            } else {
                                "已发送(${sendStateText(sendState)})"
                            }
                        }
                    }
                }
            }
            refreshInternal()
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(true, it) },
                    onFailure = { onResult(false, "发送失败:${it.message}") },
                )
            }
        }
    }

    /** 读会话消息(store.listMessages)+ 打开即已读(sync.markRead)。 */
    fun loadMessages(
        conversation: ConversationItem,
        onResult: (List<ChatMessage>, String?) -> Unit,
    ) {
        val current = engine
            ?: return onResult(emptyList(), "内核未连接,无法读取消息")
        scope.launch {
            val result = runCatching {
                val messages = parseMessages(
                    current.call(
                        "store.listMessages",
                        JSONObject()
                            .put("convId", conversation.convId)
                            .put("limit", 200),
                    ),
                )
                if (conversation.unread > 0 && conversation.convKey.isNotEmpty()) {
                    runCatching {
                        current.call(
                            "sync.markRead",
                            JSONObject().put("convKey", conversation.convKey),
                        )
                    }
                    refreshInternal()
                }
                messages
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it, null) },
                    onFailure = { onResult(emptyList(), "读取消息失败:${it.message}") },
                )
            }
        }
    }

    /**
     * 发附件:SAF 选的 Uri 先拷进 filesDir/outgoing 稳定路径
     * (内核按路径读文件算 SHA-256 落库,content Uri 它读不了),
     * 再 transfer.sendFile 真投递。caption 只给第一份。
     */
    fun sendFiles(
        conversation: ConversationItem,
        uris: List<Uri>,
        caption: String,
        onResult: (Boolean, String) -> Unit,
    ) {
        val current = engineOrNotice()
            ?: return onResult(false, "内核未连接,无法发送文件")
        scope.launch {
            var sent = 0
            val failures = mutableListOf<String>()
            uris.forEachIndexed { index, uri ->
                runCatching {
                    val staged = stagePickedFile(uri)
                    val fields = JSONObject().put("path", staged.absolutePath)
                    if (conversation.isGroup) {
                        val groupId = conversation.groupId
                        check(!groupId.isNullOrEmpty()) { "群会话缺少 groupId" }
                        fields.put("groupId", groupId)
                    } else {
                        val peerId = conversation.peerId
                        check(!peerId.isNullOrEmpty()) { "会话缺少对端 deviceId" }
                        fields.put("peerId", peerId)
                    }
                    if (index == 0 && caption.isNotEmpty()) {
                        fields.put("caption", caption)
                    }
                    val outcome = current.call("transfer.sendFile", fields)
                    check(outcome.has("message") && !outcome.isNull("message")) {
                        "内核未返回消息"
                    }
                }.onSuccess { sent++ }
                    .onFailure { failures.add("发送失败:${it.message}") }
            }
            refreshInternal()
            withContext(Dispatchers.Main) {
                when {
                    sent > 0 && failures.isEmpty() -> onResult(
                        true,
                        if (conversation.isGroup) {
                            "已发送 $sent 个文件给群成员(离线成员上线后拉取)"
                        } else {
                            "已发送 $sent 个文件(对方离线时上线后自动拉取)"
                        },
                    )
                    sent > 0 -> onResult(
                        true,
                        "已发送 $sent 个文件;${failures.first()}" +
                            if (failures.size > 1) "(另有 ${failures.size - 1} 个失败)" else "",
                    )
                    else -> onResult(false, failures.firstOrNull() ?: "发送文件失败")
                }
            }
        }
    }

    /**
     * 转发消息到其他会话/设备:文本走 sendText,文件走
     * transfer.sendFile(本地明文或 .llenc 均可,内核供源前
     * 解密);文件未下载到本机时明确报错,不假装转发。
     */
    fun forwardMessage(
        message: ChatMessage,
        target: ConversationItem,
        onResult: (Boolean, String) -> Unit,
    ) {
        if (!message.isFileLike) {
            if (message.text.isEmpty()) {
                onResult(false, "空消息无法转发")
                return
            }
            sendText(target, message.text, onResult)
            return
        }
        val current = engineOrNotice()
            ?: return onResult(false, "内核未连接,无法转发")
        val local = message.filePath.takeIf { it.isNotEmpty() }
            ?.let { File(it) }?.takeIf { it.isFile }
        if (local == null) {
            onResult(false, "文件尚未下载到本机,先接收完成再转发")
            return
        }
        scope.launch {
            val result = runCatching {
                val fields = JSONObject()
                    .put("path", local.absolutePath)
                if (target.isGroup) {
                    val groupId = target.groupId
                    check(!groupId.isNullOrEmpty()) { "群会话缺少 groupId" }
                    fields.put("groupId", groupId)
                } else {
                    val peerId = target.peerId
                    check(!peerId.isNullOrEmpty()) { "会话缺少对端 deviceId" }
                    fields.put("peerId", peerId)
                }
                if (message.text.isNotEmpty()) {
                    fields.put("caption", message.text)
                }
                current.call("transfer.sendFile", fields)
            }
            refreshInternal()
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = {
                        onResult(true, "已转发到「${target.name}」")
                    },
                    onFailure = {
                        onResult(false, "转发失败:${it.message}")
                    },
                )
            }
        }
    }

    /**
     * 一键解密导出:旧保险库文件(.llenc)解密为明文原名导出
     * 到 exports/;明文文件直接复制导出。回调 (导出路径, error)。
     */
    fun decryptExport(
        message: ChatMessage,
        onResult: (String?, String?) -> Unit,
    ) {
        val local = message.filePath.takeIf { it.isNotEmpty() }
            ?.let { File(it) }?.takeIf { it.isFile }
        if (local == null) {
            onResult(null, "文件尚未下载到本机,无法导出")
            return
        }
        scope.launch {
            val result = runCatching {
                val exportDir = File(
                    appContext.filesDir, "littlelaw/exports",
                ).apply { mkdirs() }
                val originalName = message.fileName.ifEmpty {
                    local.name.removeSuffix(".llenc")
                }
                var out = File(exportDir, originalName)
                var n = 1
                while (out.exists()) {
                    val base = originalName.substringBeforeLast('.', originalName)
                    val ext = originalName.substringAfterLast('.', "")
                    out = File(
                        exportDir,
                        if (ext.isEmpty()) "$base ($n)" else "$base ($n).$ext",
                    )
                    n++
                }
                if (local.name.endsWith(".llenc")) {
                    LlCore.vaultDecryptFile(
                        dataDirFile().absolutePath,
                        local.absolutePath,
                        out.absolutePath,
                    )
                } else {
                    local.copyTo(out)
                }
                out.absolutePath
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it, null) },
                    onFailure = {
                        onResult(null, "解密导出失败:${it.message}")
                    },
                )
            }
        }
    }

    private fun stagePickedFile(uri: Uri): File {
        val name = queryDisplayName(uri) ?: "file-${System.currentTimeMillis()}"
        val dir = File(appContext.filesDir, "littlelaw/outgoing").apply { mkdirs() }
        // 同名加时间戳防覆盖正在传输的同名文件。
        val target = File(dir, "${System.currentTimeMillis()}-$name")
        val input = appContext.contentResolver.openInputStream(uri)
            ?: throw IllegalStateException("无法打开所选文件:$name")
        input.use { stream ->
            target.outputStream().use { stream.copyTo(it) }
        }
        return target
    }

    private fun queryDisplayName(uri: Uri): String? {
        appContext.contentResolver.query(
            uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null,
        )?.use { cursor ->
            if (cursor.moveToFirst()) {
                val index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (index >= 0) return cursor.getString(index)
            }
        }
        return uri.lastPathSegment?.substringAfterLast('/')
    }

    /** 向发现到的未配对设备发起配对(pairing.requestPair 异步)。 */
    fun requestPair(device: DiscoveredInfo) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "pairing.requestPair",
                    JSONObject().put("deviceId", device.deviceId),
                )
            }.fold(
                onSuccess = {
                    showNotice("已向「${device.displayName}」发起配对,等对方确认安全码")
                },
                onFailure = { showNotice("发起配对失败:${it.message}") },
            )
        }
    }

    /** 接受/拒绝配对请求(弹窗与协助页待确认卡共用)。 */
    fun respondPair(request: PendingPairRequest, accept: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "pairing.respond",
                    JSONObject()
                        .put("requestId", request.requestId)
                        .put("accept", accept),
                )
            }.fold(
                onSuccess = {
                    if (_pairAlert.value?.requestId == request.requestId) {
                        _pairAlert.value = null
                    }
                    refreshInternal()
                    showNotice(if (accept) "已确认配对,正在建立加密连接" else "已拒绝本次配对请求")
                },
                onFailure = {
                    showNotice("${if (accept) "确认配对" else "拒绝配对"}失败:${it.message}")
                },
            )
        }
    }

    fun dismissPairAlert() {
        _pairAlert.value = null
    }

    /** 解除配对(pairing.unpairLocal 异步,完成经 unpairCompleted)。 */
    fun unpair(peer: PeerInfo) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "pairing.unpairLocal",
                    JSONObject().put("deviceId", peer.deviceId),
                )
            }.fold(
                onSuccess = {
                    showNotice("正在解除与「${peer.displayName}」的配对并通知对方")
                },
                onFailure = { showNotice("解除配对失败:${it.message}") },
            )
        }
    }

    /** 重新扫描局域网发现(engine.rescanDiscovery)。 */
    fun rescanDiscovery() {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching { current.call("engine.rescanDiscovery") }.fold(
                onSuccess = {
                    showNotice("正在局域网发现设备,出现后点「配对」")
                    scope.launch {
                        delay(1500)
                        refreshInternal()
                    }
                },
                onFailure = { showNotice("重新发现失败:${it.message}") },
            )
        }
    }

    /** 把本机剪贴板文本同步到对端(sync.sendClipboard)。 */
    fun sendClipboard(peer: PeerInfo, text: String) {
        val current = engineOrNotice() ?: return
        if (text.isEmpty()) {
            showNotice("本机剪贴板没有文本,未同步")
            return
        }
        scope.launch {
            runCatching {
                current.call(
                    "sync.sendClipboard",
                    JSONObject().put("peerId", peer.deviceId).put("text", text),
                )
            }.fold(
                onSuccess = { showNotice("剪贴板已同步到「${peer.displayName}」") },
                onFailure = { showNotice("同步剪贴板失败:${it.message}") },
            )
        }
    }

    /**
     * 请求控制(remote.request):请求操作对方屏幕,对方授权后
     * 本机是主控。transportRouted=false 表示中转未连、信令
     * 排队,如实标注,不假装已发出。
     */
    fun remoteRequest(peer: PeerInfo) {
        val current = engineOrNotice() ?: return
        val ready = _state.value as? EngineState.Ready
        if (ready != null && ready.remote.state != "idle") {
            showNotice("已有远控会话进行中,先断开再请求控制")
            return
        }
        expireRemoteInviteIfNeeded()
        _remoteInvite.value?.let { invite ->
            showNotice(
                "已邀请「${invite.peerName}」控制本机并等待对方发起," +
                    "先取消邀请再请求控制对方",
            )
            return
        }
        remoteInputLogged = false
        appendRemoteLog(
            "向 ${peer.displayName} 发起请求控制(请求操作对方屏幕," +
                "${peer.linkText})",
        )
        scope.launch {
            runCatching {
                current.call(
                    "remote.request",
                    JSONObject()
                        .put("peerId", peer.deviceId)
                        .put("permissions", permissionsJson())
                        .put("reason", "请求控制:请求操作你的屏幕"),
                )
            }.fold(
                onSuccess = { outcome ->
                    webrtc.handleCallOutcome(outcome)
                    val routed = outcome.optBoolean("transportRouted", true)
                    val queued = outcome.optInt("queuedSignals")
                    appendRemoteLog(
                        if (routed) "请求控制已发出,等待对方授权"
                        else "中转未连接,请求控制信令已排队($queued 条),连上后自动发出",
                    )
                    refreshInternal()
                    showNotice(
                        if (routed) {
                            "已向 ${peer.displayName} 发出请求控制," +
                                "等待对方授权后即可操作对方屏幕"
                        } else {
                            "请求控制已排队:中转未连接,连上后自动发出"
                        },
                    )
                },
                onFailure = {
                    appendRemoteLog("请求控制失败:${it.message};信令未发出")
                    refreshInternal()
                    showNotice("请求控制未发出:${it.message}")
                },
            )
        }
    }

    /**
     * 邀请控制:分享我的屏幕、邀请对方操作。内核无邀请消息
     * 类型(见 RemoteInvite),本机按确认权限限时预授权,再经
     * 现有加密消息通道通知对方点「请求控制」;对方 remote.request
     * 到达后按预授权自动 remote.respond,本机是被控。通知发送
     * 失败即撤销预授权,不留无声敞开的授权。
     */
    fun remoteInviteControl(
        peer: PeerInfo,
        grantInput: Boolean,
        grantClipboard: Boolean,
        grantFile: Boolean,
    ) {
        val current = engineOrNotice() ?: return
        val ready = _state.value as? EngineState.Ready
        if (ready != null && ready.remote.state != "idle") {
            showNotice("已有远控会话进行中,先断开再邀请控制")
            return
        }
        expireRemoteInviteIfNeeded()
        _remoteInvite.value?.let { invite ->
            showNotice(
                if (invite.peerId == peer.deviceId) {
                    "已邀请「${invite.peerName}」控制本机," +
                        "正在等待对方发起请求控制"
                } else {
                    "已邀请「${invite.peerName}」控制本机并等待对方发起," +
                        "先取消该邀请再邀请其他设备"
                },
            )
            return
        }
        val invite = RemoteInvite.arm(
            peerId = peer.deviceId,
            peerName = peer.displayName,
            grantInput = grantInput,
            grantClipboard = grantClipboard,
            grantFile = grantFile,
            nowMs = System.currentTimeMillis(),
        )
        _remoteInvite.value = invite
        appendRemoteLog(
            "邀请 ${peer.displayName} 控制本机(分享我的屏幕," +
                "预授权:${invite.grantText()},10 分钟内有效)",
        )
        scope.launch {
            runCatching {
                current.call(
                    "sync.sendText",
                    JSONObject()
                        .put("peerId", peer.deviceId)
                        .put("text", RemoteInvite.inviteMessage(invite)),
                )
            }.fold(
                onSuccess = { outcome ->
                    val queued = outcome.optJSONObject("message")
                        ?.optInt("sendState", -1) == 3
                    appendRemoteLog(
                        if (queued) {
                            "对方离线,邀请消息已排队,上线后补投;" +
                                "预授权 10 分钟内有效"
                        } else {
                            "邀请已发出,等待对方发起请求控制"
                        },
                    )
                    refreshInternal()
                    showNotice(
                        if (queued) {
                            "对方离线,邀请已排队;预授权 10 分钟内有效," +
                                "过期自动撤销"
                        } else {
                            "已邀请「${peer.displayName}」控制本机," +
                                "等待对方发起请求控制"
                        },
                    )
                },
                onFailure = {
                    if (_remoteInvite.value == invite) {
                        _remoteInvite.value = null
                    }
                    appendRemoteLog(
                        "邀请消息发送失败:${it.message};预授权已撤销",
                    )
                    showNotice("邀请未发出:${it.message};预授权已撤销")
                },
            )
        }
    }

    /** 取消邀请控制:先撤销本机预授权,再尽力通知对方。 */
    fun remoteCancelInvite() {
        val invite = _remoteInvite.value
        if (invite == null) {
            showNotice("当前没有待生效的邀请控制")
            return
        }
        _remoteInvite.value = null
        appendRemoteLog("已取消邀请 ${invite.peerName} 控制本机,预授权撤销")
        val current = engine
        if (current == null) {
            showNotice("邀请已取消、预授权已撤销;内核未连接,取消通知未发出")
            return
        }
        scope.launch {
            runCatching {
                current.call(
                    "sync.sendText",
                    JSONObject()
                        .put("peerId", invite.peerId)
                        .put("text", RemoteInvite.cancelMessage()),
                )
            }.fold(
                onSuccess = {
                    refreshInternal()
                    showNotice("邀请已取消,预授权已撤销")
                },
                onFailure = {
                    showNotice(
                        "邀请已取消、预授权已撤销;" +
                            "取消通知未发出:${it.message}",
                    )
                },
            )
        }
    }

    /**
     * 授权/拒绝请求控制(弹窗勾选权限后调用;未传则用本机默认
     * 开关)。接受时把勾选结果同步回默认开关与壳侧门控。
     */
    fun remoteRespond(
        peerId: String,
        accept: Boolean,
        input: Boolean = permInput,
        clipboard: Boolean = permClipboard,
        file: Boolean = permFile,
    ) {
        val current = engineOrNotice() ?: return
        if (accept) {
            permInput = input
            permClipboard = clipboard
            permFile = file
        }
        scope.launch {
            runCatching {
                current.call(
                    "remote.respond",
                    JSONObject()
                        .put("peerId", peerId)
                        .put("accept", accept)
                        .put(
                            "permissions",
                            permissionsJson(input, clipboard, file),
                        ),
                )
            }.fold(
                onSuccess = {
                    _remoteAlert.value = null
                    if (_remoteInvite.value?.peerId == peerId) {
                        _remoteInvite.value = null
                    }
                    if (remoteInviteRespondingPeerId == peerId) {
                        remoteInviteRespondingPeerId = null
                    }
                    // 壳侧门控与内核授权同步:接受即批准 Pending
                    // (注入通道开启),拒绝即清门控。
                    if (accept) {
                        RemoteSessionController.approve()
                    } else {
                        RemoteSessionController.deny()
                    }
                    appendRemoteLog(
                        if (accept) "已接受 ${peerNameOf(peerId)} 的协助请求"
                        else "已拒绝 ${peerNameOf(peerId)} 的协助请求",
                    )
                    refreshInternal()
                },
                onFailure = {
                    // 预授权自动接受失败:撤销预授权,后续状态回放
                    // 改走授权弹窗由用户手动决定,不反复自动重试。
                    if (remoteInviteRespondingPeerId == peerId) {
                        remoteInviteRespondingPeerId = null
                        if (_remoteInvite.value?.peerId == peerId) {
                            _remoteInvite.value = null
                        }
                    }
                    appendRemoteLog(
                        "${if (accept) "接受协助" else "拒绝协助"}失败:${it.message}",
                    )
                    showNotice("授权回应未发出:${it.message}")
                },
            )
        }
    }

    fun dismissRemoteAlert() {
        _remoteAlert.value = null
    }

    /** 断开/取消协助(remote.end 幂等;本地状态以 remote.state 为准)。 */
    fun remoteEnd() {
        webrtc.stopRemote("本机断开协助")
        _remoteInvite.value = null
        remoteInviteRespondingPeerId = null
        // 本机被控截屏一并停(通知/门控/服务全收尾)。
        RemoteSessionController.disconnect(appContext, "本机断开协助")
        val current = engine ?: return
        val peerId = (_state.value as? EngineState.Ready)?.remote?.peerId
            ?: _remoteAlert.value?.peerId ?: ""
        scope.launch {
            runCatching {
                current.call("remote.end", JSONObject().put("peerId", peerId))
            }.fold(
                onSuccess = { appendRemoteLog("已断开协助会话") },
                onFailure = {
                    appendRemoteLog("断开信令未发出:${it.message}(本地状态以内核为准)")
                },
            )
            _remoteAlert.value = null
            refreshInternal()
            showNotice("协助会话已结束")
        }
    }

    /**
     * 主控端键鼠/触控事件(remote.sendInput)。kind 形状见
     * llcore.h:pointerDown/Up/Move、wheel、keyDown/Up、
     * textInput、clipboard;坐标 0..1 归一化。失败只提示一次
     * (移动事件高频,避免 Snackbar 刷屏),日志留原因。
     */
    fun remoteSendInput(peerId: String, event: JSONObject) {
        // 输入优先 DataChannel(低延迟),未连通/发送失败
        // 回退 remote.sendInput 信令通道。
        if (webrtc.sendRemoteInput(event)) return
        val current = engine ?: return
        scope.launch {
            runCatching {
                current.call(
                    "remote.sendInput",
                    JSONObject().put("peerId", peerId).put("event", event),
                )
            }.onFailure {
                if (!remoteInputLogged) {
                    remoteInputLogged = true
                    appendRemoteLog("操作事件未发出:${it.message}")
                    showNotice("操作未发出:${it.message}")
                }
            }
        }
    }

    /** 远控画质/帧率(remote.mediaConfigure;失败如实提示)。 */
    fun remoteMediaConfigure(maxFps: Int, width: Int, height: Int) {
        captureMaxWidth = width
        captureMaxHeight = height
        captureFps = maxFps.coerceIn(1, 30)
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "remote.mediaConfigure",
                    JSONObject()
                        .put("codec", "jpeg")
                        .put("allowRawFallback", true)
                        .put("maxFps", maxFps)
                        .put("width", width)
                        .put("height", height),
                )
            }.fold(
                onSuccess = {
                    appendRemoteLog(
                        "画质已设为 ${width}x$height · ${maxFps}fps",
                    )
                    showNotice("画质/帧率已更新:${width}x$height · ${maxFps}fps")
                },
                onFailure = {
                    appendRemoteLog("画质设置失败:${it.message}")
                    showNotice("画质设置未生效:${it.message}")
                },
            )
        }
    }

    // ---- 扫码/引导码配对(OOB,与 Apple 壳同流程) ----

    private fun dataDirFile(): File =
        File(appContext.filesDir, "littlelaw").apply { mkdirs() }

    /** 本机局域网 IPv4(非回环/非链路本地);取不到返回空靠中转兜底。 */
    private fun localIPv4Addresses(): List<String> {
        val result = mutableListOf<String>()
        runCatching {
            val interfaces = java.net.NetworkInterface.getNetworkInterfaces()
            while (interfaces.hasMoreElements()) {
                val iface = interfaces.nextElement()
                if (!iface.isUp || iface.isLoopback) continue
                val addresses = iface.inetAddresses
                while (addresses.hasMoreElements()) {
                    val addr = addresses.nextElement()
                    if (addr is java.net.Inet4Address &&
                        !addr.isLoopbackAddress && !addr.isLinkLocalAddress
                    ) {
                        addr.hostAddress?.let {
                            if (it !in result) result.add(it)
                        }
                    }
                }
            }
        }
        return result
    }

    /** 组装本机 OOB 引导包(offer/answer);字段与 Apple/Dart 一致。 */
    private fun makeOobBlob(
        current: LlCore.Engine, type: String, token: String,
    ): String {
        val info = current.call("pairing.myInfo").optJSONObject("info")
            ?: throw LlCoreException(-103, "pairing.myInfo", "内核未返回 info")
        val port = info.optInt("port", TransportSettings.DEFAULT_GRPC_PORT)
        val relay = _transportSettings.value.normalizedRendezvousUrl
        val apiJson = JSONObject()
            .put("type", type)
            .put("deviceId", info.optString("deviceId"))
            .put("deviceName", info.optString("deviceName"))
            .put("platform", info.optString("platform"))
            .put("fingerprint", info.optString("certFingerprint"))
            .put("deviceModel", info.optString("deviceModel"))
            .put("certDer", info.optString("certDerBase64"))
            .put("token", token)
            .put("sdp", JSONObject.NULL)
            .put("candidates", JSONArray())
            .put(
                "rendezvousUrl",
                if (relay.isEmpty()) JSONObject.NULL else relay,
            )
            .put(
                "addresses",
                JSONArray(localIPv4Addresses().map { "$it:$port" }),
            )
            .put("createdAtMs", System.currentTimeMillis())
        return LlCore.oobEncode(apiJson)
    }

    /**
     * 生成本机配对引导码(pairing.beginRemoteOffer + myInfo 组装
     * offer)。10 分钟有效;重复生成使上一份失效(内核只保留一份)。
     */
    fun makeOfferBlob(onResult: (String?, String?) -> Unit) {
        val current = engineOrNotice()
            ?: return onResult(null, "内核未连接,无法生成配对二维码")
        scope.launch {
            val result = runCatching {
                val token = current.call("pairing.beginRemoteOffer")
                    .optString("offerToken")
                check(token.isNotEmpty()) { "pairing.beginRemoteOffer 未返回 offerToken" }
                makeOobBlob(current, "offer", token)
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it, null) },
                    onFailure = { onResult(null, "生成配对二维码失败:${it.message}") },
                )
            }
        }
    }

    /**
     * 生成本机局域网配对二维码(pairing.makeLanPairCode,LLT1.):
     * 同一局域网扫码直连,不走中转;2 分钟有效、只能用一次。
     * 地址传壳枚举的局域网 IP,端口内核补实际值(缺省 47520)。
     * 回调 (code, addresses, error)。
     */
    fun makeLanPairCode(onResult: (String?, List<String>, String?) -> Unit) {
        val current = engineOrNotice()
            ?: return onResult(null, emptyList(), "内核未连接,无法生成局域网二维码")
        scope.launch {
            val result = runCatching {
                val outcome = current.call(
                    "pairing.makeLanPairCode",
                    JSONObject().put(
                        "addresses", JSONArray(localIPv4Addresses()),
                    ),
                )
                val code = outcome.optString("code")
                check(code.isNotEmpty()) { "pairing.makeLanPairCode 未返回 code" }
                val addrs = outcome.optJSONArray("addresses")
                val addresses = if (addrs == null) {
                    emptyList()
                } else {
                    (0 until addrs.length()).map { addrs.optString(it) }
                }
                code to addresses
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it.first, it.second, null) },
                    onFailure = {
                        onResult(null, emptyList(), "生成局域网二维码失败:${it.message}")
                    },
                )
            }
        }
    }

    /**
     * 本机局域网地址 "IP:端口"(多网卡列全):facade
     * pairing.localAddresses 与壳系统枚举取并集,设备页/
     * 二维码页展示供手动配对核对。回调地址列表(可空)。
     */
    fun fetchLocalAddresses(onResult: (List<String>) -> Unit) {
        val current = engine ?: return onResult(emptyList())
        scope.launch {
            val addresses = runCatching {
                val outcome = current.call("pairing.localAddresses")
                val port = outcome.optInt(
                    "grpcPort", TransportSettings.DEFAULT_GRPC_PORT,
                )
                val merged = mutableListOf<String>()
                val arr = outcome.optJSONArray("addresses")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        arr.optString(i).takeIf { it.isNotEmpty() }
                            ?.let { if (it !in merged) merged.add(it) }
                    }
                }
                for (ip in localIPv4Addresses()) {
                    val text = "$ip:$port"
                    if (text !in merged) merged.add(text)
                }
                merged.toList()
            }.getOrDefault(emptyList())
            withContext(Dispatchers.Main) { onResult(addresses) }
        }
    }

    /** 撤销局域网配对码(已展示的码立即失效)。 */
    fun revokeLanPairCode() {
        val current = engine ?: return
        scope.launch { runCatching { current.call("pairing.revokeLanPairCode") } }
    }

    /** 放弃进行中的邀请(pairing.cancelRemoteOffer)。 */
    fun cancelRemoteOffer() {
        val current = engine ?: return
        scope.launch { runCatching { current.call("pairing.cancelRemoteOffer") } }
    }

    /**
     * 处理扫到/粘贴的引导码:offer 入账后组 answer,优先经中转
     * 推回(对方声明的中转与本机一致且已连接),否则直连回传其
     * addresses(异步,结果经 answerDeliveryResult 事件);自动
     * 回传未确认时返回 answerBlob 供界面展示应答码兜底。
     * answer 直接入账(令牌回显校验在内核)。
     */
    fun acceptScannedBlob(
        text: String,
        onResult: (ScanPairOutcome?, String?) -> Unit,
    ) {
        val current = engineOrNotice()
            ?: return onResult(null, "内核未连接,无法配对")
        scope.launch {
            val result = runCatching {
                // base45 字母表含空格,只剥换行类空白,不 trim 空格。
                val blob = text.replace("\r", "").replace("\n", "")
                    .replace("\t", "")
                check(blob.isNotEmpty()) { "配对码为空" }
                // 局域网码(LLT1.)与远程引导码(LLB.)自动识别:
                // 局域网码直连对方 gRPC 配对,不经中转、无应答码。
                if (blob.startsWith("LLT1.")) {
                    val outcome = current.call(
                        "pairing.acceptLanPairCode",
                        JSONObject().put("code", blob),
                    )
                    check(outcome.optBoolean("accepted")) {
                        outcome.optString("message").ifEmpty { "对方拒绝配对" }
                    }
                    refreshInternal()
                    val name = outcome.optJSONObject("peerInfo")
                        ?.optString("deviceName")?.ifEmpty { null }
                        ?: "对方设备"
                    return@runCatching ScanPairOutcome(
                        "已通过局域网与「$name」配对成功(直连,未走中转)",
                    )
                }
                val decoded = LlCore.oobDecode(blob)
                val type = decoded.optString("type")
                val peerName = decoded.optString("deviceName")
                    .ifEmpty { "对方设备" }
                when (type) {
                    "answer" -> {
                        current.call(
                            "pairing.acceptRemoteAnswer",
                            JSONObject().put("blob", blob),
                        )
                        refreshInternal()
                        ScanPairOutcome("已与「$peerName」配对成功")
                    }
                    "offer" -> {
                        current.call(
                            "pairing.acceptRemoteOffer",
                            JSONObject().put("blob", blob),
                        )
                        refreshInternal()
                        val token = decoded.optString("token")
                        val answer = makeOobBlob(current, "answer", token)
                        val offerRelay = decoded.optString("rendezvousUrl")
                        val myRelay =
                            _transportSettings.value.normalizedRendezvousUrl
                        val relayConnected = (_state.value as? EngineState.Ready)
                            ?.transport?.rendezvousConnected == true
                        val peerId = decoded.optString("deviceId")
                        if (offerRelay.isNotEmpty() && offerRelay == myRelay &&
                            relayConnected && peerId.isNotEmpty()
                        ) {
                            val sent = runCatching {
                                current.call(
                                    "rendezvous.sendPairAnswer",
                                    JSONObject().put("to", peerId)
                                        .put("blob", answer),
                                )
                            }
                            if (sent.isSuccess) {
                                return@runCatching ScanPairOutcome(
                                    "已与「$peerName」配对,应答已通过中转回传",
                                )
                            }
                            // 中转回传失败继续直连/人工,不吞原因:
                            // 最终文案会说明需对方扫应答码。
                        }
                        val fingerprint = decoded.optString("fingerprint")
                        var directAttempts = 0
                        val addresses = decoded.optJSONArray("addresses")
                        if (addresses != null) {
                            for (i in 0 until addresses.length()) {
                                val address = addresses.optString(i)
                                val split = address.lastIndexOf(':')
                                if (split <= 0) continue
                                val host = address.substring(0, split)
                                val port = address.substring(split + 1)
                                    .toIntOrNull() ?: continue
                                val started = runCatching {
                                    current.call(
                                        "pairing.deliverAnswerAt",
                                        JSONObject()
                                            .put("host", host)
                                            .put("port", port)
                                            .put("answerBlob", answer)
                                            .put(
                                                "expectedFingerprint",
                                                fingerprint,
                                            ),
                                    )
                                }
                                if (started.isSuccess) directAttempts++
                            }
                        }
                        ScanPairOutcome(
                            message = if (directAttempts > 0) {
                                "已与「$peerName」配对,正在自动回传应答;" +
                                    "若对方未收到,让对方扫下面的应答码"
                            } else {
                                "已与「$peerName」配对,请让对方扫下面的应答码完成双向配对"
                            },
                            answerBlob = answer,
                        )
                    }
                    else -> throw IllegalStateException(
                        "引导码类型未知(type=${type.ifEmpty { "空" }})," +
                            "请确认扫的是 LittleLaw 配对码",
                    )
                }
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it, null) },
                    onFailure = { onResult(null, "配对失败:${it.message}") },
                )
            }
        }
    }

    /** 手动 IP 配对(发现不到时兜底):先探测再直连发起配对。 */
    fun requestPairAt(host: String, port: Int) {
        val current = engineOrNotice() ?: return
        val trimmed = host.trim()
        if (trimmed.isEmpty() || port !in 1..65535) {
            showNotice("请输入对方的局域网 IP 和端口(默认 47520)")
            return
        }
        scope.launch {
            runCatching { current.call("engine.probeDevice", JSONObject().put("host", trimmed)) }
            runCatching {
                current.call(
                    "pairing.requestPair",
                    JSONObject().put("host", trimmed).put("port", port),
                )
            }.fold(
                onSuccess = {
                    showNotice("已向 $trimmed:$port 发起配对,等对方确认安全码")
                },
                onFailure = {
                    showNotice(
                        "手动 IP 配对失败:${it.message}。" +
                            "请确认对方 LittleLaw 已打开、IP/端口正确、同一网络",
                    )
                },
            )
        }
    }

    // ---- 群组(engine.createGroup 等 live facade) ----

    fun createGroup(name: String, memberIds: List<String>) {
        val current = engineOrNotice() ?: return
        if (name.isBlank()) {
            showNotice("群名不能为空")
            return
        }
        scope.launch {
            runCatching {
                current.call(
                    "engine.createGroup",
                    JSONObject().put("name", name.trim())
                        .put("memberDeviceIds", JSONArray(memberIds)),
                )
            }.fold(
                onSuccess = {
                    refreshInternal()
                    showNotice("群「${name.trim()}」已创建")
                },
                onFailure = { showNotice("创建群失败:${it.message}") },
            )
        }
    }

    fun renameGroup(groupId: String, name: String) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "engine.renameGroup",
                    JSONObject().put("groupId", groupId).put("name", name.trim()),
                )
            }.fold(
                onSuccess = { refreshInternal(); showNotice("群已改名") },
                onFailure = { showNotice("群改名失败:${it.message}") },
            )
        }
    }

    fun leaveGroup(groupId: String, dissolve: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    if (dissolve) "engine.dissolveGroup" else "engine.leaveGroup",
                    JSONObject().put("groupId", groupId),
                )
            }.fold(
                onSuccess = {
                    refreshInternal()
                    showNotice(if (dissolve) "群已解散" else "已退出群")
                },
                onFailure = {
                    showNotice("${if (dissolve) "解散群" else "退群"}失败:${it.message}")
                },
            )
        }
    }

    // ---- 消息操作与搜索 ----

    /** 全文搜索(store.searchMessages);结果回调消息列表。 */
    fun searchMessages(
        query: String,
        onResult: (List<ChatMessage>, String?) -> Unit,
    ) {
        val current = engine
            ?: return onResult(emptyList(), "内核未连接,无法搜索")
        if (query.isBlank()) return onResult(emptyList(), null)
        scope.launch {
            val result = runCatching {
                parseMessages(
                    current.call(
                        "store.searchMessages",
                        JSONObject().put("query", query.trim())
                            .put("limit", 100),
                    ),
                )
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it, null) },
                    onFailure = { onResult(emptyList(), "搜索失败:${it.message}") },
                )
            }
        }
    }

    fun editMessage(msgId: String, text: String) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "sync.editMessage",
                    JSONObject().put("msgId", msgId).put("text", text),
                )
            }.fold(
                onSuccess = { refreshInternal() },
                onFailure = { showNotice("编辑消息失败:${it.message}") },
            )
        }
    }

    fun deleteMessage(conversation: ConversationItem, msgId: String) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                if (conversation.isGroup) {
                    current.call(
                        "sync.deleteGroupMessages",
                        JSONObject().put("groupId", conversation.groupId)
                            .put("msgIds", JSONArray(listOf(msgId))),
                    )
                } else {
                    current.call(
                        "sync.deleteMessages",
                        JSONObject().put("peerId", conversation.peerId)
                            .put("msgIds", JSONArray(listOf(msgId))),
                    )
                }
            }.fold(
                onSuccess = { refreshInternal(); showNotice("消息已删除") },
                onFailure = { showNotice("删除消息失败:${it.message}") },
            )
        }
    }

    fun setReaction(conversation: ConversationItem, msgId: String, emoji: String) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "sync.setReaction",
                    JSONObject().put("convKey", conversation.convKey)
                        .put("msgId", msgId).put("emoji", emoji),
                )
            }.onFailure { showNotice("回应失败:${it.message}") }
        }
    }

    fun resendMessage(msgId: String) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "sync.resendMessage",
                    JSONObject().put("msgId", msgId),
                )
            }.fold(
                onSuccess = { refreshInternal(); showNotice("已重新发送") },
                onFailure = { showNotice("重发失败:${it.message}") },
            )
        }
    }

    /** 群剪贴板同步(sync.sendGroupClipboard)。 */
    fun sendGroupClipboard(groupId: String, text: String) {
        val current = engineOrNotice() ?: return
        if (text.isEmpty()) {
            showNotice("本机剪贴板没有文本,未同步")
            return
        }
        scope.launch {
            runCatching {
                current.call(
                    "sync.sendGroupClipboard",
                    JSONObject().put("groupId", groupId).put("text", text),
                )
            }.fold(
                onSuccess = { showNotice("剪贴板已同步到群成员") },
                onFailure = { showNotice("同步剪贴板失败:${it.message}") },
            )
        }
    }

    // ---- 文件接收/取消 ----

    /** 手动拉取文件(transfer.receiveFile;自动接收关时用)。 */
    fun receiveFile(peerId: String, msgId: String) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "transfer.receiveFile",
                    JSONObject().put("peerId", peerId).put("msgId", msgId),
                )
            }.fold(
                onSuccess = { showNotice("已开始接收文件") },
                onFailure = { showNotice("接收文件失败:${it.message}") },
            )
        }
    }

    fun cancelReceive(fileId: String) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "transfer.cancelReceive",
                    JSONObject().put("fileId", fileId),
                )
            }.fold(
                onSuccess = { refreshInternal(); showNotice("已取消接收") },
                onFailure = { showNotice("取消接收失败:${it.message}") },
            )
        }
    }

    // ---- 通话(约定 call.*;内核未提供时如实报错) ----

    fun refreshCallState() {
        val current = engine ?: return
        scope.launch {
            runCatching { current.call("call.state") }.fold(
                onSuccess = { outcome ->
                    webrtc.handleCallOutcome(outcome)
                    val call = parseCallState(outcome)
                    _callState.value = call
                    callMedia.sync(call)
                    webrtc.syncCall(call)
                    if (call.state == "incoming" &&
                        call.peerId.isNotEmpty()
                    ) {
                        _callAlert.value = call.peerId
                    } else if (call.state != "incoming") {
                        _callAlert.value = null
                    }
                },
                onFailure = {
                    _callState.value = CallStateInfo(unavailable = it.message)
                },
            )
        }
    }

    fun callRequest(peer: PeerInfo, video: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "call.request",
                    JSONObject().put("peerId", peer.deviceId)
                        .put("video", video),
                )
            }.fold(
                onSuccess = { outcome ->
                    val routed = outcome.optBoolean("transportRouted", true)
                    _callState.value = parseCallState(outcome).let {
                        if (it.state == "idle") {
                            it.copy(
                                state = "outgoing",
                                peerId = peer.deviceId,
                                video = video,
                            )
                        } else {
                            it
                        }
                    }
                    showNotice(
                        if (routed) {
                            "正在呼叫 ${peer.displayName}(${peer.routeText})…"
                        } else {
                            "呼叫信令已排队:中转未连接,对方可能收不到," +
                                "请确认连接模式/中转状态"
                        },
                    )
                    refreshCallState()
                },
                onFailure = {
                    _callState.value = CallStateInfo(
                        peerId = peer.deviceId,
                        video = video,
                        unavailable = it.message,
                        lastReason = it.message ?: "",
                    )
                    showNotice("通话未发出:${it.message}")
                },
            )
        }
    }

    fun callRespond(peerId: String, accept: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "call.respond",
                    JSONObject().put("peerId", peerId).put("accept", accept),
                )
            }.fold(
                onSuccess = { outcome ->
                    webrtc.handleCallOutcome(outcome)
                    _callAlert.value = null
                    if (!accept) showNotice("已拒绝通话")
                    refreshCallState()
                    refreshInternal()
                },
                onFailure = {
                    // 回应失败保留弹窗,可重试,不假装已接听/拒绝。
                    showNotice(
                        "${if (accept) "接听" else "拒绝"}未发出:${it.message}",
                    )
                },
            )
        }
    }

    fun callEnd(peerId: String) {
        webrtc.stopCall("本机挂断")
        val current = engine ?: return
        scope.launch {
            runCatching {
                current.call(
                    "call.end",
                    JSONObject().put("peerId", peerId),
                )
            }.fold(
                onSuccess = { showNotice("通话已结束") },
                onFailure = {
                    showNotice("挂断信令未发出:${it.message}(本地状态以内核为准)")
                },
            )
            _callAlert.value = null
            refreshCallState()
            refreshInternal()
        }
    }

    /** 静音开关(call.setMuted;失败原因提示且状态以回读为准)。 */
    fun callSetMuted(muted: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "call.setMuted",
                    JSONObject().put("muted", muted),
                )
            }.fold(
                onSuccess = {
                    _callState.value = _callState.value.copy(muted = muted)
                    refreshCallState()
                },
                onFailure = { showNotice("静音切换未生效:${it.message}") },
            )
        }
    }

    /** 摄像头开关(call.setCameraOff)。 */
    fun callSetCameraOff(cameraOff: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "call.setCameraOff",
                    JSONObject().put("cameraOff", cameraOff),
                )
            }.fold(
                onSuccess = {
                    _callState.value =
                        _callState.value.copy(cameraOff = cameraOff)
                    refreshCallState()
                },
                onFailure = { showNotice("摄像头切换未生效:${it.message}") },
            )
        }
    }

    fun dismissCallAlert() {
        _callAlert.value = null
    }

    // ---- 远控画面帧(约定 remote.frameLatest/frameStop) ----

    /** 拉最新一帧;无新帧返回 null 不是错误,内核未提供抛错带原因。 */
    suspend fun remoteFrameLatest(peerId: String): RemoteFrameInfo? {
        val current = engine
            ?: throw LlCoreException(-102, "remote.frameLatest", "引擎未启动")
        return withContext(Dispatchers.IO) {
            val outcome = current.call(
                "remote.frameLatest",
                JSONObject().put("peerId", peerId),
            )
            val frame = outcome.optJSONObject("frame") ?: return@withContext null
            val data = frame.optString("dataBase64")
                .ifEmpty { frame.optString("payloadBase64") }
            if (data.isEmpty()) return@withContext null
            RemoteFrameInfo(
                width = frame.optInt("width"),
                height = frame.optInt("height"),
                format = frame.optString("format")
                    .ifEmpty { frame.optString("codec", "jpeg") },
                dataBase64 = data,
                atMs = frame.optLong("atMs")
                    .takeIf { it > 0 } ?: frame.optLong("timestampMs")
                    .takeIf { it > 0 } ?: frame.optLong("sequence"),
            )
        }
    }

    fun remoteFrameStop(peerId: String) {
        val current = engine ?: return
        scope.launch {
            runCatching {
                current.call(
                    "remote.frameStop",
                    JSONObject().put("peerId", peerId),
                )
            }
        }
    }

    /**
     * 被控截屏 JPEG 帧上行(remote.sendMediaFrame,codec=jpeg,
     * 每帧关键帧;内核自动投递,主控 frameLatest 取 jpeg)。
     * 同步调用(截屏线程),返回 null=已接受,否则丢弃/失败原因。
     */
    fun remoteSendMediaFrame(
        jpeg: ByteArray, width: Int, height: Int, sequence: Long,
    ): String? {
        val current = engine ?: return "引擎未启动"
        val ready = _state.value as? EngineState.Ready
        val hostActive = (ready?.remote?.state == "active" &&
            ready.remote.role != "controller") ||
            ready?.publicRemote?.hostState == "active"
        if (!hostActive) return "被控会话未建立"
        return runCatching {
            val outcome = current.call(
                "remote.sendMediaFrame",
                JSONObject()
                    .put("codec", "jpeg")
                    .put("keyframe", true)
                    .put("sequence", sequence)
                    .put("width", width)
                    .put("height", height)
                    .put("timestampMs", System.currentTimeMillis())
                    .put(
                        "payloadBase64",
                        android.util.Base64.encodeToString(
                            jpeg, android.util.Base64.NO_WRAP,
                        ),
                    ),
            )
            val dropped = outcome.optString("droppedReason")
            when {
                dropped.isNotEmpty() -> dropped
                outcome.has("sent") && !outcome.optBoolean("sent") ->
                    "内核未接受该帧"
                else -> null
            }
        }.getOrElse { it.message ?: "sendMediaFrame 失败" }
    }

    /**
     * 通话音/视频帧上行(call.sendMediaFrame:音频 pcm16 16k
     * 单声道,视频 jpeg 关键帧;内核自动投递,对端收
     * callMediaFrame 事件)。同步调用(采集线程),返回
     * null=已接受,否则丢弃/失败原因(muted/cameraOff/
     * notInCall 等,采集侧据此停发不刷屏)。
     */
    fun callSendMediaFrame(
        kind: String, codec: String, payload: ByteArray,
        width: Int = 0, height: Int = 0,
    ): String? {
        val current = engine ?: return "引擎未启动"
        return runCatching {
            val outcome = current.call(
                "call.sendMediaFrame",
                JSONObject()
                    .put("kind", kind)
                    .put("codec", codec)
                    .put("keyframe", kind == "video")
                    .put("width", width)
                    .put("height", height)
                    .put("timestampMs", System.currentTimeMillis())
                    .put(
                        "payloadBase64",
                        android.util.Base64.encodeToString(
                            payload, android.util.Base64.NO_WRAP,
                        ),
                    ),
            )
            val dropped = outcome.optString("droppedReason")
            when {
                dropped.isNotEmpty() -> dropped
                outcome.has("accepted") &&
                    !outcome.optBoolean("accepted") -> "内核未接受该帧"
                else -> null
            }
        }.getOrElse { it.message ?: "call.sendMediaFrame 失败" }
    }

    // ---- 公网临时协助(remote.public*) ----

    /** 开启临时协助并签发一次性验证码;回调 (publicId, code, error)。 */
    fun publicEnable(onResult: (String?, String?, String?) -> Unit) {
        val current = engineOrNotice()
            ?: return onResult(null, null, "内核未连接")
        scope.launch {
            val result = runCatching {
                current.call(
                    "remote.publicEnable",
                    JSONObject().put("requireClickConfirm", true)
                        .put("permissions", permissionsJson()),
                )
            }
            refreshInternal()
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = {
                        onResult(
                            it.optString("publicId"), it.optString("code"), null,
                        )
                    },
                    onFailure = { onResult(null, null, "开启临时协助失败:${it.message}") },
                )
            }
        }
    }

    fun publicIssueCode(onResult: (String?, String?) -> Unit) {
        val current = engineOrNotice() ?: return onResult(null, "内核未连接")
        scope.launch {
            val result = runCatching { current.call("remote.publicIssueCode") }
            refreshInternal()
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it.optString("code"), null) },
                    onFailure = { onResult(null, "签发验证码失败:${it.message}") },
                )
            }
        }
    }

    fun publicDisable() {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching { current.call("remote.publicDisable") }.fold(
                onSuccess = {
                    refreshInternal()
                    showNotice("临时协助已关闭,验证码已作废")
                },
                onFailure = { showNotice("关闭临时协助失败:${it.message}") },
            )
        }
    }

    /** 用对方 9 位 ID + 一次性验证码申请临时协助。 */
    fun publicRequest(deviceId: String, code: String) {
        val current = engineOrNotice() ?: return
        if (deviceId.isBlank() || code.isBlank()) {
            showNotice("请输入对方的 9 位协助 ID 和一次性验证码")
            return
        }
        scope.launch {
            runCatching {
                current.call(
                    "remote.publicRequest",
                    JSONObject().put("deviceId", deviceId.trim())
                        .put("code", code.trim())
                        .put("permissions", permissionsJson()),
                )
            }.fold(
                onSuccess = {
                    appendRemoteLog("已向临时协助 ID $deviceId 发出申请")
                    refreshInternal()
                    showNotice("临时协助申请已发出,等待对方确认")
                },
                onFailure = { showNotice("临时协助申请未发出:${it.message}") },
            )
        }
    }

    fun publicRespond(accept: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "remote.publicRespond",
                    JSONObject().put("accept", accept)
                        .put("permissions", permissionsJson()),
                )
            }.fold(
                onSuccess = {
                    refreshInternal()
                    showNotice(if (accept) "已接受临时协助" else "已拒绝临时协助")
                },
                onFailure = { showNotice("临时协助回应未发出:${it.message}") },
            )
        }
    }

    fun publicEnd() {
        RemoteSessionController.disconnect(appContext, "临时协助结束")
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching { current.call("remote.publicEnd") }.fold(
                onSuccess = { refreshInternal(); showNotice("临时协助已结束") },
                onFailure = { showNotice("结束临时协助失败:${it.message}") },
            )
        }
    }

    // ---- 备份与恢复(停引擎 -> 打包/换文件 -> 重启引擎) ----

    /**
     * 导出加密备份。备份期间引擎短暂停机(连接中断数秒),
     * 完成后自动重启。回调 (LLBK 字节, error)。
     */
    fun exportBackup(passphrase: String, onResult: (ByteArray?, String?) -> Unit) {
        scope.launch {
            val result = runCatching {
                stopEngineForBackup()
                try {
                    BackupManager.createBackup(dataDirFile(), passphrase)
                } finally {
                    restartEngine()
                }
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(it, null) },
                    onFailure = { onResult(null, "备份失败:${it.message}") },
                )
            }
        }
    }

    /**
     * 恢复加密备份:先解密校验(不动数据),通过后停引擎换文件
     * (带回滚)再重启。恢复会覆盖本机身份与消息库。
     */
    fun restoreBackup(
        packed: ByteArray, passphrase: String,
        onResult: (String?) -> Unit,
    ) {
        scope.launch {
            val result = runCatching {
                val contents = BackupManager.decodeBackup(packed, passphrase)
                stopEngineForBackup()
                try {
                    BackupManager.applyRestore(dataDirFile(), contents)
                } finally {
                    restartEngine()
                }
            }
            withContext(Dispatchers.Main) {
                result.fold(
                    onSuccess = { onResult(null) },
                    onFailure = { onResult("恢复失败:${it.message}") },
                )
            }
        }
    }

    @Synchronized
    private fun stopEngineForBackup() {
        pollJob?.cancel()
        pollJob = null
        engine?.close()
        engine = null
    }

    /**
     * 远控输入注入:mouse_button 按下=点按,wheel=滑动,
     * text_input=文本注入,clipboard=写本机剪贴板(权限开时)。
     * 全部先过 RemoteGate Active 会话;无障碍未开/门控拒绝只
     * 记一次日志如实标注,不假装已操作。
     */
    private fun injectRemoteInput(event: JSONObject?) {
        if (event == null) return
        val sessionId = RemoteSessionController.gate.activeSessionId()
        if (sessionId == null) {
            if (!remoteInputLogged) {
                remoteInputLogged = true
                appendRemoteLog("收到对方操作事件,但本机门控未批准,未执行")
            }
            return
        }
        val kind = event.optString("kind")
        val x = event.optDouble("x", -1.0).toFloat()
        val y = event.optDouble("y", -1.0).toFloat()
        val result: RemoteGate.Result? = when (kind) {
            "mouse_button" -> if (event.optBoolean("pressed")) {
                RemoteSessionController.injectTap(sessionId, x, y)
            } else {
                null
            }
            // DataChannel 直达的 UI 形状(不过内核转换):
            // 点按在 pointerDown 注入,拖动以 swipe 近似
            // (无障碍手势无法做持续按住拖拽,如实近似)。
            "pointerDown" -> {
                dragStart = x to y
                RemoteSessionController.injectTap(sessionId, x, y)
            }
            "pointerMove" -> null
            "pointerUp" -> {
                val start = dragStart
                dragStart = null
                if (start != null &&
                    (kotlin.math.abs(start.first - x) > 0.02f ||
                        kotlin.math.abs(start.second - y) > 0.02f)
                ) {
                    RemoteSessionController.injectSwipe(
                        sessionId, start.first, start.second, x, y, 300,
                    )
                } else {
                    null
                }
            }
            "wheel" -> {
                // facade 形状 deltaYMilli;DC/UI 形状 deltaY(格)。
                val dy = if (event.has("deltaYMilli")) {
                    event.optLong("deltaYMilli") / 1000f
                } else {
                    event.optDouble("deltaY", 0.0).toFloat()
                }
                val toY = (y - dy * 0.1f).coerceIn(0f, 1f)
                RemoteSessionController.injectSwipe(
                    sessionId, x, y, x, toY, 300,
                )
            }
            "text_input", "textInput" -> RemoteSessionController.injectText(
                sessionId, event.optString("text"),
            )
            "keyDown" -> {
                // Qt::Key 语义:Esc=返回,其余带 text 的按键
                // 以文本注入近似(无障碍无物理键盘注入)。
                val text = event.optString("text")
                when {
                    event.optInt("key") == 0x01000000 ->
                        RemoteSessionController.injectGlobalAction(
                            sessionId,
                            dev.littlelaw.android.remote
                                .RemoteAccessibilityService
                                .GlobalAction.BACK,
                        )
                    text.isNotEmpty() && text.all { it >= ' ' } ->
                        RemoteSessionController.injectText(sessionId, text)
                    else -> null
                }
            }
            "keyUp" -> null
            "clipboard" -> {
                if (permClipboard) {
                    val data = if (event.optString("dataBase64")
                            .isNotEmpty()
                    ) {
                        android.util.Base64.decode(
                            event.optString("dataBase64"),
                            android.util.Base64.DEFAULT,
                        )
                    } else {
                        event.optString("text").toByteArray(Charsets.UTF_8)
                    }
                    val clipboard = appContext.getSystemService(
                        android.content.ClipboardManager::class.java,
                    )
                    clipboard?.setPrimaryClip(
                        android.content.ClipData.newPlainText(
                            "LittleLaw", String(data, Charsets.UTF_8),
                        ),
                    )
                    appendRemoteLog("已同步对方剪贴板到本机")
                }
                null
            }
            "key" -> {
                // code 为 Qt::Key 语义;只映射全局键,其余如实标注。
                when (event.optInt("code")) {
                    0x01000000 -> RemoteSessionController.injectGlobalAction(
                        sessionId,
                        dev.littlelaw.android.remote.RemoteAccessibilityService
                            .GlobalAction.BACK,
                    )
                    else -> null
                }
            }
            else -> null
        }
        if (result is RemoteGate.Result.Rejected && !remoteInputLogged) {
            remoteInputLogged = true
            appendRemoteLog("对方操作未执行:${result.detail}")
        }
    }

    private fun notifyIfEnabled(key: String, title: String, text: String) {
        if (NotificationPrefs.isEnabled(appContext, key)) {
            dev.littlelaw.android.remote.RemoteNotifications
                .postAlert(appContext, title, text)
        }
    }

    /** 通用分发入口(远控信令等);失败抛 LlCoreException 带原因。 */
    suspend fun call(method: String, fields: JSONObject = JSONObject()): JSONObject =
        withContext(Dispatchers.IO) {
            val current = engine
                ?: throw LlCoreException(-102, method, "引擎未启动或启动失败,见工作台错误提示")
            val outcome = current.call(method, fields)
            handleEvents(outcome)
            webrtc.handleCallOutcome(outcome)
            outcome
        }

    private fun syncKeepAliveService() {
        val settings = _transportSettings.value
        if (settings.enabled && settings.keepAliveInBackground) {
            KeepAliveService.start(appContext)
        } else {
            KeepAliveService.stop(appContext)
        }
    }

    private fun acquireForegroundMulticastLock() {
        val settings = _transportSettings.value
        if (!settings.enabled || !settings.discoveryEnabled) return
        if (foregroundMulticastLock?.isHeld == true) return
        val wifi = appContext.getSystemService(WifiManager::class.java)
        foregroundMulticastLock =
            wifi?.createMulticastLock("littlelaw-discovery-fg")?.apply {
                setReferenceCounted(false)
                acquire()
            }
    }

    private fun releaseForegroundMulticastLock() {
        if (foregroundMulticastLock?.isHeld == true) {
            foregroundMulticastLock?.release()
        }
        foregroundMulticastLock = null
    }

    // ---- 解析(store./sync. 裸结果已被 LlCore.call 包成 {"result":...}) ----

    private fun resultArray(outcome: JSONObject): JSONArray =
        outcome.optJSONArray("result") ?: JSONArray()

    private fun parsePeers(outcome: JSONObject): List<PeerInfo> {
        val array = outcome.optJSONArray("result")
            ?: outcome.optJSONArray("peers") ?: JSONArray()
        return List(array.length()) { i ->
            val p = array.getJSONObject(i)
            PeerInfo(
                deviceId = p.optString("deviceId"),
                deviceName = p.optString("deviceName"),
                platform = p.optString("platform"),
                deviceModel = p.optString("deviceModel"),
                certFingerprint = p.optString("certFingerprint"),
                isSelf = p.optBoolean("isSelfDevice"),
                lastHost = p.optString("lastHost"),
                lastPort = p.optInt("lastPort"),
                pairedAtMs = p.optLong("pairedAtMs"),
                lastSeenMs = p.optLong("lastSeenMs"),
                route = p.optString("route"),
                routeLabel = p.optString("routeLabel"),
            )
        }
    }

    private fun parseGroups(outcome: JSONObject): List<GroupInfo> {
        val array = resultArray(outcome)
        return List(array.length()) { i ->
            val g = array.getJSONObject(i)
            val members = g.optJSONArray("memberIds")
            GroupInfo(
                id = g.optString("id"),
                name = g.optString("name"),
                memberIds = if (members == null) {
                    emptyList()
                } else {
                    List(members.length()) { members.optString(it) }
                },
            )
        }
    }

    private fun buildConversations(
        myId: String,
        peers: List<PeerInfo>,
        groups: List<GroupInfo>,
        outcome: JSONObject,
    ): List<ConversationItem> {
        val groupNames = groups.associate { it.id to it.name }
        fun peerName(deviceId: String): String =
            peers.firstOrNull { it.deviceId == deviceId }?.displayName
                ?: if (deviceId.isEmpty()) "未知设备" else deviceId.take(8) + "…"
        val array = resultArray(outcome)
        val items = mutableListOf<ConversationItem>()
        val seen = mutableSetOf<String>()
        for (i in 0 until array.length()) {
            val s = array.getJSONObject(i)
            val convId = s.optString("convId")
            seen.add(convId)
            val preview = previewOf(
                s.optInt("kind"), s.optString("text"),
                s.optString("fileName"),
            )
            if (convId.startsWith("g:")) {
                val groupId = convId.substring(2)
                items.add(
                    ConversationItem(
                        convId = convId,
                        name = groupNames[groupId] ?: "群聊",
                        preview = preview,
                        atMs = s.optLong("atMs"),
                        unread = s.optInt("unread"),
                        isGroup = true,
                        groupId = groupId,
                    ),
                )
            } else {
                val parts = convId.split(":")
                val peerId = if (parts.size == 2) {
                    if (parts[0] == myId) parts[1] else parts[0]
                } else {
                    null
                }
                items.add(
                    ConversationItem(
                        convId = convId,
                        name = peerId?.let { peerName(it) } ?: convId,
                        preview = preview,
                        atMs = s.optLong("atMs"),
                        unread = s.optInt("unread"),
                        isGroup = false,
                        peerId = peerId,
                    ),
                )
            }
        }
        items.sortByDescending { it.atMs }
        // 无消息的已配对设备/群补入口(convIdFor=排序后 "a:b")。
        for (peer in peers) {
            val convId = if (myId < peer.deviceId) {
                "$myId:${peer.deviceId}"
            } else {
                "${peer.deviceId}:$myId"
            }
            if (convId in seen) continue
            items.add(
                ConversationItem(
                    convId = convId, name = peer.displayName,
                    preview = "还没有消息", atMs = 0, unread = 0,
                    isGroup = false, peerId = peer.deviceId,
                ),
            )
        }
        for (group in groups) {
            val convId = "g:${group.id}"
            if (convId in seen) continue
            items.add(
                ConversationItem(
                    convId = convId,
                    name = group.name.ifEmpty { "群聊" },
                    preview = "还没有消息", atMs = 0, unread = 0,
                    isGroup = true, groupId = group.id,
                ),
            )
        }
        return items
    }

    private fun parseMessages(outcome: JSONObject): List<ChatMessage> {
        val array = resultArray(outcome)
        return List(array.length()) { i ->
            val m = array.getJSONObject(i)
            ChatMessage(
                msgId = m.optString("msgId"),
                convId = m.optString("convId"),
                senderId = m.optString("senderId"),
                createdAtMs = m.optLong("createdAtMs"),
                kind = m.optInt("kind"),
                text = m.optString("text"),
                fileId = m.optString("fileId"),
                fileName = m.optString("fileName"),
                fileSize = if (m.has("fileSize") && !m.isNull("fileSize")) {
                    m.optLong("fileSize")
                } else {
                    -1
                },
                filePath = m.optString("filePath"),
                fileState = m.optInt("fileState"),
                durationMs = m.optLong("durationMs"),
                read = m.optBoolean("read"),
                sendState = m.optInt("sendState"),
                edited = m.optBoolean("edited"),
            )
        }
    }

    private fun parsePending(outcome: JSONObject): List<PendingPairRequest> {
        val array = outcome.optJSONArray("pending") ?: JSONArray()
        return List(array.length()) { i ->
            val p = array.getJSONObject(i)
            val requester = p.optJSONObject("requester") ?: JSONObject()
            PendingPairRequest(
                requestId = p.optString("requestId"),
                requesterId = requester.optString("deviceId"),
                requesterName = requester.optString("deviceName"),
                requesterPlatform = requester.optString("platform"),
                pin = p.optString("pin"),
                host = p.optString("host"),
                deadlineMs = p.optLong("deadlineMs"),
            )
        }.filter { it.requestId.isNotEmpty() }
    }

    private fun parseDiscovered(outcome: JSONObject): List<DiscoveredInfo> {
        val array = outcome.optJSONArray("devices") ?: JSONArray()
        return List(array.length()) { i ->
            val d = array.getJSONObject(i)
            val info = d.optJSONObject("info") ?: JSONObject()
            DiscoveredInfo(
                deviceId = info.optString("deviceId"),
                deviceName = info.optString("deviceName"),
                platform = info.optString("platform"),
                deviceModel = info.optString("deviceModel"),
                certFingerprint = info.optString("certFingerprint"),
                host = d.optString("host"),
                port = d.optInt("port", info.optInt("port")),
                lastSeenMs = d.optLong("lastSeenMs"),
            )
        }.filter { it.deviceId.isNotEmpty() }
    }

    private fun parseRemoteState(outcome: JSONObject): RemoteStateInfo {
        val remote = outcome.optJSONObject("remote") ?: return RemoteStateInfo()
        val pending = remote.optJSONObject("pendingRequest")
        val session = remote.optJSONObject("hostSession")
            ?: remote.optJSONObject("controllerSession")
        val perms = session?.optJSONObject("permissions")
        return RemoteStateInfo(
            state = remote.optString("state", "idle"),
            role = remote.optString("role"),
            peerId = remote.optString("peerId"),
            capability = remote.optString("capability"),
            pendingPeerName = pending?.optString("peerName") ?: "",
            pendingSafetyCode = pending?.optString("safetyCode") ?: "",
            queuedSignals = remote.optInt("queuedSignals"),
            transportRouted = remote.optBoolean("transportRouted", true),
            permInput = perms?.optBoolean("input") ?: false,
            permClipboard = perms?.optBoolean("clipboard") ?: false,
            permFile = perms?.optBoolean("file") ?: false,
            pendingDeadlineMs = pending?.optLong("deadlineMs") ?: 0,
        )
    }

    private fun parseCallState(outcome: JSONObject): CallStateInfo {
        val call = outcome.optJSONObject("call") ?: return CallStateInfo(
            state = outcome.optString("state", "idle"),
        )
        return CallStateInfo(
            state = call.optString("state", "idle"),
            peerId = call.optString("peerId"),
            video = call.optBoolean("video"),
            startedAtMs = call.optLong("startedAtMs")
                .takeIf { it > 0 } ?: call.optLong("activeSinceMs"),
            muted = call.optBoolean("muted"),
            cameraOff = call.optBoolean("cameraOff"),
            lastReason = call.optString("lastReason"),
            callId = call.optString("callId"),
        )
    }

    private fun parsePublicRemote(outcome: JSONObject): PublicRemoteInfo {
        val pub = outcome.optJSONObject("public") ?: return PublicRemoteInfo()
        return PublicRemoteInfo(
            publicId = pub.optString("publicId"),
            aliasConnected = pub.optBoolean("aliasConnected"),
            codeIssued = pub.optBoolean("codeIssued"),
            codeExpiresMs = pub.optLong("codeExpiresMs"),
            requireClickConfirm = pub.optBoolean("requireClickConfirm", true),
            hostState = pub.optString("hostState", "idle"),
        )
    }

    companion object {
        fun kindTag(kind: Int): String = when (kind) {
            1 -> "[图片]"
            2 -> "[文件]"
            3 -> "[视频]"
            4 -> "[语音]"
            else -> ""
        }

        fun previewOf(kind: Int, text: String, fileName: String): String {
            val tag = kindTag(kind)
            if (tag.isEmpty()) return text
            val name = fileName.ifEmpty { text }
            return if (name.isEmpty()) tag else "$tag $name"
        }

        fun sendStateText(state: Int): String = when (state) {
            0 -> "已送达"
            1 -> "发送中"
            2 -> "发送失败"
            3 -> "已排队待投递"
            else -> "已落库"
        }

        fun fileStateText(state: Int): String = when (state) {
            1 -> "待传输"
            2 -> "传输中"
            3 -> "已完成"
            4 -> "传输失败"
            else -> "待传输"
        }
    }
}
