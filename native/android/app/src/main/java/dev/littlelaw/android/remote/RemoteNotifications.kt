package dev.littlelaw.android.remote

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import dev.littlelaw.android.MainActivity
import dev.littlelaw.android.R

/**
 * 常驻指示:被控期间通知不可划掉、带一键断开动作(方案 §5.2)。
 * 断开动作发给 ScreenCaptureService 的 ACTION_DISCONNECT,
 * 由 RemoteSessionController 统一收尾(停截屏+清门控)。
 */
object RemoteNotifications {
    const val CHANNEL_SYNC = "sync"
    const val CHANNEL_REMOTE = "remote"
    const val ID_KEEP_ALIVE = 1001
    const val ID_SCREEN_CAPTURE = 1002

    fun ensureChannels(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_SYNC,
                context.getString(R.string.notification_channel_sync),
                NotificationManager.IMPORTANCE_LOW,
            ),
        )
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_REMOTE,
                context.getString(R.string.notification_channel_remote),
                NotificationManager.IMPORTANCE_HIGH,
            ).apply { description = "远程协助进行中指示与断开入口" },
        )
    }

    fun keepAlive(context: Context): Notification {
        ensureChannels(context)
        return Notification.Builder(context, CHANNEL_SYNC)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle("LittleLaw 同步中")
            .setContentText("局域网发现与消息同步保活中,点按打开")
            .setContentIntent(openAppIntent(context))
            .setOngoing(true)
            .build()
    }

    fun screenCapture(context: Context, peerName: String): Notification {
        ensureChannels(context)
        val disconnectIntent = Intent(context, ScreenCaptureService::class.java)
            .setAction(ScreenCaptureService.ACTION_DISCONNECT)
        val disconnectPending = PendingIntent.getService(
            context, 1, disconnectIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(context, CHANNEL_REMOTE)
            .setSmallIcon(android.R.drawable.stat_sys_warning)
            .setContentTitle("远程协助进行中")
            .setContentText("$peerName 正在查看并操作本机屏幕")
            .setContentIntent(openAppIntent(context))
            .addAction(
                Notification.Action.Builder(null, "断开", disconnectPending).build(),
            )
            .setOngoing(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .build()
    }

    /**
     * 后台事件通知(新消息/配对/协助):点按打开 App,自动消失。
     * 无 POST_NOTIFICATIONS 权限时系统静默丢弃,不抛错。
     */
    fun postAlert(context: Context, title: String, text: String) {
        ensureChannels(context)
        val manager = context.getSystemService(NotificationManager::class.java)
            ?: return
        val notification = Notification.Builder(context, CHANNEL_REMOTE)
            .setSmallIcon(android.R.drawable.stat_notify_chat)
            .setContentTitle(title)
            .setContentText(text)
            .setContentIntent(openAppIntent(context))
            .setAutoCancel(true)
            .build()
        // 同类事件合并为一条(固定 id 轮换,避免通知栏刷屏)。
        manager.notify(ID_ALERT, notification)
    }

    private const val ID_ALERT = 1003

    private fun openAppIntent(context: Context): PendingIntent =
        PendingIntent.getActivity(
            context, 0,
            Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
}
