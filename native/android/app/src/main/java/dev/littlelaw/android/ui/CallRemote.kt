package dev.littlelaw.android.ui

import android.app.Activity
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.net.Uri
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
import androidx.compose.material3.Switch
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
        if (call.video && call.state != "idle") {
            Card(modifier = Modifier.fillMaxWidth().height(220.dp)) {
                Box(
                    Modifier.fillMaxSize(),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        if (call.cameraOff) {
                            "摄像头已关闭"
                        } else {
                            "视频画面由媒体通道接入后显示"
                        },
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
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
 * 独立远控界面(主控/被控共用):
 * - 主控:画面拉帧显示,触控映射 remote.sendInput(点按=左键、
 *   长按=右键、拖动=移动+按下、双指滚动近似滚轮经拖动量),
 *   工具栏画质/帧率(mediaConfigure)、剪贴板、文件、断开,
 *   权限开关(本机侧门控,授权上限以会话权限为准)。
 * - 被控:共享状态、已授予权限、开始共享屏幕、一键断开。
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
    var permInput by remember(peerId, remote?.state) {
        mutableStateOf(
            if (remote?.state == "active") remote.permInput
            else repository.permInput,
        )
    }
    var permClipboard by remember(peerId, remote?.state) {
        mutableStateOf(
            if (remote?.state == "active") remote.permClipboard
            else repository.permClipboard,
        )
    }
    var permFile by remember(peerId, remote?.state) {
        mutableStateOf(
            if (remote?.state == "active") remote.permFile
            else repository.permFile,
        )
    }
    var quality by remember { mutableStateOf("均衡 1280×720") }
    var fps by remember { mutableStateOf(30) }
    var qualityMenu by remember { mutableStateOf(false) }
    var fpsMenu by remember { mutableStateOf(false) }

    val captureLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val data: Intent? = result.data
        if (result.resultCode == Activity.RESULT_OK && data != null) {
            ScreenCaptureService.start(
                context, result.resultCode, data, peerName,
            )
            onNotice("屏幕共享已启动,常驻通知中可一键断开")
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
        modifier = Modifier.fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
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
        Text(
            when (remote?.state) {
                "requesting" -> "等待 $peerName 授权…(对方会收到邀请弹窗)"
                "incoming" -> "$peerName 请求协助,待你授权(见弹窗/协助页)"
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

        if (remote?.state == "active" && isController &&
            peerId.isNotEmpty()
        ) {
            RemoteCanvas(
                peerId = peerId,
                repository = repository,
                fps = fps,
                inputEnabled = permInput && remote.permInput,
                inputDeniedReason = when {
                    !remote.permInput ->
                        "对方未授予操作权限,仅可查看"
                    !permInput -> "本机操作开关已关闭,仅可查看"
                    else -> ""
                },
            )
            // 工具栏:画质/帧率/剪贴板/文件/断开
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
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
                        listOf(15, 30, 60).forEach { value ->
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
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedButton(
                    enabled = permClipboard,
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
                ) { Text("同步剪贴板") }
                OutlinedButton(
                    enabled = permFile,
                    onClick = { filePicker.launch(arrayOf("*/*")) },
                ) { Text("发送文件") }
                Button(onClick = { repository.remoteEnd() }) {
                    Text("断开")
                }
            }
        } else if (remote?.state == "active" && !isController) {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        "$peerName 正在查看你的屏幕",
                        style = MaterialTheme.typography.titleMedium,
                    )
                    Text(
                        "已授予:查看" +
                            (if (remote.permInput) " · 操作" else "") +
                            (if (remote.permClipboard) " · 剪贴板" else "") +
                            (if (remote.permFile) " · 文件" else ""),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        OutlinedButton(onClick = {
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
                        Button(onClick = { repository.remoteEnd() }) {
                            Text("一键断开")
                        }
                    }
                }
            }
        } else if (remote?.state == "requesting" ||
            remote?.state == "incoming"
        ) {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                if (remote.state == "incoming" && peerId.isNotEmpty()) {
                    Button(onClick = {
                        repository.remoteRespond(
                            peerId, accept = true,
                            input = permInput,
                            clipboard = permClipboard,
                            file = permFile,
                        )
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

        Text(
            "权限开关",
            style = MaterialTheme.typography.titleSmall,
            fontWeight = FontWeight.SemiBold,
        )
        Text(
            if (remote?.state == "active") {
                "会话授权上限以对方/你接受时勾选为准;此处开关为本机侧" +
                    "即时门控,关闭后对应操作不再发出。"
            } else {
                "下次申请/接受协助时随 permissions 发出。"
            },
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        PermSwitchRow("操作", "鼠标/键盘/触控", permInput) {
            permInput = it
            repository.permInput = it
        }
        PermSwitchRow("剪贴板", "协助期间同步文本", permClipboard) {
            permClipboard = it
            repository.permClipboard = it
        }
        PermSwitchRow("文件", "向对方发送文件", permFile) {
            permFile = it
            repository.permFile = it
        }
    }
}

@Composable
private fun PermSwitchRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth().padding(vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.bodyLarge)
            Text(
                subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Switch(checked = checked, onCheckedChange = onCheckedChange)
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

    LaunchedEffect(peerId, fps) {
        while (true) {
            runCatching { repository.remoteFrameLatest(peerId) }
                .onSuccess { frame ->
                    if (frame != null && frame.atMs != frameAtMs) {
                        frameAtMs = frame.atMs
                        val bytes = android.util.Base64.decode(
                            frame.dataBase64, android.util.Base64.DEFAULT,
                        )
                        bitmap = decodeRemoteFrame(
                            bytes, frame.format, frame.width, frame.height,
                        )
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
        val bmp = bitmap ?: return null
        if (boxSize.width <= 0 || boxSize.height <= 0) return null
        val scale = minOf(
            boxSize.width.toFloat() / bmp.width,
            boxSize.height.toFloat() / bmp.height,
        )
        val dispW = bmp.width * scale
        val dispH = bmp.height * scale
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

    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Box(
            modifier = Modifier.fillMaxWidth().height(320.dp)
                .background(Color.Black, RoundedCornerShape(12.dp))
                .onSizeChanged { boxSize = it }
                .pointerInput(peerId, inputEnabled, bitmap) {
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
                .pointerInput(peerId, inputEnabled, bitmap) {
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
            val current = bitmap
            if (current != null) {
                Image(
                    bitmap = current.asImageBitmap(),
                    contentDescription = "对方屏幕画面",
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Fit,
                )
            } else {
                Text(
                    frameError ?: "等待对方第一帧画面…",
                    style = MaterialTheme.typography.bodySmall,
                    color = Color.White,
                    modifier = Modifier.padding(16.dp),
                )
            }
        }
        Text(
            listOf(frameInfo, frameError ?: "", inputDeniedReason)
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
