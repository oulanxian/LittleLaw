package dev.littlelaw.android.webrtc

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer

/**
 * MediaCodec H264 硬编(被控截屏/通话摄像头上行)。
 *
 * 输入走 Surface:截屏 Bitmap 画进 [inputSurface],或
 * Camera2 直接把该 Surface 作采集目标。输出 Annex-B
 * 样本经 [onSample] 交 LlRtcPeer.sendVideo(codec=0)。
 * SPS/PPS(csd-0/1)在关键帧前补齐(部分厂商编码器
 * 样本内不带,WebRTC 对端解码需要)。
 *
 * 失败不静默:[start] 返回详细原因,远控据此如实失败
 * (无 JPEG 回退),通话回退 JPEG 帧通道。
 */
class H264Encoder(
    private val width: Int,
    private val height: Int,
    private val fps: Int,
    private val bitrateBps: Int,
    private val keyframeIntervalSec: Int = 1,
    private val onSample: (data: ByteArray, keyframe: Boolean) -> Unit,
    private val onError: (String) -> Unit,
) {
    private var codec: MediaCodec? = null
    private var thread: HandlerThread? = null

    @Volatile
    var inputSurface: Surface? = null
        private set

    @Volatile
    private var running = false

    @Volatile
    private var configNals: ByteArray? = null

    val isRunning: Boolean get() = running

    /** 启动编码器;成功返回 null,失败返回详细原因。 */
    @Synchronized
    fun start(): String? {
        if (running) return null
        fun makeFormat(withProfile: Boolean): MediaFormat =
            MediaFormat.createVideoFormat(
            MediaFormat.MIMETYPE_VIDEO_AVC, width, height,
        ).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface,
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrateBps)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(
                MediaFormat.KEY_I_FRAME_INTERVAL, keyframeIntervalSec,
            )
            // WebRTC H264 协商以 Constrained Baseline 为主;
            // 设不上(厂商不支持)时 configure 抛错,下方降级
            // 为不指定 profile 重试一次。
            if (withProfile) {
                setInteger(
                    MediaFormat.KEY_PROFILE,
                    MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline,
                )
                setInteger(
                    MediaFormat.KEY_LEVEL,
                    if (width * height > 1280 * 720) {
                        MediaCodecInfo.CodecProfileLevel.AVCLevel4
                    } else {
                        MediaCodecInfo.CodecProfileLevel.AVCLevel31
                    },
                )
            }
            if (Build.VERSION.SDK_INT >= 31) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
        }
        val handlerThread = HandlerThread("littlelaw-h264-enc").apply { start() }
        thread = handlerThread
        val handler = Handler(handlerThread.looper)
        var lastError: String? = null
        for (attempt in 0..1) {
            try {
                val created = MediaCodec.createEncoderByType(
                    MediaFormat.MIMETYPE_VIDEO_AVC,
                )
                created.setCallback(callback, handler)
                created.configure(
                    makeFormat(withProfile = attempt == 0), null, null,
                    MediaCodec.CONFIGURE_FLAG_ENCODE,
                )
                inputSurface = created.createInputSurface()
                created.start()
                codec = created
                running = true
                return null
            } catch (e: Exception) {
                lastError = "H264 硬编启动失败(${width}x$height@${fps}fps," +
                    "尝试 ${attempt + 1}):${e.message}"
                Log.w(TAG, lastError)
            }
        }
        thread?.quitSafely()
        thread = null
        return lastError ?: "H264 硬编启动失败(原因未知)"
    }

    private val callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) = Unit

        override fun onOutputBufferAvailable(
            codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo,
        ) {
            try {
                val buffer: ByteBuffer? = codec.getOutputBuffer(index)
                if (buffer != null && info.size > 0) {
                    buffer.position(info.offset)
                    buffer.limit(info.offset + info.size)
                    val sample = ByteArray(info.size)
                    buffer.get(sample)
                    val isConfig = info.flags and
                        MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                    val isKeyframe = info.flags and
                        MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                    if (isConfig) {
                        configNals = sample
                    } else if (running) {
                        val out = if (isKeyframe &&
                            configNals != null &&
                            !containsNalType(sample, 7)
                        ) {
                            configNals!! + sample
                        } else {
                            sample
                        }
                        onSample(out, isKeyframe)
                    }
                }
            } catch (e: Exception) {
                onError("H264 编码输出处理失败:${e.message}")
            } finally {
                runCatching { codec.releaseOutputBuffer(index, false) }
            }
        }

        override fun onOutputFormatChanged(
            codec: MediaCodec, format: MediaFormat,
        ) {
            // csd-0/csd-1 是 SPS/PPS(可能已带起始码)。
            val csd0 = format.getByteBuffer("csd-0")
            val csd1 = format.getByteBuffer("csd-1")
            if (csd0 != null) {
                val parts = mutableListOf<ByteArray>()
                for (buf in listOfNotNull(csd0, csd1)) {
                    val dup = buf.duplicate()
                    val bytes = ByteArray(dup.remaining())
                    dup.get(bytes)
                    parts += ensureStartCode(bytes)
                }
                configNals = parts.reduce { a, b -> a + b }
            }
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
            onError(
                "H264 硬编出错:${e.message}" +
                    "(diagnostic=${e.diagnosticInfo}," +
                    "recoverable=${e.isRecoverable})",
            )
        }
    }

    /** 把截屏 Bitmap 画进编码器 Surface(拉伸铺满,长宽比
     *  由调用方保证编码尺寸与画面一致)。 */
    fun drawBitmap(bitmap: Bitmap): Boolean {
        val surface = inputSurface ?: return false
        if (!running) return false
        var canvas: Canvas? = null
        return try {
            canvas = if (Build.VERSION.SDK_INT >= 29) {
                surface.lockHardwareCanvas()
            } else {
                surface.lockCanvas(null)
            }
            canvas.drawBitmap(
                bitmap, null, Rect(0, 0, width, height), Paint(Paint.FILTER_BITMAP_FLAG),
            )
            true
        } catch (e: Exception) {
            Log.w(TAG, "截屏帧画入编码器失败:${e.message}")
            false
        } finally {
            if (canvas != null) {
                runCatching { surface.unlockCanvasAndPost(canvas) }
            }
        }
    }

    fun requestKeyframe() {
        val c = codec ?: return
        runCatching {
            c.setParameters(Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            })
        }
    }

    @Synchronized
    fun stop() {
        running = false
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        codec = null
        runCatching { inputSurface?.release() }
        inputSurface = null
        thread?.quitSafely()
        thread = null
    }

    companion object {
        private const val TAG = "H264Encoder"

        fun containsNalType(data: ByteArray, nalType: Int): Boolean {
            var i = 0
            while (i + 4 < data.size) {
                val startCodeLen = when {
                    data[i].toInt() == 0 && data[i + 1].toInt() == 0 &&
                        data[i + 2].toInt() == 1 -> 3
                    data[i].toInt() == 0 && data[i + 1].toInt() == 0 &&
                        data[i + 2].toInt() == 0 &&
                        data[i + 3].toInt() == 1 -> 4
                    else -> 0
                }
                if (startCodeLen > 0) {
                    val header = data[i + startCodeLen].toInt() and 0x1F
                    if (header == nalType) return true
                    i += startCodeLen
                } else {
                    i++
                }
            }
            return false
        }

        fun ensureStartCode(data: ByteArray): ByteArray {
            val hasStart = data.size >= 3 &&
                data[0].toInt() == 0 && data[1].toInt() == 0 &&
                (data[2].toInt() == 1 ||
                    (data.size >= 4 && data[2].toInt() == 0 &&
                        data[3].toInt() == 1))
            return if (hasStart) data else byteArrayOf(0, 0, 0, 1) + data
        }
    }
}

/**
 * MediaCodec H264 硬解(主控远控画面/通话对端视频)。
 * 输出直接渲染到 UI 的 Surface(TextureView),不经
 * Bitmap 中转。输入 Annex-B 样本([feed]),SPS/PPS
 * 带内传递。尺寸以对端实际码流为准,format 变化经
 * [onSizeChanged] 上报 UI 调整 TextureView 变换。
 */
class H264Decoder(
    private val surface: Surface,
    private val nominalWidth: Int,
    private val nominalHeight: Int,
    private val onSizeChanged: (width: Int, height: Int) -> Unit,
    private val onError: (String) -> Unit,
) {
    private var codec: MediaCodec? = null
    private var thread: HandlerThread? = null
    private val pending = ArrayDeque<ByteArray>()
    private val freeInputs = ArrayDeque<Int>()
    private val lock = Object()

    @Volatile
    private var running = false

    @Volatile
    private var generation = 0

    @Volatile
    private var awaitingKeyframe = true

    @Volatile
    private var restarts = 0

    @Volatile
    var framesRendered: Long = 0
        private set

    /**
     * 启动解码器;成功返回 null,失败返回详细原因。
     *
     * 关键:MediaCodec 设了 Callback 即异步模式,异步模式下
     * 禁止 dequeueInputBuffer(会抛 IllegalStateException,
     * message 常为 null —— 这正是此前「取输入缓冲失败:null」
     * 黑屏的根因)。正确做法是收集 onInputBufferAvailable
     * 给的 index,feed 时配对 queue。
     */
    @Synchronized
    fun start(): String? {
        if (running) return null
        running = true
        val error = startCodecLocked()
        if (error != null) running = false
        return error
    }

    private fun startCodecLocked(): String? {
        return try {
            val format = MediaFormat.createVideoFormat(
                MediaFormat.MIMETYPE_VIDEO_AVC, nominalWidth, nominalHeight,
            )
            if (Build.VERSION.SDK_INT >= 31) {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            // 输入缓冲放大:1440p 关键帧样本可超默认缓冲。
            format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 2 * 1024 * 1024)
            if (thread == null) {
                thread = HandlerThread("littlelaw-h264-dec").apply { start() }
            }
            val created = MediaCodec.createDecoderByType(
                MediaFormat.MIMETYPE_VIDEO_AVC,
            )
            val gen = ++generation
            created.setCallback(makeCallback(gen), Handler(thread!!.looper))
            created.configure(format, surface, null, 0)
            created.start()
            codec = created
            synchronized(lock) { freeInputs.clear() }
            awaitingKeyframe = true
            null
        } catch (e: Exception) {
            "H264 硬解启动失败:${e.javaClass.simpleName}:${e.message}" +
                "(${nominalWidth}x$nominalHeight)"
        }
    }

    /** 解码器出错/缓冲失效时自愈:重建 codec 并等下一关键帧,
     *  不直接黑屏报错;连续重建失败才上报 onError。 */
    private fun recover(reason: String) {
        synchronized(this) {
            if (!running) return
            if (restarts >= MAX_RESTARTS) {
                running = false
                onError("H264 硬解多次重建仍失败($reason),已停止")
                return
            }
            restarts++
            Log.w(TAG, "H264 解码自愈重建 #$restarts:$reason")
            runCatching { codec?.stop() }
            runCatching { codec?.release() }
            codec = null
            synchronized(lock) {
                freeInputs.clear()
                pending.removeAll { !H264Encoder.containsNalType(it, 5) }
            }
            val error = startCodecLocked()
            if (error != null) {
                // Surface 可能已销毁:再试一次后上报。
                if (restarts >= MAX_RESTARTS) {
                    running = false
                    onError(error)
                } else {
                    recover(error)
                }
            }
        }
    }

    /** 喂一帧 Annex-B 样本;缓冲满丢最旧非关键帧,关键帧永不丢。
     *  重建后等关键帧才恢复喂帧(P 帧无参考只会花屏)。 */
    fun feed(data: ByteArray) {
        if (!running || data.isEmpty()) return
        val isKeyframe = H264Encoder.containsNalType(data, 5) ||
            H264Encoder.containsNalType(data, 7)
        if (awaitingKeyframe && !isKeyframe) return
        if (isKeyframe) awaitingKeyframe = false
        synchronized(lock) {
            if (pending.size >= MAX_PENDING) {
                if (isKeyframe) pending.clear() else pending.removeFirst()
            }
            pending.addLast(data)
        }
        drainInput()
    }

    private fun drainInput() {
        while (true) {
            val pair = synchronized(lock) {
                if (pending.isEmpty() || freeInputs.isEmpty()) null
                else freeInputs.removeFirst() to pending.removeFirst()
            } ?: return
            val (index, sample) = pair
            val c = codec ?: return
            try {
                val buffer = c.getInputBuffer(index)
                if (buffer == null || sample.size > buffer.capacity()) {
                    Log.w(TAG, "样本 ${sample.size} 超输入缓冲 " +
                        "${buffer?.capacity() ?: 0},丢帧等关键帧")
                    awaitingKeyframe = true
                    c.queueInputBuffer(index, 0, 0, 0, 0)
                    continue
                }
                buffer.clear()
                buffer.put(sample)
                c.queueInputBuffer(index, 0, sample.size,
                    System.nanoTime() / 1000, 0)
            } catch (e: Exception) {
                // codec 已 flush/释放/分辨率变更导致 index 失效:
                // 自愈重建,不把 null message 抛成终态错误。
                recover("喂帧 ${e.javaClass.simpleName}:${e.message}")
                return
            }
        }
    }

    private fun makeCallback(gen: Int) = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
            if (gen != generation || !running) return
            synchronized(lock) { freeInputs.addLast(index) }
            drainInput()
        }

        override fun onOutputBufferAvailable(
            codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo,
        ) {
            runCatching { codec.releaseOutputBuffer(index, info.size > 0) }
            if (info.size > 0) {
                framesRendered++
                if (framesRendered % 120L == 0L) restarts = 0
            }
        }

        override fun onOutputFormatChanged(
            codec: MediaCodec, format: MediaFormat,
        ) {
            // 分辨率变更(切显示器/画质):只更新尺寸,codec 继续用,
            // 不重建、不报错。
            val w = runCatching { format.getInteger(MediaFormat.KEY_WIDTH) }
                .getOrDefault(0)
            val h = runCatching { format.getInteger(MediaFormat.KEY_HEIGHT) }
                .getOrDefault(0)
            if (w > 0 && h > 0) onSizeChanged(w, h)
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
            if (gen != generation) return
            recover("CodecException diagnostic=${e.diagnosticInfo} " +
                "recoverable=${e.isRecoverable}:${e.message}")
        }
    }

    @Synchronized
    fun stop() {
        running = false
        generation++
        synchronized(lock) { pending.clear(); freeInputs.clear() }
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        codec = null
        thread?.quitSafely()
        thread = null
    }

    companion object {
        private const val TAG = "H264Decoder"
        private const val MAX_PENDING = 8
        private const val MAX_RESTARTS = 5
    }
}

/** I420 原始帧 -> Bitmap(BT.601 limited,与 Qt 壳同口径)。 */
fun i420ToBitmap(data: ByteArray, width: Int, height: Int): Bitmap? {
    if (width <= 0 || height <= 0) return null
    val ySize = width * height
    val uvWidth = (width + 1) / 2
    val uvHeight = (height + 1) / 2
    if (data.size < ySize + 2 * uvWidth * uvHeight) return null
    val pixels = IntArray(ySize)
    val uOffset = ySize
    val vOffset = ySize + uvWidth * uvHeight
    for (row in 0 until height) {
        val yRow = row * width
        val uvRow = (row / 2) * uvWidth
        for (col in 0 until width) {
            val y = (data[yRow + col].toInt() and 0xFF) - 16
            val u = (data[uOffset + uvRow + col / 2].toInt() and 0xFF) - 128
            val v = (data[vOffset + uvRow + col / 2].toInt() and 0xFF) - 128
            val yScaled = 298 * y
            val r = (yScaled + 409 * v + 128) shr 8
            val g = (yScaled - 100 * u - 208 * v + 128) shr 8
            val b = (yScaled + 516 * u + 128) shr 8
            pixels[yRow + col] = (0xFF shl 24) or
                (r.coerceIn(0, 255) shl 16) or
                (g.coerceIn(0, 255) shl 8) or
                b.coerceIn(0, 255)
        }
    }
    return Bitmap.createBitmap(pixels, width, height, Bitmap.Config.ARGB_8888)
}
