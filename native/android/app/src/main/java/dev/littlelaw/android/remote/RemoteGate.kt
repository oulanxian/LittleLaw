package dev.littlelaw.android.remote

/**
 * 远控授权门控(纯逻辑,无 Android 依赖,可单测)。
 *
 * 安全模型(方案 §5.2):
 * - 仅已配对设备可申请;未配对一律拒绝,不进待授权队列;
 * - 每次会话单独授权:申请先落 Pending,被控端用户在本机批准后才 Active,
 *   批准窗口 60 秒过期作废;无人值守默认关,开启后还须独立密码校验通过
 *   才可免弹窗(密码校验在内核 remote 状态机,本层只收校验结论);
 * - 一键断开:disconnect 立即清 Active,之后一切注入被拒;
 * - 注入接口只认 Active 的 sessionId,旧会话/伪造 id 一律拒绝;
 * - 全量操作日志(申请/批准/拒绝/断开/注入计数),上限截断防膨胀。
 *
 * 本层是壳侧第二道门:内核 remote 状态机管信令与授权语义,
 * 壳侧再卡一道,任一层说不都不能注入。
 */
class RemoteGate(
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val approvalWindowMs: Long = 60_000,
) {
    data class PairedPeer(val deviceId: String, val deviceName: String, val fingerprint: String)

    sealed interface State {
        data object Idle : State
        data class Pending(val peer: PairedPeer, val requestedAtMs: Long, val deadlineMs: Long) : State
        data class Active(val peer: PairedPeer, val sessionId: String, val startedAtMs: Long) : State
    }

    enum class RejectReason {
        NOT_PAIRED,        // 申请方不在已配对列表
        BUSY,              // 已有待授权/进行中会话
        EXPIRED,           // 批准窗口过期
        NO_PENDING,        // 无待批准申请(批准/拒绝时)
        SESSION_MISMATCH,  // 注入的 sessionId 与当前会话不符
        NOT_ACTIVE,        // 无进行中会话却尝试注入
    }

    sealed interface Result {
        data object Ok : Result
        data class Rejected(val reason: RejectReason, val detail: String) : Result
    }

    var state: State = State.Idle
        private set

    /** 无人值守开关:默认关;开启也仍须每次密码校验(见 request)。 */
    var unattendedEnabled: Boolean = false

    private val log = ArrayDeque<String>()
    val operationLog: List<String> get() = log.toList()

    private var injectedCount: Long = 0

    /**
     * 收到远控申请。[pairedPeers] 由调用方从引擎 store 现查后传入,
     * 不缓存信任列表,避免解绑后旧列表仍放行。
     * 返回 Ok 表示已进入 Pending(或无人值守直达 Active)。
     */
    @Synchronized
    fun request(
        peerId: String,
        pairedPeers: List<PairedPeer>,
        unattendedPasswordVerified: Boolean = false,
    ): Result {
        val peer = pairedPeers.firstOrNull { it.deviceId == peerId }
            ?: return reject(RejectReason.NOT_PAIRED, "申请方 $peerId 不在已配对设备列表,拒绝")
        expireIfNeeded()
        if (state !is State.Idle) {
            return reject(RejectReason.BUSY, "已有待授权或进行中的远控会话,拒绝新申请")
        }
        val now = nowMs()
        return if (unattendedEnabled && unattendedPasswordVerified) {
            state = State.Active(peer, newSessionId(peer, now), now)
            addLog("无人值守会话建立:${peer.deviceName}(${peer.deviceId})")
            Result.Ok
        } else {
            state = State.Pending(peer, now, now + approvalWindowMs)
            addLog("收到远控申请:${peer.deviceName}(${peer.deviceId}),等待本机批准")
            Result.Ok
        }
    }

    /** 被控端用户在本机批准当前 Pending。 */
    @Synchronized
    fun approve(): Result {
        val pending = state as? State.Pending
            ?: return reject(RejectReason.NO_PENDING, "没有待批准的远控申请")
        if (nowMs() > pending.deadlineMs) {
            state = State.Idle
            return reject(RejectReason.EXPIRED, "批准窗口已过期,申请作废,需对方重新申请")
        }
        val now = nowMs()
        state = State.Active(pending.peer, newSessionId(pending.peer, now), now)
        addLog("已批准远控:${pending.peer.deviceName}")
        return Result.Ok
    }

    /** 被控端用户拒绝当前 Pending。 */
    @Synchronized
    fun deny(): Result {
        val pending = state as? State.Pending
            ?: return reject(RejectReason.NO_PENDING, "没有待拒绝的远控申请")
        state = State.Idle
        addLog("已拒绝远控申请:${pending.peer.deviceName}")
        return Result.Ok
    }

    /** 一键断开:任何状态都可调用,立即回到 Idle。 */
    @Synchronized
    fun disconnect(reason: String = "本机断开") {
        when (val s = state) {
            is State.Active -> addLog("远控会话断开(${s.peer.deviceName}):$reason,注入 $injectedCount 次")
            is State.Pending -> addLog("待授权申请取消(${s.peer.deviceName}):$reason")
            State.Idle -> Unit
        }
        state = State.Idle
        injectedCount = 0
    }

    /**
     * 注入前置检查:无障碍注入/截屏帧发送前都必须过这一关。
     * 只有当前 Active 会话的 sessionId 能通过。
     */
    @Synchronized
    fun checkInject(sessionId: String): Result {
        val active = state as? State.Active
            ?: return reject(RejectReason.NOT_ACTIVE, "无进行中的远控会话,拒绝注入")
        if (active.sessionId != sessionId) {
            return reject(RejectReason.SESSION_MISMATCH, "sessionId 与当前会话不符,拒绝注入")
        }
        injectedCount++
        return Result.Ok
    }

    fun activeSessionId(): String? = (state as? State.Active)?.sessionId
    fun isActive(): Boolean = state is State.Active

    @Synchronized
    private fun expireIfNeeded() {
        val pending = state as? State.Pending ?: return
        if (nowMs() > pending.deadlineMs) {
            state = State.Idle
            addLog("远控申请过期作废:${pending.peer.deviceName}")
        }
    }

    private fun newSessionId(peer: PairedPeer, now: Long): String =
        // 骨架用时间+指纹前缀拼 id;正式版由内核 remote 状态机会话 id 替换。
        "sess-$now-${peer.fingerprint.take(8)}"

    private fun reject(reason: RejectReason, detail: String): Result.Rejected {
        addLog("拒绝:$detail")
        return Result.Rejected(reason, detail)
    }

    private fun addLog(entry: String) {
        log.addLast("${nowMs()} $entry")
        while (log.size > 200) log.removeFirst()
    }
}
