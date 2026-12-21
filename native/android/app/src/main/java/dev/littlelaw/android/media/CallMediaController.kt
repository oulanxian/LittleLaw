package dev.littlelaw.android.media

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageFormat
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.ImageReader
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.media.audiofx.AutomaticGainControl
import android.media.audiofx.NoiseSuppressor
import android.os.Handler
import android.util.Log
import android.os.HandlerThread
import android.util.Base64
import androidx.core.content.ContextCompat
import dev.littlelaw.android.core.CallStateInfo
import dev.littlelaw.android.core.EngineRepository
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONObject
import java.util.concurrent.Executors
import kotlin.concurrent.thread

/**
 * 通话真实媒体:麦克风 PCM16 16k 单声道 20ms/帧 + 前摄
 * Camera2(<=640x480)。WebRTC 连通前走帧通道
 * (call.sendMediaFrame 音频 pcm16/视频 jpeg),连通后
 * 麦 PCM 与摄像头 H264 硬编走 PeerConnection(见
 * WebRtcSessionManager),对端帧在此播放(AudioTrack)
 * 与解码显示([remoteVideo],I420/H264 Surface 在 UI 层)。
 * 静音/关摄像头时停发对应帧(内核亦门控,双保险)。
 * 权限未授予如实写进 [status]。
 */
class CallMediaController(
    private val context: Context,
    private val repository: EngineRepository,
) {
    private val _status = MutableStateFlow("")
    val status: StateFlow<String> = _status.asStateFlow()

    private val _remoteVideo = MutableStateFlow<Bitmap?>(null)
    val remoteVideo: StateFlow<Bitmap?> = _remoteVideo.asStateFlow()

    @Volatile private var running = false
    @Volatile private var muted = false
    @Volatile private var configKey = ""
    private var audioThread: Thread? = null
    private var audioRecord: AudioRecord? = null
    private var audioTrack: AudioTrack? = null
    private val playExecutor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "littlelaw-call-play").apply { isDaemon = true }
    }
    private var cameraThread: HandlerThread? = null
    private var cameraDevice: CameraDevice? = null
    private var cameraSession: CameraCaptureSession? = null
    private var cameraReader: ImageReader? = null
    @Volatile private var lastVideoAtMs = 0L
    @Volatile private var audioError: String? = null
    @Volatile private var cameraError: String? = null
    @Volatile private var sendingAudio = false
    @Volatile private var sendingVideo = false

    /** 随 call.state 同步启停(connecting/active 采集,idle 全停)。 */
    @Synchronized
    fun sync(call: CallStateInfo) {
        if (call.state != "connecting" && call.state != "active") {
            if (running) stopAll()
            return
        }
        muted = call.muted
        val key = "${call.video}|${call.cameraOff}"
        if (running && key == configKey) {
            publishStatus(call)
            return
        }
        configKey = key
        running = true
        setAudioMode(call.video)
        startAudio()
        if (call.video && !call.cameraOff) startCamera() else stopCamera()
        publishStatus(call)
    }

    private fun publishStatus(call: CallStateInfo) {
        val parts = mutableListOf<String>()
        parts += when {
            audioError != null -> "麦克风不可用:$audioError"
            call.muted -> "已静音(不发送音频)"
            sendingAudio -> "麦克风采集中"
            else -> "麦克风启动中"
        }
        if (call.video) {
            parts += when {
                call.cameraOff -> "摄像头已关闭"
                cameraError != null -> "摄像头不可用:$cameraError"
                sendingVideo -> "摄像头采集中"
                else -> "摄像头启动中"
            }
        }
        val webrtcStatus = repository.webrtc.callStatus.value
        if (webrtcStatus.isNotEmpty()) parts += webrtcStatus
        _status.value = parts.joinToString(" · ")
    }

    @Synchronized
    private fun stopAll() {
        running = false
        configKey = ""
        stopAudio()
        stopCamera()
        playExecutor.execute {
            runCatching { audioTrack?.pause(); audioTrack?.flush() }
        }
        _remoteVideo.value = null
        _status.value = ""
        val am = context.getSystemService(AudioManager::class.java)
        runCatching { am?.mode = AudioManager.MODE_NORMAL }
    }

    private fun setAudioMode(video: Boolean) {
        val am = context.getSystemService(AudioManager::class.java) ?: return
        runCatching {
            am.mode = AudioManager.MODE_IN_COMMUNICATION
            @Suppress("DEPRECATION")
            am.isSpeakerphoneOn = video
        }
    }

    private fun hasPermission(name: String): Boolean =
        ContextCompat.checkSelfPermission(context, name) ==
            PackageManager.PERMISSION_GRANTED

    // ---- 音频采集 ----

    private fun startAudio() {
        if (audioThread?.isAlive == true) return
        if (!hasPermission(Manifest.permission.RECORD_AUDIO)) {
            audioError = "未授予麦克风权限"
            return
        }
        audioError = null
        audioThread = thread(name = "littlelaw-call-mic", isDaemon = true) {
            val frameBytes = SAMPLE_RATE / 50 * 2 // 20ms PCM16 单声道
            val minBuffer = AudioRecord.getMinBufferSize(
                SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            @Suppress("MissingPermission")
            val record = runCatching {
                AudioRecord(
                    MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                    SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                    maxOf(minBuffer, frameBytes * 4),
                )
            }.getOrNull()
            if (record == null || record.state != AudioRecord.STATE_INITIALIZED) {
                audioError = "AudioRecord 初始化失败(麦克风被占用?)"
                record?.release()
                return@thread
            }
            audioRecord = record
            // 回声消除/降噪/增益:设备支持才开,不支持不报错。
            runCatching {
                if (AcousticEchoCanceler.isAvailable()) {
                    AcousticEchoCanceler.create(record.audioSessionId)?.enabled = true
                }
                if (NoiseSuppressor.isAvailable()) {
                    NoiseSuppressor.create(record.audioSessionId)?.enabled = true
                }
                if (AutomaticGainControl.isAvailable()) {
                    AutomaticGainControl.create(record.audioSessionId)?.enabled = true
                }
            }
            val buffer = ByteArray(frameBytes)
            runCatching { record.startRecording() }.onFailure {
                audioError = "麦克风启动失败:${it.message}"
                return@thread
            }
            sendingAudio = true
            while (running) {
                var read = 0
                while (read < frameBytes && running) {
                    val n = record.read(buffer, read, frameBytes - read)
                    if (n <= 0) break
                    read += n
                }
                if (read <= 0) {
                    if (running) audioError = "麦克风读取失败"
                    break
                }
                if (muted) continue
                val frame = buffer.copyOf(read)
                // WebRTC 已连通走 PC 音频轨,否则帧通道。
                if (repository.webrtc.sendCallAudio(frame)) {
                    sendingAudio = true
                    continue
                }
                val error = repository.callSendMediaFrame(
                    "audio", "pcm16", frame,
                )
                if (error == "notInCall") break
            }
            sendingAudio = false
            runCatching { record.stop() }
            record.release()
            if (audioRecord === record) audioRecord = null
        }
    }

    private fun stopAudio() {
        runCatching { audioRecord?.stop() }
        audioThread?.interrupt()
        audioThread = null
        sendingAudio = false
    }

    // ---- 摄像头采集(Camera2 前摄 JPEG) ----

    private fun startCamera() {
        if (cameraDevice != null || cameraThread != null) return
        if (!hasPermission(Manifest.permission.CAMERA)) {
            cameraError = "未授予摄像头权限"
            return
        }
        cameraError = null
        val manager = context.getSystemService(CameraManager::class.java)
        if (manager == null) {
            cameraError = "CameraManager 不可用"
            return
        }
        val cameraId = runCatching {
            manager.cameraIdList.firstOrNull { id ->
                manager.getCameraCharacteristics(id).get(
                    CameraCharacteristics.LENS_FACING,
                ) == CameraCharacteristics.LENS_FACING_FRONT
            } ?: manager.cameraIdList.firstOrNull()
        }.getOrNull()
        if (cameraId == null) {
            cameraError = "未找到摄像头"
            return
        }
        val characteristics = manager.getCameraCharacteristics(cameraId)
        val sizes = characteristics.get(
            CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP,
        )?.getOutputSizes(ImageFormat.JPEG)?.toList().orEmpty()
        val size = sizes.filter { it.width <= 640 && it.height <= 480 }
            .maxByOrNull { it.width * it.height }
            ?: sizes.minByOrNull { it.width * it.height }
        if (size == null) {
            cameraError = "摄像头不支持 JPEG 输出"
            return
        }
        val sensorOrientation = characteristics.get(
            CameraCharacteristics.SENSOR_ORIENTATION,
        ) ?: 0
        val thread = HandlerThread("littlelaw-call-camera").apply { start() }
        cameraThread = thread
        val handler = Handler(thread.looper)
        val reader = ImageReader.newInstance(size.width, size.height, ImageFormat.JPEG, 2)
        cameraReader = reader
        // H264 硬编 Surface 作第二采集目标(WebRTC 视频);
        // 硬编不可用返回 null,摄像头只走 JPEG 如实标注。
        val encoderSurface = repository.webrtc.prepareCallEncoder(
            size.width, size.height,
        )
        if (encoderSurface == null) {
            Log.w(TAG, "通话 H264 硬编不可用,视频走 JPEG 帧通道")
        }
        reader.setOnImageAvailableListener({ r ->
            val image = r.acquireLatestImage() ?: return@setOnImageAvailableListener
            try {
                val now = System.currentTimeMillis()
                if (now - lastVideoAtMs < 100) return@setOnImageAvailableListener
                lastVideoAtMs = now
                if (repository.webrtc.callWebRtcConnected()) {
                    // WebRTC H264 已连通:JPEG 停发省带宽。
                    sendingVideo = true
                    return@setOnImageAvailableListener
                }
                val plane = image.planes[0].buffer
                val bytes = ByteArray(plane.remaining())
                plane.get(bytes)
                val error = repository.callSendMediaFrame(
                    "video", "jpeg", bytes, size.width, size.height,
                )
                sendingVideo = error == null
                if (error != null && error != "cameraOff" && error != "notInCall") {
                    cameraError = "视频帧未送达:$error"
                }
            } catch (e: Exception) {
                cameraError = "摄像头取帧失败:${e.message}"
            } finally {
                image.close()
            }
        }, handler)
        @Suppress("MissingPermission")
        runCatching {
            manager.openCamera(cameraId, object : CameraDevice.StateCallback() {
                override fun onOpened(device: CameraDevice) {
                    cameraDevice = device
                    if (!running) {
                        stopCamera()
                        return
                    }
                    val targets = mutableListOf(reader.surface)
                    encoderSurface?.let { targets.add(it) }
                    @Suppress("DEPRECATION")
                    device.createCaptureSession(
                        targets,
                        object : CameraCaptureSession.StateCallback() {
                            override fun onConfigured(session: CameraCaptureSession) {
                                cameraSession = session
                                val request = device.createCaptureRequest(
                                    CameraDevice.TEMPLATE_RECORD,
                                ).apply {
                                    addTarget(reader.surface)
                                    encoderSurface?.let { addTarget(it) }
                                    set(
                                        CaptureRequest.CONTROL_AF_MODE,
                                        CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO,
                                    )
                                    set(CaptureRequest.JPEG_QUALITY, 60.toByte())
                                    set(CaptureRequest.JPEG_ORIENTATION, sensorOrientation)
                                }.build()
                                runCatching {
                                    session.setRepeatingRequest(request, null, handler)
                                }.onFailure {
                                    cameraError = "摄像头预览启动失败:${it.message}"
                                }
                            }

                            override fun onConfigureFailed(session: CameraCaptureSession) {
                                cameraError = "摄像头会话配置失败"
                            }
                        },
                        handler,
                    )
                }

                override fun onDisconnected(device: CameraDevice) {
                    device.close()
                    if (cameraDevice === device) cameraDevice = null
                    cameraError = "摄像头已断开"
                }

                override fun onError(device: CameraDevice, error: Int) {
                    device.close()
                    if (cameraDevice === device) cameraDevice = null
                    cameraError = "摄像头错误(code=$error)"
                }
            }, handler)
        }.onFailure {
            cameraError = "打开摄像头失败:${it.message}"
            stopCamera()
        }
    }

    @Synchronized
    private fun stopCamera() {
        runCatching { cameraSession?.close() }
        cameraSession = null
        runCatching { cameraDevice?.close() }
        cameraDevice = null
        runCatching { cameraReader?.close() }
        cameraReader = null
        cameraThread?.quitSafely()
        cameraThread = null
        sendingVideo = false
    }

    // ---- 对端帧播放/显示 ----

    /** callMediaFrame 事件:音频 pcm16 播放,视频 jpeg 解码显示。 */
    fun onRemoteFrame(event: JSONObject) {
        val kind = event.optString("kind")
        val codec = event.optString("codec")
        val payload = event.optString("payloadBase64")
        if (payload.isEmpty()) return
        when {
            kind == "audio" && codec == "pcm16" -> {
                val bytes = runCatching {
                    Base64.decode(payload, Base64.DEFAULT)
                }.getOrNull() ?: return
                playExecutor.execute { playPcm(bytes) }
            }
            kind == "video" && codec == "jpeg" -> {
                playExecutor.execute {
                    val bytes = runCatching {
                        Base64.decode(payload, Base64.DEFAULT)
                    }.getOrNull() ?: return@execute
                    val bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                    if (bitmap != null) _remoteVideo.value = bitmap
                }
            }
            else -> {
                // 未知编码不假装能播,状态里如实标注一次。
                if (_status.value.isEmpty() || !_status.value.contains("不支持")) {
                    _status.value = "对方媒体编码 $kind/$codec 本机暂不支持播放"
                }
            }
        }
    }

    /** WebRTC 对端 PCM16 播放(与帧通道同播放器)。 */
    fun playRemotePcm(bytes: ByteArray) {
        playExecutor.execute { playPcm(bytes) }
    }

    private fun playPcm(bytes: ByteArray) {
        var track = audioTrack
        if (track == null || track.state != AudioTrack.STATE_INITIALIZED) {
            val minBuffer = AudioTrack.getMinBufferSize(
                SAMPLE_RATE, AudioFormat.CHANNEL_OUT_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            track = runCatching {
                AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                            .build(),
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setSampleRate(SAMPLE_RATE)
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .build(),
                    )
                    .setBufferSizeInBytes(maxOf(minBuffer, SAMPLE_RATE))
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()
            }.getOrNull()
            audioTrack = track
            if (track == null || track.state != AudioTrack.STATE_INITIALIZED) {
                audioError = "AudioTrack 初始化失败,听不到对方声音"
                return
            }
        }
        if (track.playState != AudioTrack.PLAYSTATE_PLAYING) {
            runCatching { track.play() }
        }
        track.write(bytes, 0, bytes.size)
    }

    companion object {
        const val SAMPLE_RATE = 16000
        private const val TAG = "CallMedia"
    }
}
