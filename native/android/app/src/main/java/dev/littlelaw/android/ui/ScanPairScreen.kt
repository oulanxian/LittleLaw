package dev.littlelaw.android.ui

import android.Manifest
import android.content.pm.PackageManager
import android.graphics.BitmapFactory
import android.graphics.ImageFormat
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.media.ImageReader
import android.net.Uri
import android.os.Handler
import android.os.HandlerThread
import android.view.Surface
import android.view.TextureView
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.core.LlCore
import dev.littlelaw.android.core.QrCodec
import dev.littlelaw.android.core.TransportSettings
import kotlinx.coroutines.delay

/**
 * 扫码配对页:分段「扫一扫 / 我的二维码」(与 Apple 壳同流程)。
 * - 扫一扫:Camera2 取帧 + ZXing 解码,LLQ3 分片逐帧收集齐套
 *   重组;无相机权限/无摄像头时粘贴引导码、导入图片、手动 IP
 *   三兜底都在本页,不跳空页。
 * - 我的二维码:局域网/远程可切换。局域网码(LLT1.,2 分钟
 *   一次性)同网直连不走中转、单帧展示;远程码(LLB. offer,
 *   10 分钟)经中转回传,qrSplit 分片轮播。扫一扫自动识别
 *   两种码;扫 offer 后应答未能自动回传时展示应答码兜底。
 */
@Composable
fun ScanPairScreen(
    repository: EngineRepository,
    initialMyCode: Boolean = false,
    onBack: () -> Unit,
    onNotice: (String) -> Unit,
) {
    var segment by remember { mutableIntStateOf(if (initialMyCode) 1 else 0) }
    var statusText by remember { mutableStateOf<String?>(null) }
    var errorText by remember { mutableStateOf<String?>(null) }
    var processing by remember { mutableStateOf(false) }
    var answerBlob by remember { mutableStateOf<String?>(null) }

    // LLQ3 分片收集:batch -> 已收帧原文(seq 去重)。
    var collectedFrames by remember { mutableStateOf<List<String>>(emptyList()) }
    var collectedSeqs by remember { mutableStateOf<Set<Int>>(emptySet()) }
    var collectedTotal by remember { mutableIntStateOf(0) }
    var collectedBatch by remember { mutableStateOf<String?>(null) }

    fun submitBlob(blob: String) {
        if (processing) return
        processing = true
        errorText = null
        repository.acceptScannedBlob(blob) { outcome, error ->
            processing = false
            if (error != null) {
                errorText = error
            } else if (outcome != null) {
                statusText = outcome.message
                onNotice(outcome.message)
                if (outcome.answerBlob != null) {
                    answerBlob = outcome.answerBlob
                } else {
                    onBack()
                }
            }
        }
    }

    fun handleScanned(text: String) {
        if (processing || answerBlob != null) return
        val frame = runCatching { LlCore.qrParseFrame(text) }.getOrNull()
        if (frame == null) {
            // 非分片:完整引导码直接处理。
            submitBlob(text)
            return
        }
        val batch = frame.optString("batch").ifEmpty { null }
        val total = frame.optInt("total")
        val seq = frame.optInt("seq")
        if (total <= 0 || seq <= 0) {
            errorText = "二维码分片帧异常(total=$total, seq=$seq)"
            return
        }
        if (batch != collectedBatch || total != collectedTotal) {
            collectedBatch = batch
            collectedTotal = total
            collectedFrames = emptyList()
            collectedSeqs = emptySet()
        }
        if (seq in collectedSeqs) return
        collectedSeqs = collectedSeqs + seq
        collectedFrames = collectedFrames + text
        statusText = "已扫 ${collectedSeqs.size}/$total 帧,继续对准对方二维码"
        if (collectedSeqs.size >= total) {
            val frames = collectedFrames
            collectedFrames = emptyList()
            collectedSeqs = emptySet()
            collectedTotal = 0
            collectedBatch = null
            val blob = runCatching { LlCore.qrReassemble(frames) }
                .getOrElse {
                    errorText = "分片重组失败:${it.message},请重新扫一遍"
                    return
                }
            submitBlob(blob)
        }
    }

    Column(
        modifier = Modifier.fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(
                "‹ 返回",
                modifier = Modifier.clickable(onClick = onBack)
                    .padding(end = 12.dp),
                color = MaterialTheme.colorScheme.primary,
            )
            Text(
                "扫码配对", style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
            )
        }

        SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
            listOf("扫一扫", "我的二维码").forEachIndexed { index, label ->
                SegmentedButton(
                    selected = segment == index,
                    onClick = { segment = index },
                    shape = SegmentedButtonDefaults.itemShape(
                        index = index, count = 2,
                    ),
                ) { Text(label) }
            }
        }

        val answer = answerBlob
        when {
            answer != null -> {
                Text(
                    "应答码:让对方扫下面二维码完成双向配对",
                    style = MaterialTheme.typography.titleMedium,
                )
                QrCarousel(blob = answer)
                CopyBlobButton(answer, onNotice)
                OutlinedButton(onClick = onBack) { Text("完成") }
            }
            segment == 0 -> ScanSection(
                repository = repository,
                collectedText = if (collectedTotal > 0) {
                    "已扫 ${collectedSeqs.size}/$collectedTotal 帧,继续对准对方二维码"
                } else {
                    null
                },
                onScanned = ::handleScanned,
                onPasteSubmit = ::submitBlob,
                onError = { errorText = it },
            )
            else -> MyCodeSection(
                repository = repository,
                onNotice = onNotice,
                onError = { errorText = it },
            )
        }

        statusText?.let {
            Text(it, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        errorText?.let {
            Text(it, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error)
        }
        if (processing) {
            Text("正在配对…", style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun ScanSection(
    repository: EngineRepository,
    collectedText: String?,
    onScanned: (String) -> Unit,
    onPasteSubmit: (String) -> Unit,
    onError: (String) -> Unit,
) {
    val context = LocalContext.current
    var hasCameraPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(
                context, Manifest.permission.CAMERA,
            ) == PackageManager.PERMISSION_GRANTED,
        )
    }
    var permissionDenied by remember { mutableStateOf(false) }
    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        hasCameraPermission = granted
        permissionDenied = !granted
    }
    LaunchedEffect(Unit) {
        if (!hasCameraPermission) {
            permissionLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    if (hasCameraPermission) {
        CameraScanner(
            modifier = Modifier.fillMaxWidth().height(320.dp),
            onScanned = onScanned,
            onError = onError,
        )
        Text(
            collectedText ?: "对准对方的配对二维码(分片码会自动逐帧收集)",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    } else {
        Text(
            if (permissionDenied) {
                "相机权限未开启,无法扫码。可在系统设置中开启," +
                    "或用下面的粘贴/导入图片/手动 IP 配对"
            } else {
                "正在申请相机权限…"
            },
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        OutlinedButton(
            onClick = { permissionLauncher.launch(Manifest.permission.CAMERA) },
        ) { Text("开启相机权限") }
    }

    // 粘贴引导码兜底。
    var pasteText by remember { mutableStateOf("") }
    OutlinedTextField(
        value = pasteText,
        onValueChange = { pasteText = it },
        label = { Text("粘贴对方的配对码(局域网/远程均可)") },
        modifier = Modifier.fillMaxWidth(),
        minLines = 2,
        maxLines = 4,
    )
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Button(
            onClick = { onPasteSubmit(pasteText) },
            enabled = pasteText.isNotBlank(),
        ) { Text("用引导码配对") }

        // 导入图片解码兜底(截图/相册里的二维码)。
        val imagePicker = rememberLauncherForActivityResult(
            ActivityResultContracts.OpenDocument(),
        ) { uri: Uri? ->
            if (uri == null) return@rememberLauncherForActivityResult
            val bitmap = runCatching {
                context.contentResolver.openInputStream(uri)?.use {
                    BitmapFactory.decodeStream(it)
                }
            }.getOrNull()
            if (bitmap == null) {
                onError("图片读取失败,请换一张二维码图片")
                return@rememberLauncherForActivityResult
            }
            val text = QrCodec.decode(bitmap)
            if (text == null) {
                onError("图片里没识别出二维码,请确认是 LittleLaw 配对码截图")
            } else {
                onScanned(text)
            }
        }
        OutlinedButton(
            onClick = { imagePicker.launch(arrayOf("image/*")) },
        ) { Text("导入图片") }
    }

    // 手动 IP 配对兜底(发现不到、扫不了时)。
    var host by remember { mutableStateOf("") }
    var port by remember {
        mutableStateOf(TransportSettings.DEFAULT_GRPC_PORT.toString())
    }
    Text(
        "手动 IP 配对", style = MaterialTheme.typography.titleSmall,
        fontWeight = FontWeight.SemiBold,
    )
    Row(
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OutlinedTextField(
            value = host,
            onValueChange = { host = it },
            label = { Text("对方局域网 IP") },
            singleLine = true,
            modifier = Modifier.weight(1f),
        )
        OutlinedTextField(
            value = port,
            onValueChange = { port = it.filter { c -> c.isDigit() } },
            label = { Text("端口") },
            singleLine = true,
            modifier = Modifier.weight(0.5f),
        )
    }
    OutlinedButton(
        onClick = {
            repository.requestPairAt(host, port.toIntOrNull() ?: 0)
        },
        enabled = host.isNotBlank(),
    ) { Text("发起配对") }
}

@Composable
private fun MyCodeSection(
    repository: EngineRepository,
    onNotice: (String) -> Unit,
    onError: (String) -> Unit,
) {
    // 0=局域网(默认,同网直连最快) 1=远程(经中转)。
    var kind by remember { mutableIntStateOf(0) }
    var lanCode by remember { mutableStateOf<String?>(null) }
    var lanAddresses by remember { mutableStateOf<List<String>>(emptyList()) }
    var lanLoading by remember { mutableStateOf(false) }
    var lanError by remember { mutableStateOf<String?>(null) }
    var offerBlob by remember { mutableStateOf<String?>(null) }
    var loading by remember { mutableStateOf(false) }
    var loadError by remember { mutableStateOf<String?>(null) }

    fun loadLan() {
        lanLoading = true
        lanError = null
        repository.makeLanPairCode { code, addresses, error ->
            lanLoading = false
            lanCode = code
            lanAddresses = addresses
            lanError = error
            if (error != null) onError(error)
        }
    }
    fun loadRemote() {
        loading = true
        loadError = null
        repository.makeOfferBlob { blob, error ->
            loading = false
            offerBlob = blob
            loadError = error
            if (error != null) onError(error)
        }
    }
    LaunchedEffect(kind) {
        if (kind == 0 && lanCode == null && !lanLoading) loadLan()
        if (kind == 1 && offerBlob == null && !loading) loadRemote()
    }
    // 离开本页撤销局域网码,不留活码(一次性短效)。
    DisposableEffect(Unit) {
        onDispose { repository.revokeLanPairCode() }
    }

    SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
        listOf("局域网", "远程").forEachIndexed { index, label ->
            SegmentedButton(
                selected = kind == index,
                onClick = { kind = index },
                shape = SegmentedButtonDefaults.itemShape(
                    index = index, count = 2,
                ),
            ) { Text(label) }
        }
    }

    var localAddresses by remember { mutableStateOf<List<String>>(emptyList()) }
    LaunchedEffect(Unit) {
        repository.fetchLocalAddresses { localAddresses = it }
    }
    Text(
        if (localAddresses.isEmpty()) {
            "本机局域网地址:未检测到(未连 Wi-Fi/局域网)"
        } else {
            "本机局域网地址:${localAddresses.joinToString("、")}"
        },
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )

    if (kind == 0) {
        Text(
            "同一局域网内扫码直连配对,不走中转;2 分钟内有效、只能用一次",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        when {
            lanLoading -> Text("正在生成局域网二维码…")
            lanCode != null -> {
                QrCarousel(blob = lanCode!!, singleFrame = true)
                if (lanAddresses.isNotEmpty()) {
                    Text(
                        "本机地址:${lanAddresses.joinToString("、")}",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                CopyBlobButton(lanCode!!, onNotice)
            }
            else -> Text(
                (lanError ?: "局域网二维码生成失败,内核未连接") +
                    "。不在同一网络时可切换到「远程」二维码",
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall,
            )
        }
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(onClick = { loadLan() }, enabled = !lanLoading) {
                Text("重新生成")
            }
            OutlinedButton(onClick = {
                repository.revokeLanPairCode()
                lanCode = null
                onNotice("已撤销局域网二维码,旧码失效")
            }) { Text("撤销") }
        }
    } else {
        Text(
            "不在同一网络时用:对方扫码后应答经中转回传;" +
                "10 分钟有效,重新生成会使旧码失效",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        when {
            loading -> Text("正在生成远程二维码…")
            offerBlob != null -> {
                QrCarousel(blob = offerBlob!!)
                CopyBlobButton(offerBlob!!, onNotice)
            }
            else -> Text(
                loadError ?: "远程二维码生成失败,内核未连接",
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall,
            )
        }
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(onClick = { loadRemote() }, enabled = !loading) {
                Text("重新生成")
            }
            OutlinedButton(onClick = {
                repository.cancelRemoteOffer()
                offerBlob = null
                onNotice("已取消本次配对邀请,旧二维码失效")
            }) { Text("取消邀请") }
        }
    }
}

/** LLQ3 分片轮播展示:qrSplit 分帧,1.2 秒一帧循环。 */
@Composable
private fun QrCarousel(blob: String, singleFrame: Boolean = false) {
    // 局域网码较短,单帧展示不轮播(2 分钟短效,轮播耽误扫)。
    val frames = remember(blob, singleFrame) {
        if (singleFrame) {
            listOf(blob)
        } else {
            runCatching { LlCore.qrSplit(blob) }.getOrDefault(listOf(blob))
        }
    }
    var index by remember(blob) { mutableIntStateOf(0) }
    LaunchedEffect(blob, frames.size) {
        if (frames.size <= 1) return@LaunchedEffect
        while (true) {
            delay(1200)
            index = (index + 1) % frames.size
        }
    }
    val bitmap = remember(blob, index) {
        runCatching { QrCodec.encode(frames[index % frames.size]) }.getOrNull()
    }
    Column(
        horizontalAlignment = Alignment.CenterHorizontally,
        modifier = Modifier.fillMaxWidth(),
    ) {
        if (bitmap != null) {
            Image(
                bitmap = bitmap.asImageBitmap(),
                contentDescription = "配对二维码",
                modifier = Modifier.size(280.dp),
            )
        } else {
            Text(
                "二维码生成失败:内容过长,请复制引导码发给对方",
                color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall,
            )
        }
        if (frames.size > 1) {
            Spacer(Modifier.height(6.dp))
            Text(
                "第 ${index % frames.size + 1}/${frames.size} 帧(自动轮播,对方扫齐即可)",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun CopyBlobButton(blob: String, onNotice: (String) -> Unit) {
    val clipboard = LocalClipboardManager.current
    OutlinedButton(onClick = {
        clipboard.setText(AnnotatedString(blob))
        onNotice("引导码已复制,可发给对方粘贴配对")
    }) { Text("复制引导码") }
}

/**
 * Camera2 扫码预览:TextureView 预览 + ImageReader YUV 取帧
 * ZXing 解码(节流约 6 帧/秒)。无后置摄像头/打开失败经
 * onError 如实回报,界面仍有粘贴/导入兜底。
 */
@Composable
private fun CameraScanner(
    modifier: Modifier = Modifier,
    onScanned: (String) -> Unit,
    onError: (String) -> Unit,
) {
    val context = LocalContext.current
    val scanner = remember {
        val main = android.os.Handler(android.os.Looper.getMainLooper())
        CameraQrScanner(
            context,
            onScanned = { text -> main.post { onScanned(text) } },
            onError = { msg -> main.post { onError(msg) } },
        )
    }
    DisposableEffect(scanner) {
        onDispose { scanner.close() }
    }
    Box(modifier = modifier) {
        AndroidView(
            factory = { ctx ->
                TextureView(ctx).also { view ->
                    view.surfaceTextureListener = scanner
                    if (view.isAvailable) {
                        scanner.onSurfaceTextureAvailable(
                            view.surfaceTexture!!, view.width, view.height,
                        )
                    }
                }
            },
            modifier = Modifier.fillMaxSize(),
        )
    }
}

private class CameraQrScanner(
    private val context: android.content.Context,
    private val onScanned: (String) -> Unit,
    private val onError: (String) -> Unit,
) : TextureView.SurfaceTextureListener {

    private val thread = HandlerThread("littlelaw-qr-scan").apply { start() }
    private val handler = Handler(thread.looper)
    private var camera: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var reader: ImageReader? = null
    private var sensorOrientation = 90
    @Volatile private var lastDecodeMs = 0L
    @Volatile private var closed = false

    override fun onSurfaceTextureAvailable(
        surface: SurfaceTexture, width: Int, height: Int,
    ) {
        surface.setDefaultBufferSize(1280, 720)
        openCamera(Surface(surface))
    }

    override fun onSurfaceTextureSizeChanged(
        surface: SurfaceTexture, width: Int, height: Int,
    ) = Unit

    override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
        close()
        return true
    }

    override fun onSurfaceTextureUpdated(surface: SurfaceTexture) = Unit

    private fun openCamera(previewSurface: Surface) {
        val manager = context.getSystemService(CameraManager::class.java)
        if (manager == null) {
            onError("系统相机服务不可用,请用粘贴引导码配对")
            return
        }
        val cameraId = manager.cameraIdList.firstOrNull { id ->
            manager.getCameraCharacteristics(id)
                .get(CameraCharacteristics.LENS_FACING) ==
                CameraCharacteristics.LENS_FACING_BACK
        } ?: manager.cameraIdList.firstOrNull()
        if (cameraId == null) {
            onError("本机没有可用摄像头,请用粘贴引导码配对")
            return
        }
        sensorOrientation = manager.getCameraCharacteristics(cameraId)
            .get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
        reader = ImageReader.newInstance(
            1280, 720, ImageFormat.YUV_420_888, 2,
        ).also { imageReader ->
            imageReader.setOnImageAvailableListener({ r ->
                val image = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                try {
                    val now = System.currentTimeMillis()
                    if (now - lastDecodeMs < 160) return@setOnImageAvailableListener
                    lastDecodeMs = now
                    val plane = image.planes[0]
                    val buffer = plane.buffer
                    val rowStride = plane.rowStride
                    val w = image.width
                    val h = image.height
                    val yBytes = ByteArray(w * h)
                    if (rowStride == w) {
                        buffer.get(yBytes, 0, minOf(yBytes.size, buffer.remaining()))
                    } else {
                        val row = ByteArray(rowStride)
                        for (y in 0 until h) {
                            buffer.position(y * rowStride)
                            buffer.get(row, 0, minOf(rowStride, buffer.remaining()))
                            System.arraycopy(row, 0, yBytes, y * w, w)
                        }
                    }
                    val text = QrCodec.decodeYPlane(
                        yBytes, w, h, sensorOrientation,
                    )
                    if (text != null && !closed) {
                        android.os.Handler(android.os.Looper.getMainLooper())
                            .post { if (!closed) onScanned(text) }
                    }
                } catch (e: Exception) {
                    // 单帧解码异常不中断扫描。
                } finally {
                    image.close()
                }
            }, handler)
        }
        try {
            manager.openCamera(
                cameraId,
                object : CameraDevice.StateCallback() {
                    override fun onOpened(device: CameraDevice) {
                        camera = device
                        startSession(device, previewSurface)
                    }

                    override fun onDisconnected(device: CameraDevice) {
                        device.close()
                        camera = null
                    }

                    override fun onError(device: CameraDevice, error: Int) {
                        device.close()
                        camera = null
                        onError("相机打开失败(error=$error),请用粘贴引导码配对")
                    }
                },
                handler,
            )
        } catch (e: SecurityException) {
            onError("相机权限未开启,无法扫码;请授权或用粘贴引导码配对")
        } catch (e: Exception) {
            onError("相机打开失败:${e.message},请用粘贴引导码配对")
        }
    }

    private fun startSession(device: CameraDevice, previewSurface: Surface) {
        val readerSurface = reader?.surface ?: return
        try {
            @Suppress("DEPRECATION")
            device.createCaptureSession(
                listOf(previewSurface, readerSurface),
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(s: CameraCaptureSession) {
                        session = s
                        val request = device.createCaptureRequest(
                            CameraDevice.TEMPLATE_PREVIEW,
                        ).apply {
                            addTarget(previewSurface)
                            addTarget(readerSurface)
                        }.build()
                        runCatching { s.setRepeatingRequest(request, null, handler) }
                    }

                    override fun onConfigureFailed(s: CameraCaptureSession) {
                        onError("相机预览配置失败,请用粘贴引导码配对")
                    }
                },
                handler,
            )
        } catch (e: Exception) {
            onError("相机预览启动失败:${e.message},请用粘贴引导码配对")
        }
    }

    fun close() {
        if (closed) return
        closed = true
        runCatching { session?.close() }
        runCatching { camera?.close() }
        runCatching { reader?.close() }
        session = null
        camera = null
        reader = null
        thread.quitSafely()
    }
}
