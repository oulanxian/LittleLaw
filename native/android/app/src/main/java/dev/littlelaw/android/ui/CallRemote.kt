package dev.littlelaw.android.ui

import android.app.Activity
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.graphics.SurfaceTexture
import android.net.Uri
import android.view.Surface
import android.view.TextureView
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import dev.littlelaw.android.core.ConversationItem
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.core.EngineState
import dev.littlelaw.android.core.PeerInfo
import dev.littlelaw.android.remote.ScreenCaptureService
import kotlinx.coroutines.delay
import org.json.JSONObject

/** 连接模式徽标:局域网直连/P2P 直连/中继/离线(routeLabel 原样)。 */
@Composable
internal fun RouteBadge(peer: PeerInfo?) {
    if (peer == null) return
    val (fg, bg) = when (peer.effectiveRoute) {
        "lan" -> Color(0xFF1E7A4C) to Color(0xFFE2F2E7)
        "p2p" -> Color(0xFF1D5FA8) to Color(0xFFE1EDF9)
        "relay" -> Color(0xFF8A6A2B) to Color(0xFFF5EEDD)
        else -> MaterialTheme.colorScheme.onSurfaceVariant to
            MaterialTheme.colorScheme.surfaceVariant
    }
    Text(
        peer.routeText,
        style = MaterialTheme.typography.labelSmall,
        color = fg,
        modifier = Modifier
            .background(bg, RoundedCornerShape(8.dp))
            .padding(horizontal = 8.dp, vertical = 3.dp),
    )
}

internal fun callStateText(state: String, video: Boolean): String = when (state) {
    "outgoing", "requesting", "calling" -> "正在呼叫,等待对方接听…"
    "incoming", "ringing" -> if (video) "对方请求视频通话" else "对方请求语音通话"
    "connecting" -> "对方已接听,正在建立连接…"
    "active" -> "通话中"
    else -> "未通话"
}

internal fun callReasonText(reason: String): String = when (reason) {
    "" -> ""
    "rejected", "declined", "busy" -> "对方拒绝了通话"
    "timeout", "noAnswer", "ringTimeout" -> "对方未接听(响铃超时)"
    "cancelled", "canceled" -> "通话已取消"
    "offline", "peerOffline", "undelivered" -> "对方离线或信令未送达"
    "iceFailed", "connectionFailed", "failed" -> "连接失败(网络/ICE)"
    "hangup", "ended", "normal" -> "通话已结束"
    else -> reason
}

/** H264 硬解渲染面:Surface 交 WebRtcSessionManager 的
 *  解码器,销毁时摘下。buffer 尺寸随视频尺寸更新。 */
@Composable
internal fun WebRtcSurface(
    videoSize: Pair<Int, Int>?,
    attach: (Surface) -> Unit,
    detach: (Surface) -> Unit,
    modifier: Modifier = Modifier,
) {
    AndroidView(
        modifier = modifier,
        factory = { context ->
            TextureView(context).apply {
                surfaceTextureListener =
                    object : TextureView.SurfaceTextureListener {
                        private var surface: Surface? = null
                        override fun onSurfaceTextureAvailable(
                            st: SurfaceTexture, width: Int, height: Int,
                        ) {
                            val created = Surface(st)
                            surface = created
                            attach(created)
                        }

                        override fun onSurfaceTextureSizeChanged(
                            st: SurfaceTexture, width: Int, height: Int,
                        ) = Unit

                        override fun onSurfaceTextureDestroyed(
                            st: SurfaceTexture,
                        ): Boolean {
                            surface?.let {
                                detach(it)
                                it.release()
                            }
                            surface = null
                            return true
                        }

                        override fun onSurfaceTextureUpdated(
                            st: SurfaceTexture,
                        ) = Unit
                    }
            }
        },
        update = { view ->
            val size = videoSize
            if (size != null && view.surfaceTexture != null) {
                view.surfaceTexture?.setDefaultBufferSize(
                    size.first, size.second,
                )
            }
        },
    )
}

/**
 * 独立通话界面:拨打(语音/视频)、来电接听/拒绝、呼叫中/
 * 连接中/通话中状态与时长、静音/摄像头开关、挂断;失败原因
 * (unavailable/lastReason)原样展示,不假装已拨通。
 * [peer] 为拨打目标;来电/进行中由 callState.peerId 对应设备补名。
 */
@Composable
internal fun CallScreen(
    peer: PeerInfo?,
    ready: EngineState.Ready?,
    repository: EngineRepository,
    onClose: () -> Unit,
) {
    val context = LocalContext.current
    val call by repository.callState.collectAsState()
    val mediaStatus by repository.callMedia.status.collectAsState()
    val remoteVideo by repository.callMedia.remoteVideo.collectAsState()
    val webrtcCallBitmap by repository.webrtc.callBitmap.collectAsState()
    val webrtcCallSize by repository.webrtc.callVideoSize.collectAsState()
    var pendingVideo by remember { mutableStateOf<Boolean?>(null) }
    var permissionError by remember { mutableStateOf<String?>(null) }
    val permLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { grants ->
        val video = pendingVideo
        pendingVideo = null
        val micOk = grants[android.Manifest.permission.RECORD_AUDIO] == true
        val camOk = video != true ||
            grants[android.Manifest.permission.CAMERA] == true
        when {
            video == null -> Unit
            !micOk -> permissionError =
                "未授予麦克风权限,无法通话;请在系统设置中允许后重试"
            !camOk -> permissionError =
                "未授予摄像头权限,无法视频通话;可改拨语音或在系统设置中允许"
            peer != null -> repository.callRequest(peer, video)
            call.state == "incoming" ->
                repository.callRespond(call.peerId, accept = true)
        }
    }
    fun ensurePerms(video: Boolean, action: () -> Unit) {
        val need = mutableListOf<String>()
        if (androidx.core.content.ContextCompat.checkSelfPermission(
                context, android.Manifest.permission.RECORD_AUDIO,
            ) != android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            need += android.Manifest.permission.RECORD_AUDIO
        }
        if (video && androidx.core.content.ContextCompat
                .checkSelfPermission(
                    context, android.Manifest.permission.CAMERA,
                ) != android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            need += android.Manifest.permission.CAMERA
        }
        if (need.isEmpty()) {
            action()
        } else {
            pendingVideo = video
            permLauncher.launch(need.toTypedArray())
        }
    }

    LaunchedEffect(Unit) { repository.refreshCallState() }
    var nowMs by remember { mutableStateOf(System.currentTimeMillis()) }
    LaunchedEffect(call.state) {
        while (call.state == "active" || call.state == "connecting" ||
            call.state == "outgoing"
        ) {
            delay(1000)
            nowMs = System.currentTimeMillis()
            repository.refreshCallState()
        }
    }
    val peerId = call.peerId.ifEmpty { peer?.deviceId ?: "" }
    val currentPeer = ready?.peers?.firstOrNull { it.deviceId == peerId }
        ?: peer
    val peerName = currentPeer?.displayName
        ?: ready?.peerName(peerId) ?: peerId.take(8)
    val durationSec = if (call.startedAtMs > 0) {
        ((nowMs - call.startedAtMs) / 1000).coerceAtLeast(0)
    } else {
        0
    }

    Column(
        modifier = Modifier.fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(20.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                "‹ 返回",
                modifier = Modifier.clickable(onClick = onClose)
                    .padding(end = 12.dp),
                color = MaterialTheme.colorScheme.primary,
            )
            Text(
                "通话",
                style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
            )
        }
        Spacer(Modifier.height(24.dp))
        Text(
            peerName,
            style = MaterialTheme.typography.headlineMedium,
            fontWeight = FontWeight.SemiBold,
        )
        RouteBadge(currentPeer)
        Text(
            when {
                call.unavailable != null && call.state == "idle" ->
                    "通话暂不可用:${call.unavailable}"
                call.state == "idle" && call.lastReason.isNotEmpty() ->
                    callReasonText(call.lastReason)
                call.state == "idle" -> "选择语音或视频通话"
                else -> callStateText(call.state, call.video)
            },
            style = MaterialTheme.typography.bodyLarge,
            color = if (call.unavailable != null && call.state == "idle") {
                MaterialTheme.colorScheme.error
            } else {
                MaterialTheme.colorScheme.onSurfaceVariant
            },
        )
        if (call.state == "active" && call.startedAtMs > 0) {
            Text(
                "%02d:%02d".format(durationSec / 60, durationSec % 60),
                style = MaterialTheme.typography.titleMedium,
            )
        }
        if (currentPeer != null && !currentPeer.online &&
            call.state == "idle"
        ) {
            Text(
                "对方当前${currentPeer.routeText},呼叫可能无法接通",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        permissionError?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
            )
        }
        if (call.state == "connecting" || call.state == "active") {
            // 真实媒体阶段:采集/播放状态如实显示(权限/编码失败
            // 都在这里,不假装已接通)。
            Text(
                mediaStatus.ifEmpty { "媒体通道启动中…" },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (call.video && call.state != "idle") {
            Card(modifier = Modifier.fillMaxWidth().height(260.dp)) {
                Box(
                    Modifier.fillMaxSize().background(Color.Black),
                    contentAlignment = Alignment.Center,
                ) {
                    // H264 硬解渲染面(WebRTC);I420/JPEG
                    // Bitmap 盖在其上,三者按可用性互斥显示。
                    WebRtcSurface(
                        videoSize = webrtcCallSize,
                        attach = { repository.webrtc.attachCallSurface(it) },
                        detach = { repository.webrtc.detachCallSurface(it) },
                        modifier = Modifier.fillMaxSize(),
                    )
                    val frame = webrtcCallBitmap ?: remoteVideo
                    if (frame != null) {
                        Image(
                            bitmap = frame.asImageBitmap(),
                            contentDescription = "对方视频画面",
                            modifier = Modifier.fillMaxSize(),
                            contentScale = ContentScale.Fit,
                        )
                    } else if (webrtcCallSize == null) {
                        Text(
                            when (call.state) {
                                "outgoing" -> "等待对方接听…"
                                "connecting" -> "已接听,等待对方第一帧视频…"
                                "active" -> "等待对方视频帧…(对方摄像头可能已关闭)"
                                else -> "视频画面"
                            },
                            color = Color.White,
                            modifier = Modifier.padding(16.dp),
                        )
                    }
                }
            }
        }
        Spacer(Modifier.height(12.dp))
        when (call.state) {
            "idle" -> {
                if (peer != null) {
                    Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                        Button(onClick = {
                            permissionError = null
                            ensurePerms(false) {
                                repository.callRequest(peer, false)
                            }
                        }) { Text("语音通话") }
                        OutlinedButton(onClick = {
                            permissionError = null
                            ensurePerms(true) {
                                repository.callRequest(peer, true)
                            }
                        }) { Text("视频通话") }
                    }
                } else {
                    OutlinedButton(onClick = onClose) { Text("关闭") }
                }
            }
            "incoming" -> {
                Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                    Button(onClick = {
                        permissionError = null
                        ensurePerms(call.video) {
                            repository.callRespond(peerId, accept = true)
                        }
                    }) { Text("接听") }
                    OutlinedButton(onClick = {
                        repository.callRespond(peerId, accept = false)
                    }) {
                        Text("拒绝", color = MaterialTheme.colorScheme.error)
                    }
                }
            }
            else -> {
                Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    OutlinedButton(onClick = {
                        repository.callSetMuted(!call.muted)
                    }) { Text(if (call.muted) "取消静音" else "静音") }
                    OutlinedButton(onClick = {
                        if (call.cameraOff) {
                            ensurePerms(true) {
                                repository.callSetCameraOff(false)
                            }
                        } else {
                            repository.callSetCameraOff(true)
                        }
                    }) {
                        Text(if (call.cameraOff) "打开摄像头" else "关闭摄像头")
                    }
                }
                Button(onClick = { repository.callEnd(peerId) }) {
                    Text("挂断")
                }
            }
        }
    }
}

/**
 * 独立远控界面,主控/被控完全分开:
 * - 主控(controller/requesting):横屏画面 + 工具栏(画质/帧率/
 *   剪贴板/文件/断开),触控映射 remote.sendInput。操作权限以
 *   会话授予为准,不再有本机重复开关。
 * - 被控(host/incoming):共享状态 + 已授予权限 + 开始共享屏幕
 *   (MediaProjection 系统授权,JPEG 帧上行) + 一键断开;
 *   不显示画面画布与主控工具栏。
 * 权限勾选只在协助页(申请/接受前)与邀请弹窗,不在此重复。
 */
@Composable
internal fun RemoteScreen(
    ready: EngineState.Ready?,
    repository: EngineRepository,
    onClose: () -> Unit,
    onNotice: (String) -> Unit,
) {
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    val remote = ready?.remote
    val peerId = remote?.peerId ?: ""
    val peer = ready?.peers?.firstOrNull { it.deviceId == peerId }
    val peerName = peer?.displayName
        ?: remote?.pendingPeerName?.ifEmpty { null }
        ?: ready?.peerName(peerId) ?: ""
    val isController = remote?.role == "controller" ||
        remote?.state == "requesting"
    var quality by remember { mutableStateOf("均衡 1280×720") }
    var fps by remember { mutableStateOf(15) }
    var qualityMenu by remember { mutableStateOf(false) }
    var fpsMenu by remember { mutableStateOf(false) }
    // 被控截屏状态(服务静态状态,1s 刷新上屏)。
    var captureTick by remember { mutableStateOf(0) }
    LaunchedEffect(remote?.state, isController) {
        while (remote?.state == "active" && !isController) {
            delay(1000)
            captureTick++
        }
    }
    @Suppress("UNUSED_EXPRESSION") captureTick

    // 主控横屏看画面;离开界面恢复竖屏(跟随系统)。
    DisposableEffect(isController, remote?.state) {
        val activity = context as? Activity
        if (isController && remote?.state == "active") {
            activity?.requestedOrientation =
                android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        }
        onDispose {
            activity?.requestedOrientation =
                android.content.pm.ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        }
    }

    val webrtcRemoteStatus by repository.webrtc.remoteStatus
        .collectAsState()
    val captureLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val data: Intent? = result.data
        if (result.resultCode == Activity.RESULT_OK && data != null) {
            ScreenCaptureService.start(
                context, result.resultCode, data, peerName,
            )
            onNotice("屏幕共享已启动,画面帧正在发送,常驻通知中可一键断开")
        } else {
            onNotice("你取消了截屏授权,对方看不到你的屏幕")
        }
    }
    val filePicker = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris: List<Uri> ->
        if (uris.isEmpty() || peerId.isEmpty()) {
            return@rememberLauncherForActivityResult
        }
        repository.sendFiles(
            ConversationItem(
                convId = "", name = peerName, preview = "", atMs = 0,
                unread = 0, isGroup = false, peerId = peerId,
            ),
            uris, "",
        ) { _, message -> onNotice(message) }
    }

    Column(
        modifier = Modifier.fillMaxSize().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                "‹ 返回",
                modifier = Modifier.clickable(onClick = onClose)
                    .padding(end = 4.dp),
                color = MaterialTheme.colorScheme.primary,
            )
            Text(
                if (isController) "远控 · $peerName" else "被控 · $peerName",
                style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.weight(1f),
            )
            RouteBadge(peer)
        }
        if (webrtcRemoteStatus.isNotEmpty() &&
            remote?.state == "active"
        ) {
            Text(
                webrtcRemoteStatus,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.primary,
            )
        }
        Text(
            when (remote?.state) {
                "requesting" -> "等待 $peerName 授权…(对方会收到邀请弹窗)"
                "incoming" -> "$peerName 请求协助,待你授权"
                "active" -> if (isController) {
                    "协助中:点按/拖动画面即可操作对方设备"
                } else {
                    "协助中:$peerName 正在查看你的屏幕,你可随时断开"
                }
                else -> "未连接:先在协助页申请或接受协助"
            },
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (remote != null && remote.queuedSignals > 0) {
            Text(
                "排队信令 ${remote.queuedSignals} 条(中转连上后自动发出)",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
            )
        }

        when {
            // ---- 主控:画面 + 工具栏 ----
            remote?.state == "active" && isController && peerId.isNotEmpty() -> {
                RemoteCanvas(
                    peerId = peerId,
                    repository = repository,
                    fps = fps,
                    inputEnabled = remote.permInput,
                    inputDeniedReason = if (!remote.permInput) {
                        "对方未授予操作权限,仅可查看"
                    } else {
                        ""
                    },
                    modifier = Modifier.weight(1f),
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box {
                        OutlinedButton(onClick = { qualityMenu = true }) {
                            Text(quality)
                        }
                        DropdownMenu(
                            expanded = qualityMenu,
                            onDismissRequest = { qualityMenu = false },
                        ) {
                            listOf(
                                "流畅 640×360" to (640 to 360),
                                "均衡 1280×720" to (1280 to 720),
                                "高清 1920×1080" to (1920 to 1080),
                            ).forEach { (label, size) ->
                                DropdownMenuItem(
                                    text = { Text(label) },
                                    onClick = {
                                        quality = label
                                        qualityMenu = false
                                        repository.remoteMediaConfigure(
                                            fps, size.first, size.second,
                                        )
                                    },
                                )
                            }
                        }
                    }
                    Box {
                        OutlinedButton(onClick = { fpsMenu = true }) {
                            Text("${fps}fps")
                        }
                        DropdownMenu(
                            expanded = fpsMenu,
                            onDismissRequest = { fpsMenu = false },
                        ) {
                            listOf(10, 15, 30).forEach { value ->
                                DropdownMenuItem(
                                    text = { Text("${value}fps") },
                                    onClick = {
                                        fps = value
                                        fpsMenu = false
                                        val size = when {
                                            quality.startsWith("流畅") -> 640 to 360
                                            quality.startsWith("高清") ->
                                                1920 to 1080
                                            else -> 1280 to 720
                                        }
                                        repository.remoteMediaConfigure(
                                            value, size.first, size.second,
                                        )
                                    },
                                )
                            }
                        }
                    }
                    OutlinedButton(
                        enabled = remote.permClipboard,
                        onClick = {
                            val text = clipboard.getText()?.text ?: ""
                            if (text.isEmpty()) {
                                onNotice("本机剪贴板没有文本,未同步")
                            } else {
                                repository.remoteSendInput(
                                    peerId,
                                    JSONObject()
                                        .put("kind", "clipboard")
                                        .put("text", text)
                                        .put(
                                            "dataBase64",
                                            android.util.Base64.encodeToString(
                                                text.toByteArray(Charsets.UTF_8),
                                                android.util.Base64.NO_WRAP,
                                            ),
                                        ),
                                )
                                onNotice("剪贴板已发送到对方")
                            }
                        },
                    ) { Text("剪贴板") }
                    OutlinedButton(
                        enabled = remote.permFile,
                        onClick = { filePicker.launch(arrayOf("*/*")) },
                    ) { Text("文件") }
                    Spacer(Modifier.weight(1f))
                    Button(onClick = { repository.remoteEnd() }) {
                        Text("断开")
                    }
                }
            }
            // ---- 被控:状态 + 权限 + 共享/断开 ----
            remote?.state == "active" && !isController -> {
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text(
                            "$peerName 正在查看你的屏幕",
                            style = MaterialTheme.typography.titleMedium,
                        )
                        Text(
                            "已授予权限:查看" +
                                (if (remote.permInput) " · 操作" else " · 仅查看") +
                                (if (remote.permClipboard) " · 剪贴板" else "") +
                                (if (remote.permFile) " · 文件" else ""),
                            style = MaterialTheme.typography.bodyMedium,
                        )
                        Text(
                            when {
                                ScreenCaptureService.isCapturing ->
                                    "屏幕共享中:${ScreenCaptureService.captureWidth}×" +
                                        "${ScreenCaptureService.captureHeight} · " +
                                        "已发送 ${dev.littlelaw.android.remote.RemoteSessionController.sentFrames} 帧"
                                ScreenCaptureService.lastError != null ->
                                    ScreenCaptureService.lastError!!
                                else -> "尚未开始共享:点下方按钮经系统授权后," +
                                    "对方才能看到你的屏幕"
                            },
                            style = MaterialTheme.typography.bodySmall,
                            color = if (ScreenCaptureService.isCapturing) {
                                MaterialTheme.colorScheme.primary
                            } else {
                                MaterialTheme.colorScheme.onSurfaceVariant
                            },
                        )
                        if (!remote.permInput) {
                            Text(
                                "对方只能查看,不能操作你的设备",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            if (!ScreenCaptureService.isCapturing) {
                                Button(onClick = {
                                    val manager = context.getSystemService(
                                        MediaProjectionManager::class.java,
                                    )
                                    if (manager == null) {
                                        onNotice(
                                            "系统不支持截屏" +
                                                "(MediaProjectionManager 不可用)",
                                        )
                                    } else {
                                        captureLauncher.launch(
                                            manager.createScreenCaptureIntent(),
                                        )
                                    }
                                }) { Text("开始共享屏幕") }
                            }
                            Button(onClick = { repository.remoteEnd() }) {
                                Text("一键断开")
                            }
                        }
                    }
                }
            }
            // ---- 待授权/申请中 ----
            remote?.state == "requesting" || remote?.state == "incoming" -> {
                if (remote.state == "incoming") {
                    Text(
                        "接受后将进入被控界面,你还需点「开始共享屏幕」" +
                            "经系统授权对方才能看到画面。权限勾选在协助页/" +
                            "邀请弹窗中调整。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    if (remote.state == "incoming" && peerId.isNotEmpty()) {
                        Button(onClick = {
                            repository.remoteRespond(peerId, accept = true)
                        }) { Text("接受") }
                        OutlinedButton(onClick = {
                            repository.remoteRespond(peerId, accept = false)
                        }) { Text("拒绝") }
                    } else {
                        OutlinedButton(onClick = { repository.remoteEnd() }) {
                            Text("取消申请")
                        }
                    }
                }
            }
            else -> {
                OutlinedButton(onClick = onClose) { Text("关闭") }
            }
        }
    }
}

/**
 * 远控画面画布:按 fps 拉 remote.frameLatest 显示;触控坐标按
 * 画面实际显示矩形(letterbox)归一化后 remote.sendInput。
 * 点按=左键按下/抬起,长按=右键,拖动=按下+移动+抬起。
 */
@Composable
private fun RemoteCanvas(
    peerId: String,
    repository: EngineRepository,
    fps: Int,
    inputEnabled: Boolean,
    inputDeniedReason: String,
    modifier: Modifier = Modifier,
) {
    var bitmap by remember(peerId) {
        mutableStateOf<android.graphics.Bitmap?>(null)
    }
    var frameError by remember(peerId) { mutableStateOf<String?>(null) }
    var frameAtMs by remember(peerId) { mutableStateOf(0L) }
    var frameInfo by remember(peerId) { mutableStateOf("") }
    var boxSize by remember { mutableStateOf(IntSize.Zero) }
    var lastDragPos by remember(peerId) {
        mutableStateOf<Pair<Float, Float>?>(null)
    }
    val webrtcBitmap by repository.webrtc.remoteBitmap.collectAsState()
    val webrtcSize by repository.webrtc.remoteVideoSize.collectAsState()
    val webrtcStatus by repository.webrtc.remoteStatus.collectAsState()

    LaunchedEffect(peerId, fps) {
        while (true) {
            // WebRTC 首帧到达后停 JPEG 拉帧(回退时自动恢复)。
            if (!repository.webrtc.shouldPollRemoteJpeg()) {
                delay(500)
                continue
            }
            runCatching { repository.remoteFrameLatest(peerId) }
                .onSuccess { frame ->
                    if (frame != null && frame.atMs != frameAtMs) {
                        frameAtMs = frame.atMs
                        val bytes = android.util.Base64.decode(
                            frame.dataBase64, android.util.Base64.DEFAULT,
                        )
                        // JPEG 解码放后台,主线程只上屏。
                        bitmap = kotlinx.coroutines.withContext(
                            kotlinx.coroutines.Dispatchers.Default,
                        ) {
                            decodeRemoteFrame(
                                bytes, frame.format, frame.width, frame.height,
                            )
                        }
                        frameInfo =
                            "${frame.width}×${frame.height} · ${frame.format}"
                        frameError = if (bitmap == null) {
                            "画面帧暂不可解码(format=${frame.format}," +
                                "${bytes.size} 字节);键鼠事件仍可发出"
                        } else {
                            null
                        }
                    }
                }
                .onFailure { frameError = "画面暂不可用:${it.message}" }
            delay((1000 / fps.coerceIn(1, 60)).toLong())
        }
    }
    DisposableEffect(peerId) {
        onDispose { repository.remoteFrameStop(peerId) }
    }

    fun normalize(offsetX: Float, offsetY: Float): Pair<Float, Float>? {
        // 画面尺寸以当前显示路为准:WebRTC(I420/H264)
        // 优先,JPEG 帧兜底。
        val frameW = webrtcBitmap?.width ?: webrtcSize?.first
            ?: bitmap?.width ?: return null
        val frameH = webrtcBitmap?.height ?: webrtcSize?.second
            ?: bitmap?.height ?: return null
        if (boxSize.width <= 0 || boxSize.height <= 0) return null
        val scale = minOf(
            boxSize.width.toFloat() / frameW,
            boxSize.height.toFloat() / frameH,
        )
        val dispW = frameW * scale
        val dispH = frameH * scale
        val left = (boxSize.width - dispW) / 2
        val top = (boxSize.height - dispH) / 2
        val x = (offsetX - left) / dispW
        val y = (offsetY - top) / dispH
        if (x < 0f || x > 1f || y < 0f || y > 1f) return null
        return x to y
    }
    fun send(kind: String, x: Float, y: Float, button: Int = 1) {
        if (!inputEnabled) return
        repository.remoteSendInput(
            peerId,
            JSONObject().put("kind", kind)
                .put("x", x.toDouble()).put("y", y.toDouble())
                .put("button", button),
        )
    }

    Column(
        modifier = modifier,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier.fillMaxWidth().weight(1f)
                .background(Color.Black, RoundedCornerShape(12.dp))
                .onSizeChanged { boxSize = it }
                .pointerInput(peerId, inputEnabled, bitmap, webrtcSize, webrtcBitmap) {
                    detectTapGestures(
                        onTap = { offset ->
                            normalize(offset.x, offset.y)?.let { (x, y) ->
                                send("pointerDown", x, y)
                                send("pointerUp", x, y)
                            }
                        },
                        onLongPress = { offset ->
                            normalize(offset.x, offset.y)?.let { (x, y) ->
                                send("pointerDown", x, y, button = 2)
                                send("pointerUp", x, y, button = 2)
                            }
                        },
                    )
                }
                .pointerInput(peerId, inputEnabled, bitmap, webrtcSize, webrtcBitmap) {
                    detectDragGestures(
                        onDragStart = { offset ->
                            normalize(offset.x, offset.y)?.let { (x, y) ->
                                lastDragPos = x to y
                                send("pointerDown", x, y)
                            }
                        },
                        onDrag = { change, _ ->
                            normalize(change.position.x, change.position.y)
                                ?.let { (x, y) ->
                                    lastDragPos = x to y
                                    send("pointerMove", x, y)
                                }
                        },
                        onDragEnd = {
                            lastDragPos?.let { (x, y) ->
                                send("pointerUp", x, y)
                            }
                            lastDragPos = null
                        },
                        onDragCancel = {
                            lastDragPos?.let { (x, y) ->
                                send("pointerUp", x, y)
                            }
                            lastDragPos = null
                        },
                    )
                },
            contentAlignment = Alignment.Center,
        ) {
            // H264 硬解渲染面在最底;I420 Bitmap 次之;
            // JPEG 帧仅在回退/未连通时显示。
            WebRtcSurface(
                videoSize = webrtcSize,
                attach = { repository.webrtc.attachRemoteSurface(it) },
                detach = { repository.webrtc.detachRemoteSurface(it) },
                modifier = Modifier.fillMaxSize(),
            )
            val current = webrtcBitmap
                ?: bitmap.takeIf { repository.webrtc.shouldPollRemoteJpeg() }
            if (current != null) {
                Image(
                    bitmap = current.asImageBitmap(),
                    contentDescription = "对方屏幕画面",
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Fit,
                )
            } else if (webrtcSize == null) {
                Text(
                    frameError ?: "等待对方第一帧画面…",
                    style = MaterialTheme.typography.bodySmall,
                    color = Color.White,
                    modifier = Modifier.padding(16.dp),
                )
            }
        }
        Text(
            listOf(webrtcStatus, frameInfo, frameError ?: "",
                inputDeniedReason)
                .filter { it.isNotEmpty() }.joinToString(" · ")
                .ifEmpty { "画面拉取中…" },
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (inputEnabled) {
            Text(
                "操作:点按=左键 · 长按=右键 · 拖动=移动",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

internal fun decodeRemoteFrame(
    bytes: ByteArray,
    format: String,
    width: Int,
    height: Int,
): android.graphics.Bitmap? {
    if ((format == "raw" || format == "bgra") &&
        width > 0 && height > 0 && bytes.size >= width * height * 4
    ) {
        val pixels = IntArray(width * height)
        for (i in pixels.indices) {
            val o = i * 4
            pixels[i] = (0xFF shl 24) or
                ((bytes[o + 2].toInt() and 0xFF) shl 16) or
                ((bytes[o + 1].toInt() and 0xFF) shl 8) or
                (bytes[o].toInt() and 0xFF)
        }
        return android.graphics.Bitmap.createBitmap(
            pixels, width, height,
            android.graphics.Bitmap.Config.ARGB_8888,
        )
    }
    if (format == "rgba" && width > 0 && height > 0 &&
        bytes.size >= width * height * 4
    ) {
        val pixels = IntArray(width * height)
        for (i in pixels.indices) {
            val o = i * 4
            pixels[i] = (0xFF shl 24) or
                ((bytes[o].toInt() and 0xFF) shl 16) or
                ((bytes[o + 1].toInt() and 0xFF) shl 8) or
                (bytes[o + 2].toInt() and 0xFF)
        }
        return android.graphics.Bitmap.createBitmap(
            pixels, width, height,
            android.graphics.Bitmap.Config.ARGB_8888,
        )
    }
    return android.graphics.BitmapFactory.decodeByteArray(
        bytes, 0, bytes.size,
    )
}
