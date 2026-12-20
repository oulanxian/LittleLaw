package dev.littlelaw.android.core

import android.content.Context
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.provider.OpenableColumns
import dev.littlelaw.android.remote.KeepAliveService
import dev.littlelaw.android.remote.RemoteGate
import dev.littlelaw.android.remote.RemoteSessionController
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
    /** pairing.pinFor 安全码原文 6 位,无则空。 */
    val safetyCode: String = "",
) {
    val displayName: String
        get() = deviceName.ifEmpty { deviceId.take(8) + "…" }
    val online: Boolean get() = linkKind == "direct" || linkKind == "mailbox"
    val linkText: String
        get() = when (linkKind) {
            "direct" -> "在线 · 直连"
            "mailbox" -> "在线 · 中继"
            else -> "离线"
        }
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
)

/** 待授权协助申请(remoteRequested 事件 / remote.state 回放)。 */
data class RemoteIncoming(
    val peerId: String,
    val peerName: String,
    val safetyCode: String = "",
    val reason: String = "",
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

    /** 一次性提示(配对/发送结果与失败原因),App 层 Snackbar 展示。 */
    private val _notice = MutableStateFlow<String?>(null)
    val notice: StateFlow<String?> = _notice.asStateFlow()

    /** 协助权限开关(随 remote.request/respond 的 permissions 发出,
     *  与 Qt 壳默认一致:操作关、剪贴板/文件开)。 */
    @Volatile var permInput: Boolean = false
    @Volatile var permClipboard: Boolean = true
    @Volatile var permFile: Boolean = true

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
                delay(500)
                if (engine !== current) break
                val outcome = runCatching {
                    current.call("engine.pollEvents")
                }.getOrElse {
                    runCatching { current.call("engine.tick") }.getOrNull()
                }
                rounds++
                val relevant = outcome?.let { handleEvents(it) } ?: false
                if (relevant || rounds % 10 == 0) {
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
                "pairRequested" -> relevant = true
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
                "remoteRequested" -> {
                    val peerId = event.optString("peerId")
                    val name = event.optString("peerName")
                        .ifEmpty { peerNameOf(peerId) }
                    appendRemoteLog("收到 $name 的协助请求,等待你授权")
                    _remoteAlert.value = RemoteIncoming(
                        peerId = peerId,
                        peerName = name,
                        safetyCode = event.optString("safetyCode"),
                        reason = event.optString("reason"),
                    )
                    // 壳侧第二道门:仅已配对设备进待授权(内核已卡,
                    // 这里再卡一道,解绑后旧列表不放行)。
                    val ready = _state.value as? EngineState.Ready
                    if (ready != null) {
                        RemoteSessionController.onRemoteRequest(
                            peerId,
                            ready.peers.map {
                                RemoteGate.PairedPeer(
                                    it.deviceId, it.displayName, it.certFingerprint,
                                )
                            },
                        )
                    }
                    relevant = true
                }
                "remoteAccepted" -> {
                    appendRemoteLog("对方已接受协助,会话进行中(画面媒体未接)")
                    showNotice("协助会话已建立")
                    relevant = true
                }
                "remoteRejected" -> {
                    appendRemoteLog("对方拒绝了协助请求")
                    showNotice("对方拒绝了协助请求")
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
                    // 门控通过的键鼠事件交平台注入层;注入接线未完成,
                    // 只记一次日志如实标注,不假装已操作。
                    if (!remoteInputLogged) {
                        remoteInputLogged = true
                        appendRemoteLog("收到对方操作事件(本机注入未接,未执行)")
                    }
                }
                "progress" -> {
                    val fileId = event.optString("fileId")
                    if (fileId.isNotEmpty()) {
                        transferProgress[fileId] = listOf(
                            event.optLong("doneBytes"),
                            event.optLong("totalBytes"),
                        )
                        publishProgress()
                    }
                }
                "deviceDiscovered" -> {
                    val deviceId = event.optJSONObject("device")
                        ?.optJSONObject("info")?.optString("deviceId")
                    val known = (_state.value as? EngineState.Ready)
                        ?.discovered?.any { it.deviceId == deviceId } ?: false
                    if (!deviceId.isNullOrEmpty() && !known) relevant = true
                }
                "peersChanged", "peerPaired", "peerRemoved",
                "messageAdded", "messagesDeleted", "receiptsUpdated",
                "reactionsChanged", "messageStateChanged", "profileReceived",
                "groupSynced", "groupAvatarReceived", "unpairNoticeReceived",
                "fileMessageArrived", "fileCancelled", "fileStateChanged",
                "receiveFinished", "receiveFailed", "deviceExpired",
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
                val kind = runCatching {
                    current.call(
                        "sync.linkKind",
                        JSONObject().put("peerId", peer.deviceId),
                    ).optString("kind", "offline")
                }.getOrDefault("offline")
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
                peer.copy(linkKind = kind, safetyCode = pin)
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
            val remote = fetch("remote.state", RemoteStateInfo()) {
                parseRemoteState(current.call("remote.state"))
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

    private fun surfaceRemoteAlertIfNeeded(remote: RemoteStateInfo) {
        // 事件没赶上时靠 remote.state 回放待授权申请,弹窗不丢。
        if (_remoteAlert.value == null && remote.state == "incoming" &&
            remote.peerId.isNotEmpty()
        ) {
            _remoteAlert.value = RemoteIncoming(
                peerId = remote.peerId,
                peerName = remote.pendingPeerName.ifEmpty { peerNameOf(remote.peerId) },
                safetyCode = remote.pendingSafetyCode,
            )
        }
    }

    // ---- 动作(发送/配对/附件/协助);结果经 notice 回报 ----

    private fun permissionsJson(): JSONObject = JSONObject()
        .put("view", true)
        .put("input", permInput)
        .put("clipboard", permClipboard)
        .put("file", permFile)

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
     * 申请协助(remote.request)。transportRouted=false 表示中转
     * 未连、信令排队,如实标注,不假装已发出。
     */
    fun remoteRequest(peer: PeerInfo) {
        val current = engineOrNotice() ?: return
        val ready = _state.value as? EngineState.Ready
        if (ready != null && ready.remote.state != "idle") {
            showNotice("已有协助会话进行中,先断开再申请")
            return
        }
        remoteInputLogged = false
        appendRemoteLog("向 ${peer.displayName} 发起协助申请(${peer.linkText})")
        scope.launch {
            runCatching {
                current.call(
                    "remote.request",
                    JSONObject()
                        .put("peerId", peer.deviceId)
                        .put("permissions", permissionsJson()),
                )
            }.fold(
                onSuccess = { outcome ->
                    val routed = outcome.optBoolean("transportRouted", true)
                    val queued = outcome.optInt("queuedSignals")
                    appendRemoteLog(
                        if (routed) "申请已发出,等待对方授权"
                        else "中转未连接,申请信令已排队($queued 条),连上后自动发出",
                    )
                    refreshInternal()
                    showNotice(
                        if (routed) "已向 ${peer.displayName} 发出协助申请,等待对方授权"
                        else "协助申请已排队:中转未连接,连上后自动发出",
                    )
                },
                onFailure = {
                    appendRemoteLog("协助申请失败:${it.message};信令未发出")
                    refreshInternal()
                    showNotice("协助申请未发出:${it.message}")
                },
            )
        }
    }

    /** 授权/拒绝协助申请(弹窗与协助页共用)。 */
    fun remoteRespond(peerId: String, accept: Boolean) {
        val current = engineOrNotice() ?: return
        scope.launch {
            runCatching {
                current.call(
                    "remote.respond",
                    JSONObject()
                        .put("peerId", peerId)
                        .put("accept", accept)
                        .put("permissions", permissionsJson()),
                )
            }.fold(
                onSuccess = {
                    _remoteAlert.value = null
                    appendRemoteLog(
                        if (accept) "已接受 ${peerNameOf(peerId)} 的协助请求"
                        else "已拒绝 ${peerNameOf(peerId)} 的协助请求",
                    )
                    refreshInternal()
                },
                onFailure = {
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

    /** 通用分发入口(远控信令等);失败抛 LlCoreException 带原因。 */
    suspend fun call(method: String, fields: JSONObject = JSONObject()): JSONObject =
        withContext(Dispatchers.IO) {
            val current = engine
                ?: throw LlCoreException(-102, method, "引擎未启动或启动失败,见工作台错误提示")
            val outcome = current.call(method, fields)
            handleEvents(outcome)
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
        return RemoteStateInfo(
            state = remote.optString("state", "idle"),
            role = remote.optString("role"),
            peerId = remote.optString("peerId"),
            capability = remote.optString("capability"),
            pendingPeerName = pending?.optString("peerName") ?: "",
            pendingSafetyCode = pending?.optString("safetyCode") ?: "",
            queuedSignals = remote.optInt("queuedSignals"),
            transportRouted = remote.optBoolean("transportRouted", true),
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
