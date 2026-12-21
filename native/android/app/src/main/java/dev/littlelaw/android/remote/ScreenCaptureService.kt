package dev.littlelaw.android.remote

import android.app.Activity
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.util.DisplayMetrics
import android.view.WindowManager
import dev.littlelaw.android.LittleLawApp
import java.nio.ByteBuffer

/**
 * MediaProjection 截屏服务:真实采集 -> 降采样 -> Bitmap
 * 单路喂 WebRTC H264 硬编(bitmapSink)。远控只走
 * WebRTC,无 JPEG 编码/上行/回退;帧未送入编码时
 * lastError 如实说明,不假装已共享。
 *
 * 合规顺序(Android 14+ 硬要求):
 * 1. 每次会话都经系统授权弹窗,授权结果只用一次不可缓存;
 * 2. 先以 mediaProjection 类型 startForeground,再 getMediaProjection;
 * 3. createVirtualDisplay 前先 registerCallback。
 *
 * 编码参数取 EngineRepository.capture*(主控工具栏画质/帧率):
 * 长边封顶、帧率封顶 15fps(截屏管线上限),
 * 采集/编码/发送全在独立 HandlerThread,不堵主线程。
 * 常驻通知带一键断开;projection 被系统收回时自动收尾。
 */
class ScreenCaptureService : Service() {

    private var projection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var imageReader: ImageReader? = null
    private var captureThread: HandlerThread? = null
    @Volatile private var lastFrameAtMs = 0L
    @Volatile private var sending = false

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            // 系统收回授权(用户在系统 UI 停止/锁屏策略等):全量收尾。
            RemoteSessionController.disconnect(this@ScreenCaptureService, "系统收回截屏授权")
            RemoteSessionController.onDisconnectRequest?.invoke()
            stopSelf()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_DISCONNECT -> {
                RemoteSessionController.disconnect(this, "通知栏一键断开")
                RemoteSessionController.onDisconnectRequest?.invoke()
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
        stopCapturePipeline()
        val notification = RemoteNotifications.screenCapture(this, peerName)
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(
                RemoteNotifications.ID_SCREEN_CAPTURE, notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION,
            )
        } else {
            startForeground(RemoteNotifications.ID_SCREEN_CAPTURE, notification)
        }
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

        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        (getSystemService(WindowManager::class.java))?.defaultDisplay?.getRealMetrics(metrics)
        val repository = (application as? LittleLawApp)?.repository
        val maxW = repository?.captureMaxWidth ?: 1280
        val maxH = repository?.captureMaxHeight ?: 720
        // 按屏幕真实比例降采样到画质上限内(不拉伸)。
        val scale = minOf(
            1f,
            maxW.toFloat() / metrics.widthPixels.coerceAtLeast(1),
            maxH.toFloat() / metrics.heightPixels.coerceAtLeast(1),
        ).coerceAtLeast(0.1f)
        // H264 硬编要求偶数尺寸。
        val width = ((metrics.widthPixels * scale).toInt() / 2 * 2).coerceAtLeast(2)
        val height = ((metrics.heightPixels * scale).toInt() / 2 * 2).coerceAtLeast(2)
        captureWidth = width
        captureHeight = height

        val thread = HandlerThread("littlelaw-capture").apply { start() }
        captureThread = thread
        val handler = Handler(thread.looper)
        val reader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 2)
        imageReader = reader
        reader.setOnImageAvailableListener({ r ->
            val image = r.acquireLatestImage() ?: return@setOnImageAvailableListener
            try {
                val fps = (repository?.captureFps ?: 15).coerceIn(1, 15)
                val now = System.currentTimeMillis()
                if (sending || now - lastFrameAtMs < 1000 / fps) return@setOnImageAvailableListener
                lastFrameAtMs = now
                sending = true
                try {
                    val bitmap = imageToBitmap(
                        image.planes[0].buffer, width, height,
                        image.planes[0].rowStride,
                        image.planes[0].pixelStride,
                    )
                    if (bitmap != null) {
                        try {
                            // 只喂 WebRTC H264 硬编;未消费
                            // (未建连/已失败/硬编不可用)如实
                            // 报错,无 JPEG 上行兜底。
                            val consumed = RemoteSessionController
                                .onBitmap(bitmap, width, height)
                            lastError = if (consumed) {
                                null
                            } else {
                                "截屏帧未送入 WebRTC 编码(WebRTC " +
                                    "未建连/已失败或硬编不可用," +
                                    "见协助状态;无 JPEG 回退)"
                            }
                        } finally {
                            bitmap.recycle()
                        }
                    }
                } finally {
                    sending = false
                }
            } catch (e: Exception) {
                lastError = "截屏帧处理失败:${e.message}"
            } finally {
                image.close()
            }
        }, handler)
        virtualDisplay = proj.createVirtualDisplay(
            "LittleLawRemote",
            width, height, metrics.densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            reader.surface, null, handler,
        )
        isCapturing = true
        lastError = null
    }

    /** RGBA 平面(带 rowStride 填充)-> Bitmap。 */
    private fun imageToBitmap(
        buffer: ByteBuffer, width: Int, height: Int,
        rowStride: Int, pixelStride: Int,
    ): Bitmap? {
        val bitmap: Bitmap = if (pixelStride == 4 && rowStride == width * 4) {
            Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888).apply {
                copyPixelsFromBuffer(buffer)
            }
        } else {
            // 行尾有填充:按 padded 宽度建图再裁剪。
            val paddedWidth = rowStride / pixelStride.coerceAtLeast(1)
            val padded = Bitmap.createBitmap(paddedWidth, height, Bitmap.Config.ARGB_8888)
            padded.copyPixelsFromBuffer(buffer)
            val cropped = Bitmap.createBitmap(padded, 0, 0, width, height)
            if (cropped !== padded) padded.recycle()
            cropped
        }
        return bitmap
    }

    private fun stopCapturePipeline() {
        virtualDisplay?.release()
        virtualDisplay = null
        imageReader?.close()
        imageReader = null
        projection?.unregisterCallback(projectionCallback)
        projection?.stop()
        projection = null
        captureThread?.quitSafely()
        captureThread = null
        isCapturing = false
    }

    override fun onDestroy() {
        stopCapturePipeline()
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

        @Volatile var isCapturing: Boolean = false
            private set
        @Volatile var captureWidth: Int = 0
            private set
        @Volatile var captureHeight: Int = 0
            private set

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
