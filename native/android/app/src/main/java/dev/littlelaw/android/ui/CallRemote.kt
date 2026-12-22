package dev.littlelaw.android.ui

import android.app.Activity
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.LocalConfiguration
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.graphics.SurfaceTexture
import android.net.Uri
import android.view.Surface
import android.view.TextureView
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.Canvas
import androidx.compose.ui.geometry.Offset
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.OutlinedTextField
import dev.littlelaw.android.remote.RemoteBounds
import dev.littlelaw.android.remote.WheelSteps
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.TextButton
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.PanTool
import androidx.compose.material.icons.outlined.ZoomIn
import androidx.compose.material.icons.outlined.ZoomOut
import androidx.compose.material.icons.outlined.KeyboardArrowUp
import androidx.compose.material.icons.outlined.SwipeVertical
import androidx.compose.material.icons.outlined.KeyboardArrowDown
import androidx.compose.material.icons.outlined.Mouse
import androidx.compose.material.icons.outlined.PlayArrow
import androidx.compose.material.icons.outlined.CropFree
import androidx.compose.material.icons.outlined.TouchApp
import androidx.compose.material.icons.outlined.Monitor
import androidx.compose.material.icons.outlined.Build
import androidx.compose.material.icons.outlined.FitScreen
import androidx.compose.material.icons.outlined.Keyboard
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.foundation.layout.width
import androidx.compose.ui.text.style.TextOverflow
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
 *   (MediaProjection 系统授权,WebRTC H264 上行,无 JPEG 回退) + 一键断开;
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
    val sessionKey = remote?.sessionId
    var paused by remember(sessionKey) { mutableStateOf(false) }
    val androidHost = peer?.platform.equals("android", ignoreCase = true)
    val mac = peer?.platform.equals("macos", ignoreCase = true)
    val activity = generateSequence(context) { (it as? android.content.ContextWrapper)?.baseContext }
        .filterIsInstance<Activity>().firstOrNull()
    val landscape = LocalConfiguration.current.orientation == Configuration.ORIENTATION_LANDSCAPE
    var expanded by remember(sessionKey) { mutableStateOf(true) }
    var mode by remember(sessionKey, androidHost) { mutableStateOf(if (androidHost) TouchMode.Direct else TouchMode.Pad) }
    val mouse = remember(sessionKey, peerId) { RemoteMouse { repository.remoteSendInput(peerId, it) } }
    var speed by remember { mutableStateOf(1f) }
    var cursorDp by remember { mutableStateOf(14f) }
    var qualityHeight by remember { mutableStateOf(1080) }
    var qualityFps by remember { mutableStateOf(30) }
    var zoom by remember(sessionKey) { mutableStateOf(1f) }
    DisposableEffect(activity) {
        val original = activity?.requestedOrientation
        onDispose { if (original != null) activity.requestedOrientation = original }
    }
    var tools by remember(sessionKey) { mutableStateOf(false) }
    var typing by remember(sessionKey) { mutableStateOf(false) }
    val videoSize by repository.webrtc.remoteVideoSize.collectAsState()
    val videoBitmap by repository.webrtc.remoteBitmap.collectAsState()
    val hasFrame = videoBitmap != null || videoSize?.let { it.first > 0 && it.second > 0 } == true
    val active = remote?.state == "active"
    // 被控截屏状态(服务静态状态,1s 刷新上屏)。
    var captureTick by remember { mutableStateOf(0) }
    LaunchedEffect(remote?.state, isController) {
        while (remote?.state == "active" && !isController) {
            delay(1000)
            captureTick++
        }
    }
    @Suppress("UNUSED_EXPRESSION") captureTick

    // Android may return an authorization after the original session ended.
    var pendingCapture by remember { mutableStateOf<Pair<String, String>?>(null) }
    var pendingFiles by remember { mutableStateOf<Pair<String, String>?>(null) }
    fun stillActive(target: Pair<String, String>?, role: String): Boolean {
        val current = (repository.state.value as? EngineState.Ready)?.remote ?: return false
        return current.state == "active" && current.role == role && current.peerId == peerId &&
            current.sessionId.isNotEmpty() && target == (current.peerId to current.sessionId)
    }
    val captureLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val valid = stillActive(pendingCapture, "host")
        pendingCapture = null
        if (!valid) return@rememberLauncherForActivityResult
        val data: Intent? = result.data
        if (result.resultCode == Activity.RESULT_OK && data != null) {
            ScreenCaptureService.start(
                context, result.resultCode, data, peerName,
            )
            onNotice("正在启动共享，可从通知栏停止")
        } else {
            onNotice("你取消了截屏授权,对方看不到你的屏幕")
        }
    }
    val filePicker = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris: List<Uri> ->
        val valid = stillActive(pendingFiles, "controller")
        pendingFiles = null
        if (!valid || uris.isEmpty() ||
            (repository.state.value as? EngineState.Ready)?.remote?.permFile != true) {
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

    val compactKeyboard = typing && landscape && WindowInsets.ime.getBottom(LocalDensity.current) > 0
    val controlling = active && isController
    val enabled = controlling && remote?.permInput == true && !paused && hasFrame
    DisposableEffect(mouse, enabled, mode, expanded, landscape) {
        onDispose { mouse.release() }
    }
    Column(
        modifier = Modifier.fillMaxSize().safeDrawingPadding()
            .padding(horizontal = if (controlling) 4.dp else 12.dp, vertical = 3.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (!controlling || (expanded && !typing)) Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            TextButton(onClick = onClose) { Text("收起") }
            Column(Modifier.weight(1f)) {
                Text(peerName, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.titleMedium)
                Text(when {
                    !active -> "等待授权"
                    !isController -> if (remote?.permInput == true) "对方可操作" else "对方仅可查看"
                    paused -> "已暂停操作"
                    remote?.permInput == true -> "可操作"
                    else -> "仅查看"
                }, style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.primary)
            }
            Button(
                colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error),
                onClick = { repository.remoteEnd() },
            ) { Text(if (active) "断开" else "取消申请") }
        }
        if (remote != null && remote.queuedSignals > 0) {
            Text("正在等待网络恢复", style = MaterialTheme.typography.bodySmall)
        }

        when {
            // ---- 主控:画面 + 工具栏 ----
            remote?.state == "active" && isController && peerId.isNotEmpty() -> {
                Box(Modifier.weight(1f)) {
                RemoteCanvas(peerId, repository, enabled, mode, androidHost, mouse, speed, zoom,
                    { zoom = it }, Modifier.fillMaxSize(), cursorDp)
                // 悬浮工具层:叠在画面上,不挤压/不改变画面尺寸(ToDesk 式)。
                Column(
                    Modifier.align(Alignment.BottomCenter).fillMaxWidth()
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                if (!expanded) {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                        ToolBtn(Icons.Outlined.Build, "工具", true) { expanded = true }
                    }
                } else {
                    if (typing && enabled) {
                        Column(Modifier.fillMaxWidth()
                            .background(Color(0xE61C1F26), RoundedCornerShape(16.dp))
                            .padding(10.dp)) {
                            RemoteKeyboard(androidHost, mac, compactKeyboard, { typing = false }) { repository.remoteSendInput(peerId, it) }
                        }
                    }
                    if (!compactKeyboard || !enabled) Row(Modifier.fillMaxWidth()
                        .background(Color(0xE61C1F26), RoundedCornerShape(20.dp))
                        .padding(horizontal = 6.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        Box {
                            ToolBtn(
                                if (!remote.permInput) Icons.Outlined.Monitor else mode.icon,
                                if (!remote.permInput) "屏幕" else mode.title,
                                true,
                            ) { tools = true }
                            DropdownMenu(expanded = tools, onDismissRequest = { tools = false }) {
                                if (remote.permInput) {
                                    TouchMode.entries.filter { !androidHost || it == TouchMode.Direct || it == TouchMode.Zoom }.forEach { item ->
                                        DropdownMenuItem(text = { Text(item.hint) }, onClick = {
                                            mode = item; paused = false; tools = false
                                        })
                                    }
                                    if (!androidHost) DropdownMenuItem(text = { Text("指针速度  " + speed + "×") },
                                        onClick = { speed = when (speed) { 1f -> 1.6f; 1.6f -> 0.6f; else -> 1f } })
                                    DropdownMenuItem(text = { Text("指针大小  " + cursorDp.toInt()) },
                                        onClick = { cursorDp = when (cursorDp) { 14f -> 18f; 18f -> 24f; else -> 14f } })
                                    DropdownMenuItem(text = { Text(if (paused) "恢复操作" else "暂停操作") },
                                        onClick = { paused = !paused; tools = false; typing = false })
                                }
                                listOf(480 to 854, 720 to 1280, 1080 to 1920, 1440 to 2560).forEach { (h, w) ->
                                    DropdownMenuItem(text = { Text("画质 " + h + "p" + if (qualityHeight == h) " ✓" else "") },
                                        onClick = { qualityHeight = h; tools = false
                                            repository.remoteSendInput(peerId, JSONObject().put("kind", "mediaQuality")
                                                .put("width", w).put("height", h).put("fps", qualityFps)) })
                                }
                                listOf(15, 30, 60).forEach { fps ->
                                    DropdownMenuItem(text = { Text("帧率 " + fps + "fps" + if (qualityFps == fps) " ✓" else "") },
                                        onClick = { qualityFps = fps; tools = false
                                            repository.remoteSendInput(peerId, JSONObject().put("kind", "mediaQuality")
                                                .put("width", qualityHeight * 16 / 9).put("height", qualityHeight).put("fps", fps)) })
                                }
                                (0 until 4).forEach { index ->
                                    DropdownMenuItem(text = { Text("显示器 " + (index + 1)) },
                                        onClick = { tools = false
                                            repository.remoteSendInput(peerId, JSONObject().put("kind", "displaySelect").put("index", index)) })
                                }
                                if (activity != null) DropdownMenuItem(text = { Text(if (landscape) "切换竖屏" else "切换横屏") },
                                    onClick = {
                                        tools = false
                                        activity.requestedOrientation = if (landscape) ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
                                            else ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                                    })
                                if (remote.permClipboard) DropdownMenuItem(text = { Text("发送剪贴板文本") }, onClick = {
                                    tools = false
                                    val text = clipboard.getText()?.text.orEmpty()
                                    if (text.isEmpty()) onNotice("剪贴板没有文本")
                                    else repository.remoteSendInput(peerId, JSONObject()
                                        .put("kind", "clipboard").put("text", text)
                                        .put("dataBase64", android.util.Base64.encodeToString(
                                            text.toByteArray(Charsets.UTF_8), android.util.Base64.NO_WRAP)))
                                })
                                if (remote.permFile) DropdownMenuItem(text = { Text("选择文件") }, onClick = {
                                    tools = false
                                    pendingFiles = peerId to remote.sessionId
                                    filePicker.launch(arrayOf("*/*"))
                                })
                            }
                        }
                        Row(Modifier.weight(1f).horizontalScroll(rememberScrollState())) {
                            when {
                                !remote.permInput || mode == TouchMode.Zoom -> {
                                    ToolBtn(Icons.Outlined.ZoomOut, "缩小") { zoom = (zoom / 1.25f).coerceAtLeast(1f) }
                                    ToolBtn(Icons.Outlined.FitScreen, "适应") { zoom = 1f }
                                    ToolBtn(Icons.Outlined.ZoomIn, "放大") { zoom = (zoom * 1.25f).coerceAtMost(5f) }
                                }
                                paused -> ToolBtn(Icons.Outlined.PlayArrow, "恢复") { paused = false }
                                enabled && androidHost -> listOf("返回" to 0, "主页" to 16, "最近任务" to 1).forEach { (name, code) ->
                                    TextButton(onClick = { mouse.keys(0x01000000 + code) }) { Text(name) }
                                }
                                enabled && mode == TouchMode.Pad -> {
                                    ToolBtn(Icons.Outlined.Mouse, "左键") { mouse.click(1) }
                                    ToolBtn(Icons.Outlined.Mouse, "右键") { mouse.click(2) }
                                    ToolBtn(Icons.Outlined.PanTool, if (mouse.held) "松开" else "拖拽", mouse.held) { mouse.toggleDrag() }
                                    ToolBtn(Icons.Outlined.TouchApp, "双击") { repeat(2) { mouse.click(1) } }
                                }
                                enabled -> {
                                    ToolBtn(Icons.Outlined.KeyboardArrowUp, "上滚") { mouse.wheel(3) }
                                    ToolBtn(Icons.Outlined.KeyboardArrowDown, "下滚") { mouse.wheel(-3) }
                                }
                            }
                        }
                        if (remote.permInput) ToolBtn(Icons.Outlined.Keyboard,
                            if (typing) "关闭" else "键盘", typing) {
                            if (enabled) { mouse.release(); typing = !typing }
                        }
                        ToolBtn(Icons.Outlined.KeyboardArrowDown, "隐藏") { expanded = false; typing = false }
                    }
                }
                }
                }
            }
            // ---- 被控:状态 + 权限 + 共享/断开 ----
            remote?.state == "active" && !isController -> {
                Card(modifier = Modifier.fillMaxWidth().weight(1f, fill = false)) {
                    Column(
                        Modifier.verticalScroll(rememberScrollState()).padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text("共享此设备", style = MaterialTheme.typography.titleMedium)
                        val extras = listOfNotNull(
                            "剪贴板".takeIf { remote.permClipboard }, "文件".takeIf { remote.permFile })
                        if (extras.isNotEmpty()) Text("已允许传入" + extras.joinToString("、"))
                        val captureError = ScreenCaptureService.lastError
                        Text(
                            when {
                                ScreenCaptureService.isCapturing -> "正在共享屏幕，可随时断开"
                                captureError != null -> captureError
                                else -> "点击开始共享，在系统弹窗中确认后对方才能看到你的屏幕。"
                            },
                            style = MaterialTheme.typography.bodySmall,
                            color = if (ScreenCaptureService.isCapturing) {
                                MaterialTheme.colorScheme.primary
                            } else {
                                MaterialTheme.colorScheme.onSurfaceVariant
                            },
                        )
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
                                        pendingCapture = peerId to remote.sessionId
                                        captureLauncher.launch(
                                            manager.createScreenCaptureIntent(),
                                        )
                                    }
                                }) { Text("开始共享屏幕") }
                            }

                        }
                    }
                }
            }
            remote?.state == "requesting" -> {
                Box(Modifier.fillMaxWidth().weight(1f), contentAlignment = Alignment.Center) {
                    Text("正在等待连接授权，可先收起窗口")
                }
            }
            else -> {
                OutlinedButton(onClick = onClose) { Text("关闭") }
            }
        }
    }
}

/**
 * 远控画面画布:只显示 WebRTC 画面(H264 硬解 Surface /
 * I420 Bitmap),无 JPEG 拉帧/回退;触控坐标按画面实际
 * 显示矩形(letterbox)归一化后 remote.sendInput。
 * 点按=左键按下/抬起,长按=右键,拖动=按下+移动+抬起。
 * WebRTC 失败时占位与下方状态如实显示原因,不显示假画面。
 */
@Composable
private fun RemoteCanvas(
    peerId: String,
    repository: EngineRepository,
    inputEnabled: Boolean,
    mode: TouchMode,
    androidHost: Boolean,
    mouse: RemoteMouse,
    speed: Float,
    zoom: Float,
    onZoom: (Float) -> Unit,
    modifier: Modifier = Modifier,
    cursorDp: Float = 14f,
) {
    var boxSize by remember { mutableStateOf(IntSize.Zero) }
    val webrtcBitmap by repository.webrtc.remoteBitmap.collectAsState()
    val webrtcSize by repository.webrtc.remoteVideoSize.collectAsState()
    val webrtcStatus by repository.webrtc.remoteStatus.collectAsState()

    val width = webrtcBitmap?.width ?: webrtcSize?.first ?: 0
    val height = webrtcBitmap?.height ?: webrtcSize?.second ?: 0
    val fit = remember(boxSize, width, height) {
        RemoteBounds.fit(boxSize.width, boxSize.height, width, height)
    }
    var pan by remember(fit) { mutableStateOf(Offset.Zero) }
    val currentZoom by rememberUpdatedState(zoom)
    val changeZoom by rememberUpdatedState(onZoom)
    LaunchedEffect(zoom, fit) {
        if (zoom == 1f) pan = Offset.Zero
    }
    val bounds = fit?.transformed(zoom, pan.x, pan.y)
    var cursor by mouse.position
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
                .clipToBounds()
                .onSizeChanged { boxSize = it }
                // 每帧 bitmap 都会替换。只在尺寸或授权改变时重建手势监听。
                .pointerInput(peerId, inputEnabled, mode, fit, speed) {
                    val base = fit ?: return@pointerInput
                    if (mode == TouchMode.Zoom || !inputEnabled) { // Inspection never emits remote input.
                        detectTransformGestures { center, movement, scale, _ ->
                            val before = currentZoom
                            val after = (before * scale).coerceIn(1f, 5f)
                            val mid = Offset(boxSize.width / 2f, boxSize.height / 2f)
                            val visible = base.transformed(before, pan.x, pan.y)
                            val origin = Offset(visible.left + visible.width / 2, visible.top + visible.height / 2)
                            val desired = center + movement + (origin - center) * (after / before) - mid
                            val bounded = base.transformed(after, desired.x, desired.y)
                            pan = Offset(bounded.left + bounded.width / 2, bounded.top + bounded.height / 2) - mid
                            if (after != before) changeZoom(after)
                        }
                        return@pointerInput
                    }
                    awaitEachGesture {
                        val down = awaitFirstDown()
                        val video = base.transformed(currentZoom, pan.x, pan.y)
                        down.consume()
                        if (mode != TouchMode.Direct) {
                            val wheel = WheelSteps(22.dp.toPx())
                            var moved = false
                            var twoFinger = false
                            while (true) {
                                val event = awaitPointerEvent()
                                val c = event.changes.firstOrNull { it.id == down.id } ?: break
                                if (c.isConsumed) break
                                if (event.changes.count { it.pressed } >= 2) twoFinger = true
                                val delta = c.position - c.previousPosition
                                event.changes.forEach { it.consume() }
                                if ((c.position - down.position).getDistance() > viewConfiguration.touchSlop) moved = true
                                if (moved && (twoFinger || mode == TouchMode.Scroll)) {
                                    val steps = wheel.consume(delta.y)
                                    if (steps != 0) mouse.wheel(steps)
                                } else if (moved) {
                                    cursor = video.move(cursor, delta.x * speed, delta.y * speed)
                                    send("pointerMove", cursor.first, cursor.second, if (mouse.held) 1 else 0)
                                }
                                if (!c.pressed) {
                                    if (!moved && mode == TouchMode.Pad && !mouse.held)
                                        mouse.click(if (twoFinger || c.uptimeMillis - down.uptimeMillis >=
                                            viewConfiguration.longPressTimeoutMillis) 2 else 1)
                                    break
                                }
                            }
                            return@awaitEachGesture
                        }
                        val start = video.point(down.position.x, down.position.y) ?: return@awaitEachGesture
                        var last = start
                        var dragging = false
                        try {
                            while (true) {
                                val change = awaitPointerEvent().changes
                                    .firstOrNull { it.id == down.id } ?: break
                                if (change.isConsumed) break
                                val point = video.point(change.position.x, change.position.y)
                                change.consume()
                                if (!change.pressed) {
                                    if (!dragging && point != null) {
                                        cursor = start
                                        val button = if (!androidHost && change.uptimeMillis - down.uptimeMillis >=
                                            viewConfiguration.longPressTimeoutMillis) 2 else 1
                                        send("pointerDown", start.first, start.second, button)
                                        send("pointerUp", start.first, start.second, button)
                                    }
                                    if (point != null) last = point
                                    break
                                }
                                if (point == null) continue
                                if (!dragging && (change.position - down.position).getDistance() >
                                    viewConfiguration.touchSlop) {
                                    dragging = true
                                    send("pointerDown", start.first, start.second)
                                }
                                if (dragging) {
                                    last = point
                                    cursor = point
                                    send("pointerMove", last.first, last.second)
                                }
                            }
                        } finally {
                            if (dragging) send("pointerUp", last.first, last.second)
                        }
                    }
                },
            contentAlignment = Alignment.Center,
        ) {
            // H264 硬解渲染面在最底;I420 Bitmap 次之。
            // 无 JPEG 帧:WebRTC 无画面时只显示状态诊断。
            val transform = Modifier.graphicsLayer {
                scaleX = zoom; scaleY = zoom
                translationX = pan.x; translationY = pan.y
            }
            WebRtcSurface(
                videoSize = webrtcSize,
                attach = { repository.webrtc.attachRemoteSurface(it) },
                detach = { repository.webrtc.detachRemoteSurface(it) },
                modifier = if (width > 0 && height > 0) Modifier.aspectRatio(width.toFloat() / height).then(transform) else Modifier.fillMaxSize(),
            )
            val current = webrtcBitmap
            if (current != null) {
                Image(
                    bitmap = current.asImageBitmap(),
                    contentDescription = "对方屏幕画面",
                    modifier = Modifier.fillMaxSize().then(transform),
                    contentScale = ContentScale.Fit,
                )
            } else if (webrtcSize == null) {
                Text(
                    webrtcStatus.ifEmpty { "等待 WebRTC 第一帧画面…" },
                    style = MaterialTheme.typography.bodySmall,
                    color = Color.White,
                    modifier = Modifier.padding(16.dp),
                )
            }
            if (mode == TouchMode.Pad && inputEnabled && bounds != null) {
                Canvas(Modifier.fillMaxSize()) {
                    val center = Offset(bounds.left + cursor.first * bounds.width,
                        bounds.top + cursor.second * bounds.height)
                    // 小箭头指针:尖端即真实落点,不用大圆点遮画面。
                    val s = cursorDp.dp.toPx()
                    val arrow = androidx.compose.ui.graphics.Path().apply {
                        moveTo(center.x, center.y)
                        lineTo(center.x, center.y + s)
                        lineTo(center.x + s * 0.32f, center.y + s * 0.72f)
                        lineTo(center.x + s * 0.52f, center.y + s * 1.05f)
                        lineTo(center.x + s * 0.72f, center.y + s * 0.92f)
                        lineTo(center.x + s * 0.52f, center.y + s * 0.62f)
                        lineTo(center.x + s * 0.85f, center.y + s * 0.62f)
                        close()
                    }
                    drawPath(arrow, if (mouse.held) Color(0xffff8426) else Color.White)
                    drawPath(arrow, Color.Black, style = androidx.compose.ui.graphics.drawscope.Stroke(1.dp.toPx()))
                }
            }
        }
    }
}

private enum class TouchMode(val title: String, val hint: String, val icon: ImageVector) {
    Direct("触控", "触控 · 直接点击或拖动", Icons.Outlined.TouchApp),
    Pad("指针", "指针 · 滑动移动，双指滚动或右键", Icons.Outlined.Mouse),
    Scroll("滚动", "滚动 · 上下滑动页面", Icons.Outlined.SwipeVertical),
    Zoom("画面", "画面 · 双指缩放，拖动平移", Icons.Outlined.CropFree),
}

/** 悬浮工具栏图标按钮:图标+小字,选中蓝底。 */
@Composable
private fun ToolBtn(icon: ImageVector, label: String, active: Boolean = false, onClick: () -> Unit) {
    Column(
        horizontalAlignment = Alignment.CenterHorizontally,
        modifier = Modifier.clickable(onClick = onClick)
            .background(if (active) Color(0xFF2F6FED) else Color.Transparent,
                RoundedCornerShape(12.dp))
            .padding(horizontal = 10.dp, vertical = 6.dp),
    ) {
        androidx.compose.material3.Icon(icon, contentDescription = label,
            tint = Color.White, modifier = Modifier.size(22.dp))
        Text(label, color = Color.White,
            style = MaterialTheme.typography.labelSmall)
    }
}

private class RemoteMouse(val send: (JSONObject) -> Unit) {
    val position = mutableStateOf(0.5f to 0.5f)
    var held by mutableStateOf(false)
        private set
    private fun event(kind: String) = JSONObject().put("kind", kind)
        .put("x", position.value.first.toDouble()).put("y", position.value.second.toDouble())
    fun release() {
        if (held) send(event("pointerUp").put("button", 1))
        held = false
    }
    fun toggleDrag() {
        if (held) release() else {
            send(event("pointerDown").put("button", 1))
            held = true
        }
    }
    fun click(button: Int) {
        release()
        send(event("pointerDown").put("button", button))
        send(event("pointerUp").put("button", button))
    }
    fun wheel(steps: Int) = send(event("wheel").put("deltaYMilli", steps * 1000))
    fun keys(vararg codes: Int) {
        codes.forEach { send(JSONObject().put("kind", "keyDown").put("key", it)) }
        codes.reversed().forEach { send(JSONObject().put("kind", "keyUp").put("key", it)) }
    }
}

@Composable
private fun RemoteKeyboard(androidHost: Boolean, mac: Boolean, compact: Boolean, close: () -> Unit, send: (JSONObject) -> Unit) {
    var draft by remember { mutableStateOf("") }
    val keyboard = RemoteMouse(send)
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(value = draft, onValueChange = { draft = it }, modifier = Modifier.weight(1f),
            placeholder = { Text("发送到远端输入框") }, singleLine = true)
        if (compact) TextButton(onClick = close) { Text("收起") }
        TextButton(enabled = draft.isNotEmpty(), onClick = {
            send(JSONObject().put("kind", "textInput").put("text", draft))
            close()
        }) { Text("发送") }
    }
    if (!androidHost && !compact) Row(Modifier.horizontalScroll(rememberScrollState())) {
        val primary = if (mac) 0x01000022 else 0x01000021
        listOf("复制" to 67, "粘贴" to 86, "全选" to 65, "撤销" to 90).forEach { (label, code) ->
            TextButton(onClick = { keyboard.keys(primary, code) }) { Text(label) }
        }
        TextButton(onClick = { keyboard.keys(if (mac) primary else 0x01000023, 0x01000001) }) { Text("切换窗口") }
        TextButton(onClick = { keyboard.keys(0x01000022) }) { Text("Win") }
        TextButton(onClick = { keyboard.keys(0x01000023, 0x01000001) }) { Text("Alt+Tab") }
        TextButton(onClick = { keyboard.keys(0x01000021, 0x01000020, 0x01000007) }) { Text("任务管理器") }
        listOf("回车" to 4, "退格" to 3, "Tab" to 1, "Esc" to 0, "←" to 18,
            "↑" to 19, "↓" to 21, "→" to 20).forEach { (label, key) ->
            TextButton(onClick = { keyboard.keys(0x01000000 + key) }) { Text(label) }
        }
    }
}
