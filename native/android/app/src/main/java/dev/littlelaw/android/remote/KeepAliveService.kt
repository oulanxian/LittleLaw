package dev.littlelaw.android.remote

import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import dev.littlelaw.android.core.TransportSettings

/**
 * 同步/发现保活前台服务:组播锁 + WakeLock + 常驻通知。
 *
 * 为什么需要:Android 默认过滤组播包,不拿 MulticastLock 收不到
 * discovery 宣告(239.255.42.99:47521);后台进程易被杀,
 * 前台服务是局域网常驻发现的正道(不用静默保活黑科技)。
 *
 * 与 transport 的关系:真节点(UDP 发现/gRPC/rendezvous WS)在
 * 内核维护线程跑,本服务只负责让进程与组播通路在后台活着;
 * 引擎由 EngineRepository 持有,进程被杀后 START_STICKY 重启
 * 服务时 Application 会重建 repository 并按持久化配置重启引擎。
 * 只在 transport 启用且用户开启「后台保活」时运行
 * (EngineRepository.syncKeepAliveService 对齐),不开机自启;
 * 配置已关时被系统拉起也会自停,不空转。
 *
 * 边界:dataSync 类型前台服务在 Android 15 有 6 小时/天上限,
 * 到期系统会停服务——正式版需评估 connectedDevice 类型或
 * 分时策略,骨架阶段先标注(见 README 未验证项)。
 */
class KeepAliveService : Service() {

    private var multicastLock: WifiManager.MulticastLock? = null
    private var wakeLock: PowerManager.WakeLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopSelf()
            return START_NOT_STICKY
        }
        // 配置已关 transport/保活时不空转(START_STICKY 被系统
        // 拉起、或设置改完后旧启动意图才到,都走这里自停)。
        val settings = TransportSettings.load(this)
        if (!settings.enabled || !settings.keepAliveInBackground) {
            stopSelf()
            return START_NOT_STICKY
        }
        val notification = RemoteNotifications.keepAlive(this)
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(
                RemoteNotifications.ID_KEEP_ALIVE, notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
            )
        } else {
            startForeground(RemoteNotifications.ID_KEEP_ALIVE, notification)
        }
        acquireLocks()
        // 内核 transport 节点由 EngineRepository 随引擎启动,
        // 本服务只保进程/组播锁/WakeLock,不自备传输。
        return START_STICKY
    }

    private fun acquireLocks() {
        if (multicastLock?.isHeld != true) {
            val wifi = applicationContext.getSystemService(WifiManager::class.java)
            multicastLock = wifi?.createMulticastLock("littlelaw-discovery")?.apply {
                setReferenceCounted(false)
                acquire()
            }
        }
        if (wakeLock?.isHeld != true) {
            val power = getSystemService(PowerManager::class.java)
            wakeLock = power?.newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK, "littlelaw:sync",
            )?.apply {
                setReferenceCounted(false)
                // 不无限持有:2 小时上限,服务重启时续;防异常路径漏放电量。
                acquire(2 * 60 * 60 * 1000L)
            }
        }
    }

    override fun onDestroy() {
        if (multicastLock?.isHeld == true) multicastLock?.release()
        multicastLock = null
        if (wakeLock?.isHeld == true) wakeLock?.release()
        wakeLock = null
        super.onDestroy()
    }

    companion object {
        const val ACTION_STOP = "dev.littlelaw.android.remote.STOP_KEEP_ALIVE"

        fun start(context: Context) {
            context.startForegroundService(Intent(context, KeepAliveService::class.java))
        }

        fun stop(context: Context) {
            context.startService(
                Intent(context, KeepAliveService::class.java).setAction(ACTION_STOP),
            )
        }
    }
}
