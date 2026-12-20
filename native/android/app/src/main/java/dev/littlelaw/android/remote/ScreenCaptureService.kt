package dev.littlelaw.android.remote

import android.app.Activity
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.IBinder
import android.util.DisplayMetrics
import android.view.WindowManager

/**
 * MediaProjection 截屏服务骨架。
 *
 * 合规顺序(Android 14+ 硬要求):
 * 1. 每次会话都经系统授权弹窗(MediaProjectionManager.createScreenCaptureIntent),
 *    授权结果(resultCode+data)只用一次,不可缓存复用;
 * 2. 先以 mediaProjection 类型 startForeground,再 getMediaProjection;
 * 3. createVirtualDisplay 前先 registerCallback。
 *
 * 帧管线:ImageReader 收帧 -> RemoteSessionController.onFrame
 * (WebRTC 硬编直推接入点,骨架阶段只计数丢弃,不落盘、不进内核)。
 * 常驻通知带一键断开;projection 被系统收回时自动收尾清门控。
 */
class ScreenCaptureService : Service() {

    private var projection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var imageReader: ImageReader? = null

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            // 系统收回授权(用户在系统 UI 停止/锁屏策略等):全量收尾。
            RemoteSessionController.disconnect(this@ScreenCaptureService, "系统收回截屏授权")
            stopSelf()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_DISCONNECT -> {
                RemoteSessionController.disconnect(this, "通知栏一键断开")
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_START -> {
                val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED)
                @Suppress("DEPRECATION")
                val data: Intent? = if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableExtra(EXTRA_DATA, Intent::class.java)
                } else {
                    intent.getParcelableExtra(EXTRA_DATA)
                }
                val peerName = intent.getStringExtra(EXTRA_PEER_NAME) ?: "已配对设备"
                if (resultCode != Activity.RESULT_OK || data == null) {
                    // 未拿到系统授权绝不截屏;把失败原因留给 UI 展示。
                    lastError = "截屏授权未通过(resultCode=$resultCode),已取消远控画面"
                    RemoteSessionController.disconnect(this, "截屏授权未通过")
                    stopSelf()
                    return START_NOT_STICKY
                }
                startCapture(resultCode, data, peerName)
            }
        }
        return START_NOT_STICKY
    }

    private fun startCapture(resultCode: Int, data: Intent, peerName: String) {
        // 1) 先前台服务(常驻指示+断开入口),类型 mediaProjection。
        val notification = RemoteNotifications.screenCapture(this, peerName)
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(
                RemoteNotifications.ID_SCREEN_CAPTURE, notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION,
            )
        } else {
            startForeground(RemoteNotifications.ID_SCREEN_CAPTURE, notification)
        }

        // 2) 再取 projection 并注册回调。
        val manager = getSystemService(MediaProjectionManager::class.java)
        val proj = manager?.getMediaProjection(resultCode, data)
        if (proj == null) {
            lastError = "getMediaProjection 返回空(授权已失效或被系统拒绝),已取消远控画面"
            RemoteSessionController.disconnect(this, "截屏授权失效")
            stopSelf()
            return
        }
        projection = proj
        proj.registerCallback(projectionCallback, null)

        // 3) VirtualDisplay -> ImageReader。分辨率取真实屏幕,
        //    正式版按对端能力降采样并走硬编,这里只验证通路。
        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        (getSystemService(WindowManager::class.java))?.defaultDisplay?.getRealMetrics(metrics)
        val width = metrics.widthPixels.coerceAtLeast(1)
        val height = metrics.heightPixels.coerceAtLeast(1)
        val reader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 2)
        imageReader = reader
        reader.setOnImageAvailableListener({ r ->
            val image = r.acquireLatestImage() ?: return@setOnImageAvailableListener
            try {
                RemoteSessionController.onFrame(image.width, image.height, image.timestamp)
            } finally {
                image.close()
            }
        }, null)
        virtualDisplay = proj.createVirtualDisplay(
            "LittleLawRemote",
            width, height, metrics.densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            reader.surface, null, null,
        )
        lastError = null
    }

    override fun onDestroy() {
        virtualDisplay?.release()
        virtualDisplay = null
        imageReader?.close()
        imageReader = null
        projection?.unregisterCallback(projectionCallback)
        projection?.stop()
        projection = null
        super.onDestroy()
    }

    companion object {
        const val ACTION_START = "dev.littlelaw.android.remote.START_CAPTURE"
        const val ACTION_DISCONNECT = "dev.littlelaw.android.remote.DISCONNECT"
        private const val EXTRA_RESULT_CODE = "resultCode"
        private const val EXTRA_DATA = "data"
        private const val EXTRA_PEER_NAME = "peerName"

        /** 最近一次截屏失败的详细原因,UI 展示用;成功后清零。 */
        @Volatile
        var lastError: String? = null
            private set

        /**
         * 系统授权弹窗通过后调用:把一次性授权交给截屏服务。
         * 调用前必须已过 RemoteGate 批准(或本机自检时用户主动发起)。
         */
        fun start(context: Context, resultCode: Int, data: Intent, peerName: String) {
            val intent = Intent(context, ScreenCaptureService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_RESULT_CODE, resultCode)
                .putExtra(EXTRA_DATA, data)
                .putExtra(EXTRA_PEER_NAME, peerName)
            context.startForegroundService(intent)
        }
    }
}
