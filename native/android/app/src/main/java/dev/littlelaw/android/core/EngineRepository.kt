package dev.littlelaw.android.core

import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import dev.littlelaw.android.remote.KeepAliveService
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

/** 本机身份(engine.info 的子集)。 */
data class SelfInfo(
    val deviceId: String,
    val deviceName: String,
    val deviceModel: String,
    val fingerprint: String,
    val abiVersion: Int,
)

/** 已配对设备(store.allPeers 的子集)。 */
data class PeerInfo(
    val deviceId: String,
    val deviceName: String,
    val platform: String,
    val isSelf: Boolean,
    val lastSeenMs: Long,
)

/** 局域网发现到的设备(discovery.current 的子集)。 */
data class DiscoveredInfo(
    val deviceId: String,
    val deviceName: String,
    val host: String,
    val port: Int,
    val lastSeenMs: Long,
)

sealed interface EngineState {
    data object Loading : EngineState
    data class Ready(
        val self: SelfInfo,
        val peers: List<PeerInfo> = emptyList(),
        val discovered: List<DiscoveredInfo> = emptyList(),
        /** transport 运行状态(engine.info),与配置分开如实展示。 */
        val transport: TransportStatus = TransportStatus(),
    ) : EngineState

    /** 失败带详细原因直接展示,不吞成「加载失败」。 */
    data class Failed(val detail: String) : EngineState
}

/**
 * 引擎持有者:进程级单例,由 LittleLawApp 创建。
 *
 * transport 生命周期:
 * - 启动时从 SharedPreferences 读 [TransportSettings] 传入 engine
 *   create 的 transport{...},内核真节点随引擎起停;设置页改配置走
 *   [applyTransportSettings] 持久化 + 重建引擎(llcore.h 无运行时
 *   改 transport 的方法)。
 * - 前台([onForeground],MainActivity onStart):持有组播锁
 *   (不拿锁收不到 discovery 组播包)、engine.pollEvents 收割积压
 *   事件、rescanDiscovery 重扫、恢复事件 drain 循环。
 * - 后台([onBackground],MainActivity onStop):用户开了后台保活
 *   则前台服务(KeepAliveService)继续持有组播锁/WakeLock,节点
 *   常驻;没开则释放前台组播锁、停 drain 循环省电,引擎不关
 *   (身份/store 还在),系统冻结进程期间靠中转离线邮箱补投
 *   (配了 rendezvousUrl 时),回前台收割。
 *
 * 未编译验证(无 JDK/Android SDK 环境),见 README 未验证项。
 */
class EngineRepository(context: Context) {
    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _state = MutableStateFlow<EngineState>(EngineState.Loading)
    val state: StateFlow<EngineState> = _state.asStateFlow()

    private val _transportSettings =
        MutableStateFlow(TransportSettings.load(appContext))

    /** 当前生效的 transport 配置(启动时从 SharedPreferences 读)。 */
    val transportSettings: StateFlow<TransportSettings> =
        _transportSettings.asStateFlow()

    @Volatile
    private var engine: LlCore.Engine? = null
    private var pollJob: Job? = null

    @Volatile
    private var foreground = false
    private var foregroundMulticastLock: WifiManager.MulticastLock? = null

    fun start() {
        if (engine != null) return
        scope.launch { restartEngine() }
    }

    /**
     * 设置页保存 transport 配置:先校验,再持久化,最后重建引擎使
     * 新配置生效。返回 null 表示已应用;否则返回可展示的原因
     * (校验失败不落盘、不动正在运行的引擎)。
     * 须在前台调用(可能要启动前台服务,后台启动会被系统拒绝)。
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
                onResult(
                    (_state.value as? EngineState.Failed)?.detail,
                )
            }
        }
    }

    /** 回到前台:组播锁 + 收割事件 + 重扫 + 恢复 drain。 */
    fun onForeground() {
        foreground = true
        // 前台是启动前台服务的合法时机(Android 12+ 后台启动受限),
        // 每次回前台把保活服务与配置对齐一次。
        syncKeepAliveService()
        acquireForegroundMulticastLock()
        val current = engine ?: return
        scope.launch {
            runCatching { current.call("engine.pollEvents") }
            runCatching { current.call("engine.rescanDiscovery") }
            refreshInternal()
        }
        startPollLoop()
    }

    /** 进后台:按保活开关决定组播锁与 drain 循环去留(见类注释)。 */
    fun onBackground() {
        foreground = false
        if (_transportSettings.value.keepAliveInBackground &&
            _transportSettings.value.enabled
        ) {
            // 前台服务已在 syncKeepAliveService 启动并持有自己的锁;
            // drain 循环继续跑,事件不积压。
            releaseForegroundMulticastLock()
        } else {
            releaseForegroundMulticastLock()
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
            // 数据目录与现版一致语义:<filesDir> 下 identity 三文件 +
            // littlelaw.db + vault;旧数据直读由内核保证(方案 §2.3)。
            // TODO(迁移):Flutter 版数据在 app_flutter 目录,覆盖安装后
            // 需一次性搬运/指认旧目录,骨架阶段未做,见 README。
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
     * engine.pollEvents 收割事件;有事件或每约 5 秒刷新一次快照,
     * 让在线/中继状态展示不靠事件猜(断线重连中间态也要如实显示)。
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
                }.getOrNull()
                rounds++
                val hasEvents =
                    (outcome?.optJSONArray("events")?.length() ?: 0) > 0
                if (hasEvents || rounds % 10 == 0) {
                    refreshInternal()
                }
            }
        }
    }

    /** 重新拉只读快照(身份/设备/发现/transport 状态)。 */
    fun refresh() {
        scope.launch { refreshInternal() }
    }

    private fun refreshInternal() {
        val current = engine ?: return
        try {
            val info = current.call("engine.info")
            val self = SelfInfo(
                deviceId = info.optString("deviceId"),
                deviceName = info.optString("deviceName"),
                deviceModel = info.optString("deviceModel"),
                fingerprint = info.optString("fingerprint"),
                abiVersion = info.optInt("abiVersion"),
            )
            val peers = parsePeers(current.call("store.allPeers"))
            val discovered = parseDiscovered(current.call("discovery.current"))
            _state.value = EngineState.Ready(
                self = self,
                peers = peers,
                discovered = discovered,
                transport = TransportStatus.fromInfo(info),
            )
        } catch (e: Exception) {
            _state.value = EngineState.Failed("读取引擎状态失败:${e.message}")
        }
    }

    /** 通用分发入口(UI 动作/远控信令用);失败抛 LlCoreException 带原因。 */
    suspend fun call(method: String, fields: JSONObject = JSONObject()): JSONObject =
        withContext(Dispatchers.IO) {
            val current = engine
                ?: throw LlCoreException(-102, method, "引擎未启动或启动失败,见工作台错误提示")
            current.call(method, fields)
        }

    /**
     * 前台服务与配置对齐:transport 启用且用户开了后台保活才常驻,
     * 否则停掉(关 transport 时不留一个空转的保活通知)。
     * 启动前台服务须在前台调用,故只从设置页/前台路径进这里。
     */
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

    private fun parsePeers(outcome: JSONObject): List<PeerInfo> {
        // store.allPeers 转发结果是裸数组,LlCore.call 已包成
        // {"result":[...]};另容错 peers 具名字段。
        val array: JSONArray = outcome.optJSONArray("result")
            ?: outcome.optJSONArray("peers")
            ?: JSONArray()
        return List(array.length()) { i ->
            val p = array.getJSONObject(i)
            PeerInfo(
                deviceId = p.optString("deviceId"),
                deviceName = p.optString("deviceName"),
                platform = p.optString("platform"),
                isSelf = p.optBoolean("isSelfDevice"),
                lastSeenMs = p.optLong("lastSeenMs"),
            )
        }
    }

    private fun parseDiscovered(outcome: JSONObject): List<DiscoveredInfo> {
        val array: JSONArray = outcome.optJSONArray("devices") ?: JSONArray()
        return List(array.length()) { i ->
            val d = array.getJSONObject(i)
            val info = d.optJSONObject("info") ?: JSONObject()
            DiscoveredInfo(
                deviceId = info.optString("deviceId"),
                deviceName = info.optString("deviceName"),
                host = d.optString("host"),
                port = d.optInt("port"),
                lastSeenMs = d.optLong("lastSeenMs"),
            )
        }
    }
}
