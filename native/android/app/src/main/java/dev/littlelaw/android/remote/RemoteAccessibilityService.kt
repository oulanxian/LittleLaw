package dev.littlelaw.android.remote

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Path
import android.os.Bundle
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import java.lang.ref.WeakReference

/**
 * 无障碍远控注入服务:点/滑(dispatchGesture)、全局按键、文本注入。
 *
 * 边界:
 * - 服务由用户在系统设置手动开启,App 无法代开;未开启时注入接口
 *   返回明确原因(见 RemoteSessionController);
 * - 本服务不做任何自主动作:所有注入都由 RemoteSessionController
 *   过 RemoteGate(已配对+每次授权+sessionId)后才调用到这里;
 * - onAccessibilityEvent 不采集窗口内容,只感知窗口切换,
 *   供远控画面标注/日志(骨架阶段仅计数)。
 *
 * 已知平台上限:厂商管家可能杀无障碍服务;银行/支付类 App 常屏蔽
 * 无障碍与截屏;上架审核对无障碍用途审查严(方案 §5.1)。
 */
class RemoteAccessibilityService : AccessibilityService() {

    enum class GlobalAction { BACK, HOME, RECENTS, NOTIFICATIONS }

    override fun onServiceConnected() {
        super.onServiceConnected()
        instanceRef = WeakReference(this)
    }

    override fun onUnbind(intent: android.content.Intent?): Boolean {
        if (instanceRef?.get() === this) instanceRef = null
        return super.onUnbind(intent)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // 骨架:只计数窗口切换,不读取事件内容做采集。
        if (event?.eventType == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            windowChangeCount++
        }
    }

    override fun onInterrupt() {
        // 系统要求中断反馈时无待处理反馈,空实现即可。
    }

    /** 归一化坐标(0..1)点按;越界直接拒绝,不钳制掩盖对端 bug。 */
    fun tap(xNorm: Float, yNorm: Float): Boolean {
        val (x, y) = toPixels(xNorm, yNorm) ?: return false
        val path = Path().apply { moveTo(x, y) }
        val gesture = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, TAP_DURATION_MS))
            .build()
        return dispatchGesture(gesture, null, null)
    }

    fun swipe(
        fromXNorm: Float, fromYNorm: Float,
        toXNorm: Float, toYNorm: Float,
        durationMs: Long,
    ): Boolean {
        val (fromX, fromY) = toPixels(fromXNorm, fromYNorm) ?: return false
        val (toX, toY) = toPixels(toXNorm, toYNorm) ?: return false
        val path = Path().apply {
            moveTo(fromX, fromY)
            lineTo(toX, toY)
        }
        val gesture = GestureDescription.Builder()
            .addStroke(
                GestureDescription.StrokeDescription(
                    path, 0, durationMs.coerceIn(50, 5_000),
                ),
            )
            .build()
        return dispatchGesture(gesture, null, null)
    }

    fun globalAction(action: GlobalAction): Boolean = performGlobalAction(
        when (action) {
            GlobalAction.BACK -> GLOBAL_ACTION_BACK
            GlobalAction.HOME -> GLOBAL_ACTION_HOME
            GlobalAction.RECENTS -> GLOBAL_ACTION_RECENTS
            GlobalAction.NOTIFICATIONS -> GLOBAL_ACTION_NOTIFICATIONS
        },
    )

    /** 把文本写入当前焦点输入框;无焦点/不支持返回 false。 */
    fun setFocusedText(text: String): Boolean {
        val focused: AccessibilityNodeInfo =
            rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return false
        val args = Bundle().apply {
            putCharSequence(
                AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text,
            )
        }
        return focused.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }

    private fun toPixels(xNorm: Float, yNorm: Float): Pair<Float, Float>? {
        if (xNorm !in 0f..1f || yNorm !in 0f..1f) return null
        val metrics = resources.displayMetrics
        return Pair(xNorm * metrics.widthPixels, yNorm * metrics.heightPixels)
    }

    companion object {
        private const val TAP_DURATION_MS = 60L

        private var instanceRef: WeakReference<RemoteAccessibilityService>? = null

        /** 服务是否已在系统设置中开启并连接。 */
        val instance: RemoteAccessibilityService? get() = instanceRef?.get()
        val isEnabled: Boolean get() = instance != null

        @Volatile
        var windowChangeCount: Long = 0
            private set
    }
}
