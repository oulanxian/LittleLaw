package dev.littlelaw.android.core

import android.content.Context
import org.json.JSONObject

/**
 * 内核 transport(真节点)配置,字段与 llcore.h
 * `llcore_engine_create` 的 `transport{...}` 一一对应:
 * enabled / grpcPort / bindIp / discoveryPort / discoveryEnabled /
 * discoveryTargets / includeLoopbackScan / announceIntervalMs /
 * scanIntervalMs / heartbeatIntervalMs / autoAcceptFiles /
 * encryptFilesAtRest / rendezvousUrl / rendezvousEndpoint。
 *
 * 壳只暴露用户真正要改的项(enabled、discoveryEnabled、
 * rendezvousUrl,外加壳侧的后台保活开关),其余取头文件缺省值并在
 * config 里显式写出,避免内核缺省变更时壳行为悄悄漂移。注意头文件
 * 约束:transport.enabled=true 须给 dataDir、身份走 dataDir 三文件,
 * 不接受显式 identity——本壳本来就走 dataDir,天然满足。
 *
 * 未编译验证(无 JDK/Android SDK 环境),见 README 未验证项。
 */
data class TransportSettings(
    /** 是否真启动内核节点。默认开:不开则设备不在线、消息不投递。 */
    val enabled: Boolean = true,
    /** 是否做局域网 UDP 发现宣告/监听。默认开。 */
    val discoveryEnabled: Boolean = true,
    /**
     * 中转(rendezvous)WebSocket URL,如 wss://relay.example.com/ws。
     * 空 = 不连中转,只走局域网直连;config 里省略该字段,
     * 不传空字符串(内核对空串的语义未在头文件定义)。
     */
    val rendezvousUrl: String = DEFAULT_RENDEZVOUS_URL,
    /**
     * 壳侧策略(不进内核 config):后台是否用前台服务 + 组播锁保活。
     * 默认关(常驻通知与耗电要用户明示同意);关时仅前台持有组播锁,
     * 进后台释放,回前台重新获取并重扫发现。
     */
    val keepAliveInBackground: Boolean = false,
    /**
     * 文件保险库(接收文件落盘加密 .llenc)。默认关:接收文件
     * 以明文原名存放可直接打开;只有用户显式开启才加密。
     */
    val encryptFilesAtRest: Boolean = false,
) {
    /** 去掉首尾空白后的中转 URL(持久化与传内核都用这个形态)。 */
    val normalizedRendezvousUrl: String get() = rendezvousUrl.trim()

    /**
     * 校验用户输入。返回 null 表示可用;否则返回可直接展示的原因。
     * 只做壳侧能确定的检查(scheme/主机),连通性由内核连接状态
     * (engine.info.rendezvousConnected)如实反映,不假装预检通过。
     */
    fun validationError(): String? {
        val url = normalizedRendezvousUrl
        if (url.isEmpty()) return null
        val scheme = url.substringBefore("://", missingDelimiterValue = "")
        if (scheme != "ws" && scheme != "wss") {
            return "中转 URL 须以 ws:// 或 wss:// 开头"
        }
        val host = url.substringAfter("://")
            .substringBefore('/').substringBefore('?')
            .substringAfter('@').substringBefore(':')
        if (host.isEmpty() || host.any { it.isWhitespace() }) {
            return "中转 URL 缺少主机名"
        }
        return null
    }

    /** 生成 engine create config 的 transport 对象;空 URL 省略不传。 */
    fun toJson(): JSONObject {
        val json = JSONObject()
            .put("enabled", enabled)
            .put("grpcPort", DEFAULT_GRPC_PORT)
            .put("bindIp", DEFAULT_BIND_IP)
            .put("discoveryPort", DEFAULT_DISCOVERY_PORT)
            .put("discoveryEnabled", discoveryEnabled)
            .put("announceIntervalMs", 3000)
            .put("scanIntervalMs", 15000)
            .put("heartbeatIntervalMs", 15000)
            .put("autoAcceptFiles", true)
            // 显式写出,不靠内核缺省:默认明文原名落盘。
            .put("encryptFilesAtRest", encryptFilesAtRest)
        val url = normalizedRendezvousUrl
        if (url.isNotEmpty()) {
            json.put("rendezvousUrl", url)
        }
        return json
    }

    fun save(context: Context) {
        prefs(context).edit()
            .putBoolean(KEY_ENABLED, enabled)
            .putBoolean(KEY_DISCOVERY_ENABLED, discoveryEnabled)
            .putString(KEY_RENDEZVOUS_URL, normalizedRendezvousUrl)
            .putBoolean(KEY_RENDEZVOUS_INITIALIZED, true)
            .putBoolean(KEY_KEEP_ALIVE, keepAliveInBackground)
            .putBoolean(KEY_ENCRYPT_FILES, encryptFilesAtRest)
            .apply()
    }

    companion object {
        const val DEFAULT_GRPC_PORT = 47520
        const val DEFAULT_DISCOVERY_PORT = 47521
        const val DEFAULT_BIND_IP = "0.0.0.0"
        /** 官方默认中转（与 Apple 壳一致，开箱预填）。 */
        const val DEFAULT_RENDEZVOUS_URL = "wss://littlelaw.joywiki.cc:9443/ws"

        private const val PREFS_NAME = "transport"
        private const val KEY_ENABLED = "transport.enabled"
        private const val KEY_DISCOVERY_ENABLED = "transport.discoveryEnabled"
        private const val KEY_RENDEZVOUS_URL = "transport.rendezvousUrl"
        private const val KEY_KEEP_ALIVE = "transport.keepAliveInBackground"
        private const val KEY_ENCRYPT_FILES = "transport.encryptFilesAtRest"
        private const val KEY_RENDEZVOUS_INITIALIZED =
            "transport.rendezvousInitialized"

        /**
         * 从 SharedPreferences 读;从未写过时取默认值(启用+
         * 发现开+预填官方中转)。中转口径与 Apple 壳一致:
         * 已初始化或旧版写过 URL(含主动清空)尊重已存值,
         * 否则预填默认,不把用户清空又填回。
         */
        fun load(context: Context): TransportSettings {
            val prefs = prefs(context)
            val storedUrl = if (prefs.contains(KEY_RENDEZVOUS_URL)) {
                prefs.getString(KEY_RENDEZVOUS_URL, "") ?: ""
            } else {
                null
            }
            val initialized = prefs.getBoolean(KEY_RENDEZVOUS_INITIALIZED, false)
            return TransportSettings(
                enabled = prefs.getBoolean(KEY_ENABLED, true),
                discoveryEnabled = prefs.getBoolean(KEY_DISCOVERY_ENABLED, true),
                rendezvousUrl = if (initialized || storedUrl != null) {
                    storedUrl ?: ""
                } else {
                    DEFAULT_RENDEZVOUS_URL
                },
                keepAliveInBackground = prefs.getBoolean(KEY_KEEP_ALIVE, false),
                encryptFilesAtRest = prefs.getBoolean(KEY_ENCRYPT_FILES, false),
            )
        }

        private fun prefs(context: Context) =
            context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    }
}

/**
 * transport 运行状态(engine.info 的 transport 模式具名字段:
 * transportRunning / discoveryPort / discoveryEnabled /
 * rendezvousConnected / onlinePeerIds)。sans-IO 模式下这些字段
 * 缺失,全部按「未运行」处理,不拿配置值冒充运行状态。
 */
data class TransportStatus(
    val running: Boolean = false,
    val discoveryEnabled: Boolean? = null,
    val discoveryPort: Int? = null,
    val rendezvousConnected: Boolean = false,
    val onlinePeerIds: List<String> = emptyList(),
) {
    companion object {
        fun fromInfo(info: JSONObject): TransportStatus {
            val online = info.optJSONArray("onlinePeerIds")
            return TransportStatus(
                running = info.optBoolean("transportRunning", false),
                discoveryEnabled = if (info.has("discoveryEnabled")) {
                    info.optBoolean("discoveryEnabled")
                } else {
                    null
                },
                discoveryPort = if (info.has("discoveryPort")) {
                    info.optInt("discoveryPort")
                } else {
                    null
                },
                rendezvousConnected = info.optBoolean("rendezvousConnected", false),
                onlinePeerIds = if (online == null) {
                    emptyList()
                } else {
                    List(online.length()) { online.optString(it) }
                },
            )
        }
    }
}
