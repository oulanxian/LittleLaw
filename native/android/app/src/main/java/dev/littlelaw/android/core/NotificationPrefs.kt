package dev.littlelaw.android.core

import android.content.Context

/**
 * 通知开关(本机 SharedPreferences 持久化):新消息/配对请求/
 * 协助请求三类,后台到达时发系统通知(前台不发,界面内已有
 * 弹窗与角标)。系统通知权限(POST_NOTIFICATIONS)由设置页
 * 运行时申请;未授权时通知静默不发,开关状态如实保留。
 */
object NotificationPrefs {
    const val KEY_MESSAGE = "notify_message"
    const val KEY_PAIR = "notify_pair"
    const val KEY_REMOTE = "notify_remote"

    private const val PREFS = "littlelaw_notifications"

    fun isEnabled(context: Context, key: String): Boolean =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .getBoolean(key, true)

    fun setEnabled(context: Context, key: String, enabled: Boolean) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit().putBoolean(key, enabled).apply()
    }
}
