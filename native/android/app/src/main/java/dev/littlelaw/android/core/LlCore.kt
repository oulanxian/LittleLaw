package dev.littlelaw.android.core

import org.json.JSONArray
import org.json.JSONObject
import org.json.JSONTokener

/** 内核调用失败:带错误码与详细原因,不报「未知错误」。 */
class LlCoreException(
    val code: Int,
    val method: String?,
    detail: String,
) : Exception("llcore 调用失败" + (method?.let { " [$it]" } ?: "") + ": $detail (code=$code)")

/**
 * JNI 薄层:只绑门面引擎 llcore_engine_*(见 llcore.h ABI v5)。
 * 壳只持这一对句柄即可驱动 store/sync/discovery/pairing/transfer/
 * rendezvous 全部状态机;config 带 transport.enabled=true 时真节点
 * (UDP 发现/gRPC/rendezvous WS/维护线程)在内核里跑,壳只负责
 * 配置、事件 drain 与平台生命周期(组播锁/前台服务)。
 *
 * 线程:内核分发内部串行化,句柄可跨线程共享;但本层 lastError 是
 * thread_local,失败后必须在同一线程立即取回——[Engine.call] 已保证。
 */
object LlCore {
    /** 与 llcore.h 的 ABI 版本对应;不一致说明 .so 与壳不匹配。 */
    const val EXPECTED_ABI_VERSION = 5

    @Volatile
    private var loaded = false

    /** 加载 libllcore.so + JNI 桥;失败抛带原因的异常,不静默降级。 */
    @Synchronized
    fun load() {
        if (loaded) return
        try {
            System.loadLibrary("llcore")
            System.loadLibrary("llcore_jni")
        } catch (e: UnsatisfiedLinkError) {
            throw LlCoreException(
                code = -100,
                method = null,
                detail = "加载原生库失败(多为 jniLibs 缺对应 ABI 的 libllcore.so," +
                    "先跑 build.sh --core-only):${e.message}",
            )
        }
        val abi = nativeAbiVersion()
        if (abi != EXPECTED_ABI_VERSION) {
            throw LlCoreException(
                code = -101,
                method = null,
                detail = "ABI 版本不匹配:壳期望 $EXPECTED_ABI_VERSION,libllcore.so 为 $abi," +
                    "请用当前 native/llcore 重新构建 .so",
            )
        }
        loaded = true
    }

    fun abiVersion(): Int {
        load()
        return nativeAbiVersion()
    }

    /**
     * 创建引擎。[config] 字段见 llcore.h llcore_engine_create:
     * dataDir 与 identity 至少给一个;platform 传 "android"。
     */
    fun createEngine(config: JSONObject): Engine {
        load()
        val handle = nativeEngineCreate(config.toString().toByteArray(Charsets.UTF_8))
        if (handle == 0L) {
            throw LlCoreException(nativeLastErrorCode(), "engine.create", nativeLastError())
        }
        return Engine(handle)
    }

    class Engine internal constructor(private var handle: Long) : AutoCloseable {
        /**
         * 方法分发:request {"method":"<模块>.<方法>", ...} -> outcome JSON。
         * 方法表见 llcore.h llcore_engine_call 注释(engine./discovery./
         * pairing./transfer./rendezvous./sync./store. 前缀)。
         *
         * transport 模式下真投递在内核完成,outgoing 恒空,壳只需
         * engine.pollEvents/tick drain 事件;sans-IO 模式下 outcome 的
         * outgoing/frames/actions 是待发项,本壳默认启用 transport,
         * 不实现 sans-IO 发送路。
         *
         * 结果形状:新模块是 outcome 对象;store./sync. 转发保持各自
         * 原形状,可能是裸数组(如 store.allPeers -> peer[])或裸值。
         * 裸结果统一包成 {"result": ...} 返回,调用方按 result 取。
         */
        @Synchronized
        fun call(method: String, fields: JSONObject = JSONObject()): JSONObject {
            check(handle != 0L) { "引擎已关闭,不能再调用 $method" }
            val request = JSONObject(fields.toString()).put("method", method)
            val bytes = nativeEngineCall(handle, request.toString().toByteArray(Charsets.UTF_8))
                ?: throw LlCoreException(nativeLastErrorCode(), method, nativeLastError())
            return when (val parsed = JSONTokener(String(bytes, Charsets.UTF_8)).nextValue()) {
                is JSONObject -> parsed
                is JSONArray -> JSONObject().put("result", parsed)
                else -> JSONObject().put("result", parsed ?: JSONObject.NULL)
            }
        }

        @Synchronized
        override fun close() {
            if (handle != 0L) {
                nativeEngineClose(handle)
                handle = 0L
            }
        }
    }

    // ---- JNI 入口(实现:cpp/llcore_jni.cpp,proguard 保留规则见 app/proguard-rules.pro)
    private external fun nativeAbiVersion(): Int
    private external fun nativeLastError(): String
    private external fun nativeLastErrorCode(): Int
    private external fun nativeEngineCreate(configJson: ByteArray): Long
    private external fun nativeEngineClose(handle: Long)
    private external fun nativeEngineCall(handle: Long, requestJson: ByteArray): ByteArray?
}
