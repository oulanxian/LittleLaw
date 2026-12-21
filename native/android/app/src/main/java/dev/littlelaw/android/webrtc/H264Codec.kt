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
 * 失败不静默:[start] 返回详细原因,调用方回退 JPEG。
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
                        MediaCodecInfo.CodecProfileLevel.AVCLevel40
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
    private val lock = Object()

    @Volatile
    private var running = false

    @Volatile
    var framesRendered: Long = 0
        private set

    /** 启动解码器;成功返回 null,失败返回详细原因。 */
    @Synchronized
    fun start(): String? {
        if (running) return null
        return try {
            fun makeFormat(withProfile: Boolean): MediaFormat =
            MediaFormat.createVideoFormat(
                MediaFormat.MIMETYPE_VIDEO_AVC, nominalWidth, nominalHeight,
            )
            if (Build.VERSION.SDK_INT >= 31) {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            val handlerThread = HandlerThread("littlelaw-h264-dec")
                .apply { start() }
            thread = handlerThread
            val created = MediaCodec.createDecoderByType(
                MediaFormat.MIMETYPE_VIDEO_AVC,
            )
            created.setCallback(callback, Handler(handlerThread.looper))
            created.configure(format, surface, null, 0)
            created.start()
            codec = created
            running = true
            null
        } catch (e: Exception) {
            thread?.quitSafely()
            thread = null
            "H264 硬解启动失败:${e.message}"
        }
    }

    /** 喂一帧 Annex-B 样本;解码器输入缓冲满时丢最旧帧
     *  (实时画面宁可丢帧不堆延迟),关键帧永不丢。 */
    fun feed(data: ByteArray) {
        if (!running || data.isEmpty()) return
        synchronized(lock) {
            if (pending.size >= MAX_PENDING) {
                val isKeyframe = H264Encoder.containsNalType(data, 5)
                if (isKeyframe) {
                    pending.clear()
                } else {
                    pending.removeFirst()
                }
            }
            pending.addLast(data)
        }
        drainInput()
    }

    private fun drainInput() {
        val c = codec ?: return
        while (true) {
            val index = try {
                c.dequeueInputBuffer(0)
            } catch (e: Exception) {
                onError("H264 解码取输入缓冲失败:${e.message}")
                return
            }
            if (index < 0) return
            val sample = synchronized(lock) {
                if (pending.isEmpty()) null else pending.removeFirst()
            }
            if (sample == null) {
                // 无样本时把缓冲还回去:queue 空缓冲带时间戳 0。
                runCatching {
                    c.queueInputBuffer(index, 0, 0, 0, 0)
                }
                return
            }
            try {
                val buffer = c.getInputBuffer(index)
                if (buffer == null || sample.size > buffer.capacity()) {
                    onError(
                        "H264 样本过大(${sample.size} 字节)超过解码器" +
                            "输入缓冲(${buffer?.capacity() ?: 0}),已丢帧",
                    )
                    c.queueInputBuffer(index, 0, 0, 0, 0)
                    continue
                }
                buffer.clear()
                buffer.put(sample)
                c.queueInputBuffer(
                    index, 0, sample.size,
                    System.nanoTime() / 1000, 0,
                )
            } catch (e: Exception) {
                onError("H264 解码喂帧失败:${e.message}")
                return
            }
        }
    }

    private val callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
            drainInput()
        }

        override fun onOutputBufferAvailable(
            codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo,
        ) {
            // render=true 直接上 Surface。
            runCatching { codec.releaseOutputBuffer(index, info.size > 0) }
            if (info.size > 0) framesRendered++
        }

        override fun onOutputFormatChanged(
            codec: MediaCodec, format: MediaFormat,
        ) {
            val w = format.getInteger(MediaFormat.KEY_WIDTH)
            val h = format.getInteger(MediaFormat.KEY_HEIGHT)
            if (w > 0 && h > 0) onSizeChanged(w, h)
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
            onError(
                "H264 硬解出错:${e.message}" +
                    "(diagnostic=${e.diagnosticInfo}," +
                    "recoverable=${e.isRecoverable})",
            )
        }
    }

    @Synchronized
    fun stop() {
        running = false
        synchronized(lock) { pending.clear() }
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        codec = null
        thread?.quitSafely()
        thread = null
    }

    companion object {
        private const val MAX_PENDING = 8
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
