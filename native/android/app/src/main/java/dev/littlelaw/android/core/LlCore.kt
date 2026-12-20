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

    /**
     * 加载 libllcore.so + JNI 桥;失败抛带原因的异常,不静默降级。
     * 两库分开加载并报清是哪一库、设备 ABI 与系统原始错误:
     * llcore 失败多为 APK 缺该 ABI 的 .so 或 .so 依赖/对齐问题;
     * llcore_jni 失败而 llcore 成功,多为桥的 DT_NEEDED 记了
     * 构建机路径(无 SONAME 绝对路径链接,见 cpp/CMakeLists.txt)。
     */
    @Synchronized
    fun load() {
        if (loaded) return
        for (lib in listOf("llcore", "llcore_jni")) {
            try {
                System.loadLibrary(lib)
            } catch (e: UnsatisfiedLinkError) {
                throw LlCoreException(
                    code = -100,
                    method = null,
                    detail = "加载 lib$lib.so 失败" +
                        "(设备 ABI=${android.os.Build.SUPPORTED_ABIS.joinToString()}," +
                        "API=${android.os.Build.VERSION.SDK_INT}):${e.message}",
                )
            }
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

    // ---- OOB / QR / 备份纯函数(不依赖引擎句柄;扫码配对与备份迁移用)

    /** OOB 结构化 JSON -> LLB3. 引导码文本(llcore_oob_encode)。 */
    fun oobEncode(apiJson: JSONObject): String {
        load()
        val bytes = nativeOobEncode(apiJson.toString().toByteArray(Charsets.UTF_8))
            ?: throw LlCoreException(nativeLastErrorCode(), "oobEncode", nativeLastError())
        return String(bytes, Charsets.UTF_8)
    }

    /** LLB1/2/3 引导码文本 -> OOB 结构化 JSON(llcore_oob_decode)。 */
    fun oobDecode(blob: String): JSONObject {
        load()
        val bytes = nativeOobDecode(blob.toByteArray(Charsets.UTF_8))
            ?: throw LlCoreException(nativeLastErrorCode(), "oobDecode", nativeLastError())
        return JSONObject(String(bytes, Charsets.UTF_8))
    }

    /**
     * 引导码分片为 LLQ3 帧序列(llcore_qr_split)。
     * [chunkSize]=0 取内核默认 200,与 Dart/Apple 同口径。
     */
    fun qrSplit(payload: String, chunkSize: Int = 0): List<String> {
        load()
        val bytes = nativeQrSplit(payload.toByteArray(Charsets.UTF_8), chunkSize)
            ?: throw LlCoreException(nativeLastErrorCode(), "qrSplit", nativeLastError())
        val array = JSONArray(String(bytes, Charsets.UTF_8))
        return List(array.length()) { array.optString(it) }
    }

    /**
     * 解析单帧(llcore_qr_parse_frame,兼容 LLQ3/LLQ2):
     * 返回 {total,seq,payload,batch,digest};非分片帧返回 null
     * (调用方把原文当完整引导码处理),真错误抛异常带原因。
     */
    fun qrParseFrame(frame: String): JSONObject? {
        load()
        val bytes = nativeQrParseFrame(frame.toByteArray(Charsets.UTF_8))
        if (bytes == null) {
            // LLCORE_ERR_FORMAT(-5)= 非分片帧,不是故障。
            if (nativeLastErrorCode() == -5) return null
            throw LlCoreException(nativeLastErrorCode(), "qrParseFrame", nativeLastError())
        }
        return JSONObject(String(bytes, Charsets.UTF_8))
    }

    /** 分片帧批量重组(llcore_qr_reassemble;不齐套/digest 不符抛错)。 */
    fun qrReassemble(frames: List<String>): String {
        load()
        val json = JSONArray(frames).toString()
        val bytes = nativeQrReassemble(json.toByteArray(Charsets.UTF_8))
            ?: throw LlCoreException(nativeLastErrorCode(), "qrReassemble", nativeLastError())
        return String(bytes, Charsets.UTF_8)
    }

    /** 备份加密 LLBK v2(llcore_backup_encrypt)。 */
    fun backupEncrypt(passphrase: String, plaintext: ByteArray): ByteArray {
        load()
        return nativeBackupEncrypt(passphrase.toByteArray(Charsets.UTF_8), plaintext)
            ?: throw LlCoreException(nativeLastErrorCode(), "backupEncrypt", nativeLastError())
    }

    /** 备份解密(llcore_backup_decrypt;口令错抛 AUTH 带原因)。 */
    fun backupDecrypt(passphrase: String, packed: ByteArray): ByteArray {
        load()
        return nativeBackupDecrypt(passphrase.toByteArray(Charsets.UTF_8), packed)
            ?: throw LlCoreException(
                nativeLastErrorCode(), "backupDecrypt",
                nativeLastError() + "(口令错误或备份文件损坏)",
            )
    }

    /**
     * 保险库文件解密导出(llcore_vault_key_open +
     * llcore_vault_decrypt_file):旧 .llenc 文件一键解密为
     * 明文原名。dataDir 为引擎数据目录(vault.key 所在)。
     */
    fun vaultDecryptFile(dataDir: String, encPath: String, outPath: String) {
        load()
        val ok = nativeVaultDecryptFile(
            dataDir.toByteArray(Charsets.UTF_8),
            encPath.toByteArray(Charsets.UTF_8),
            outPath.toByteArray(Charsets.UTF_8),
        )
        if (!ok) {
            throw LlCoreException(
                nativeLastErrorCode(), "vaultDecryptFile", nativeLastError(),
            )
        }
    }

    // ---- JNI 入口(实现:cpp/llcore_jni.cpp,proguard 保留规则见 app/proguard-rules.pro)
    private external fun nativeAbiVersion(): Int
    private external fun nativeLastError(): String
    private external fun nativeLastErrorCode(): Int
    private external fun nativeEngineCreate(configJson: ByteArray): Long
    private external fun nativeEngineClose(handle: Long)
    private external fun nativeEngineCall(handle: Long, requestJson: ByteArray): ByteArray?
    private external fun nativeOobEncode(apiJson: ByteArray): ByteArray?
    private external fun nativeOobDecode(encoded: ByteArray): ByteArray?
    private external fun nativeQrSplit(payload: ByteArray, chunkSize: Int): ByteArray?
    private external fun nativeQrParseFrame(frame: ByteArray): ByteArray?
    private external fun nativeQrReassemble(framesJson: ByteArray): ByteArray?
    private external fun nativeBackupEncrypt(
        passphrase: ByteArray, plaintext: ByteArray,
    ): ByteArray?
    private external fun nativeBackupDecrypt(
        passphrase: ByteArray, packed: ByteArray,
    ): ByteArray?
    private external fun nativeVaultDecryptFile(
        dataDir: ByteArray, encPath: ByteArray, outPath: ByteArray,
    ): Boolean
}
