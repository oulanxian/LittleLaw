package dev.littlelaw.android.remote

import android.content.Context
import android.content.Intent
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * 远控会话壳侧总控:门控(RemoteGate)+ 截屏服务 + 无障碍注入的汇合点。
 *
 * 流程:信令层(内核 remote 状态机,待接)收到申请 ->
 * [onRemoteRequest] 卡已配对 -> UI 弹窗显示申请方与安全码 ->
 * 用户批准 [approve] -> 请求 MediaProjection 系统授权 ->
 * 授权结果交给 ScreenCaptureService -> 帧 JPEG 编码经 remote.sendMediaFrame 上行,
 * 对端键鼠事件经 [injectTap] 等接口过门控后注入。
 * 任一环节失败/用户断开 -> [disconnect] 全量收尾。
 */
object RemoteSessionController {
    val gate = RemoteGate()

    private val _state = MutableStateFlow<RemoteGate.State>(RemoteGate.State.Idle)
    val state: StateFlow<RemoteGate.State> = _state.asStateFlow()

    /**
     * 截屏 JPEG 帧出口(EngineRepository 注册):返回 null=内核
     * 已接受,否则丢弃原因。未注册时帧丢弃计数,不假装已发送。
     */
    @Volatile
    var frameSink: ((jpeg: ByteArray, width: Int, height: Int,
        sequence: Long) -> String?)? = null

    /**
     * 截屏 Bitmap 出口(WebRTC H264 硬编,EngineRepository
     * 注册):每帧 JPEG 编码前调用,Bitmap 所有权仍归截屏
     * 服务(调用后即回收,实现方不得持有引用)。
     */
    @Volatile
    var bitmapSink: ((bitmap: android.graphics.Bitmap,
        width: Int, height: Int) -> Boolean)? = null

    /**
     * 是否还需 JPEG 帧(WebRTC 真连通后为 false,截屏服务
     * 跳过 JPEG 编码省电)。未注册时恒 true。
     */
    @Volatile
    var jpegNeeded: (() -> Boolean)? = null

    fun onBitmap(
        bitmap: android.graphics.Bitmap, width: Int, height: Int,
    ): Boolean = bitmapSink?.invoke(bitmap, width, height) ?: false

    fun isJpegNeeded(): Boolean = jpegNeeded?.invoke() ?: true

    /** 通知栏一键断开回调(EngineRepository 注册 -> remote.end)。 */
    @Volatile
    var onDisconnectRequest: (() -> Unit)? = null

    @Volatile
    var droppedFrames: Long = 0
        private set

    @Volatile
    var sentFrames: Long = 0
        private set

    @Volatile
    var lastFrameError: String? = null
        private set

    fun onFrame(jpeg: ByteArray, width: Int, height: Int, sequence: Long) {
        val sink = frameSink
        if (sink == null) {
            droppedFrames++
            lastFrameError = "帧出口未注册(引擎未启动)"
            return
        }
        val error = sink(jpeg, width, height, sequence)
        if (error == null) {
            sentFrames++
            lastFrameError = null
        } else {
            droppedFrames++
            lastFrameError = error
        }
    }

    fun onRemoteRequest(
        peerId: String,
        pairedPeers: List<RemoteGate.PairedPeer>,
        unattendedPasswordVerified: Boolean = false,
    ): RemoteGate.Result {
        val result = gate.request(peerId, pairedPeers, unattendedPasswordVerified)
        publish()
        return result
    }

    fun approve(): RemoteGate.Result {
        val result = gate.approve()
        publish()
        return result
    }

    fun deny(): RemoteGate.Result {
        val result = gate.deny()
        publish()
        return result
    }

    /** 一键断开:清门控 + 停截屏服务。通知栏断开、App 内断开都走这里。 */
    fun disconnect(context: Context, reason: String = "本机断开") {
        gate.disconnect(reason)
        publish()
        context.stopService(Intent(context, ScreenCaptureService::class.java))
    }

    // ---- 注入接口:全部先过门控,无障碍服务未开启时返回详细原因 ----

    fun injectTap(sessionId: String, xNorm: Float, yNorm: Float): RemoteGate.Result {
        gate.checkInject(sessionId).let { if (it is RemoteGate.Result.Rejected) return it }
        val service = RemoteAccessibilityService.instance
            ?: return RemoteGate.Result.Rejected(
                RemoteGate.RejectReason.NOT_ACTIVE,
                "无障碍服务未开启,无法注入点按(需用户在系统设置中开启 LittleLaw 远程协助)",
            )
        return if (service.tap(xNorm, yNorm)) RemoteGate.Result.Ok
        else RemoteGate.Result.Rejected(
            RemoteGate.RejectReason.NOT_ACTIVE,
            "点按手势派发失败(坐标越界或系统拒绝)",
        )
    }

    fun injectSwipe(
        sessionId: String,
        fromXNorm: Float, fromYNorm: Float,
        toXNorm: Float, toYNorm: Float,
        durationMs: Long,
    ): RemoteGate.Result {
        gate.checkInject(sessionId).let { if (it is RemoteGate.Result.Rejected) return it }
        val service = RemoteAccessibilityService.instance
            ?: return RemoteGate.Result.Rejected(
                RemoteGate.RejectReason.NOT_ACTIVE,
                "无障碍服务未开启,无法注入滑动",
            )
        return if (service.swipe(fromXNorm, fromYNorm, toXNorm, toYNorm, durationMs)) {
            RemoteGate.Result.Ok
        } else {
            RemoteGate.Result.Rejected(
                RemoteGate.RejectReason.NOT_ACTIVE,
                "滑动手势派发失败(坐标越界或系统拒绝)",
            )
        }
    }

    fun injectGlobalAction(sessionId: String, action: RemoteAccessibilityService.GlobalAction): RemoteGate.Result {
        gate.checkInject(sessionId).let { if (it is RemoteGate.Result.Rejected) return it }
        val service = RemoteAccessibilityService.instance
            ?: return RemoteGate.Result.Rejected(
                RemoteGate.RejectReason.NOT_ACTIVE,
                "无障碍服务未开启,无法注入按键",
            )
        return if (service.globalAction(action)) RemoteGate.Result.Ok
        else RemoteGate.Result.Rejected(
            RemoteGate.RejectReason.NOT_ACTIVE,
            "全局按键执行失败:$action",
        )
    }

    fun injectText(sessionId: String, text: String): RemoteGate.Result {
        gate.checkInject(sessionId).let { if (it is RemoteGate.Result.Rejected) return it }
        val service = RemoteAccessibilityService.instance
            ?: return RemoteGate.Result.Rejected(
                RemoteGate.RejectReason.NOT_ACTIVE,
                "无障碍服务未开启,无法注入文本",
            )
        return if (service.setFocusedText(text)) RemoteGate.Result.Ok
        else RemoteGate.Result.Rejected(
            RemoteGate.RejectReason.NOT_ACTIVE,
            "文本注入失败:当前无焦点输入框或输入框不支持 ACTION_SET_TEXT",
        )
    }

    private fun publish() {
        _state.value = gate.state
    }
}
