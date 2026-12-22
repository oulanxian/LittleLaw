package dev.littlelaw.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.selection.toggleable
import androidx.compose.ui.semantics.Role
import androidx.compose.material3.MaterialTheme
import kotlinx.coroutines.delay
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.Devices
import androidx.compose.material.icons.outlined.FolderOpen
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.SupportAgent
import androidx.compose.material.icons.outlined.SpaceDashboard
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.TextButton
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import dev.littlelaw.android.core.ConversationItem
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.core.EngineState
import dev.littlelaw.android.core.PeerInfo
import dev.littlelaw.android.ui.theme.LittleLawTheme
import dev.littlelaw.android.ui.theme.LocalSkinAmbience
import dev.littlelaw.android.ui.theme.Skin
import dev.littlelaw.android.ui.theme.liquidGlass

/**
 * 一级导航(方案 §3.1):底部 工作台/设备/消息/文件/设置;
 * 协助为一级入口但不占底栏,从工作台与设备页双入口进。
 * 图标线性、无背景、不跟皮肤变色;选中态只用中性色区分。
 * 聊天/设备详情为二级页(覆盖当前 tab,底栏保留)。
 * 配对请求弹窗、协助授权弹窗挂在根部,任何页面都能收到。
 */
enum class Destination(val label: String, val icon: ImageVector?, val inBottomBar: Boolean) {
    WORKBENCH("工作台", Icons.Outlined.SpaceDashboard, true),
    DEVICES("设备", Icons.Outlined.Devices, true),
    MESSAGES("消息", Icons.Outlined.ChatBubbleOutline, true),
    FILES("文件", Icons.Outlined.FolderOpen, true),
    ASSIST("协助", Icons.Outlined.SupportAgent, true),
    SETTINGS("设置", Icons.Outlined.Settings, true),
}

@Composable
fun LittleLawApp(repository: EngineRepository) {
    val context = androidx.compose.ui.platform.LocalContext.current
    // 皮肤选择持久化(SharedPreferences),重启不丢。
    var skinName by rememberSaveable {
        mutableStateOf(
            context.getSharedPreferences("littlelaw_ui", android.content.Context.MODE_PRIVATE)
                .getString("skin", Skin.ORIGINAL.name) ?: Skin.ORIGINAL.name,
        )
    }
    val skin = runCatching { Skin.valueOf(skinName) }.getOrDefault(Skin.ORIGINAL)

    LittleLawTheme(skin = skin) {
        val state by repository.state.collectAsState()
        val transportSettings by repository.transportSettings.collectAsState()
        val pairAlert by repository.pairAlert.collectAsState()
        val remoteAlert by repository.remoteAlert.collectAsState()
        val notice by repository.notice.collectAsState()
        var destination by rememberSaveable { mutableStateOf(Destination.WORKBENCH) }
        var openChat by remember { mutableStateOf<ConversationItem?>(null) }
        var openPeer by remember { mutableStateOf<PeerInfo?>(null) }
        var assistTarget by remember { mutableStateOf<PeerInfo?>(null) }
        var assistOrigin by rememberSaveable { mutableStateOf(Destination.WORKBENCH) }
        var showScanPair by remember { mutableStateOf(false) }
        var scanPairMyCode by remember { mutableStateOf(false) }
        val callAlert by repository.callAlert.collectAsState()
        val callState by repository.callState.collectAsState()
        var showCallScreen by remember { mutableStateOf(false) }
        var showRemoteScreen by remember { mutableStateOf(false) }
        // 通话进入呼叫/连接/进行中自动打开独立通话界面;
        // 来电未接时先弹窗,接听后状态变化再自动进。
        LaunchedEffect(callState.state, callState.peerId) {
            if (callState.state == "outgoing" ||
                callState.state == "connecting" ||
                callState.state == "active"
            ) {
                showCallScreen = true
            }
        }
        // 远控会话建立自动打开独立远控界面(主控看画面操作,
        // 被控看共享状态/断开),不再埋在协助页里。
        val remoteState = (state as? EngineState.Ready)?.remote
        LaunchedEffect(remoteState?.state, remoteState?.peerId) {
            showRemoteScreen = remoteState?.state == "active" ||
                remoteState?.state == "requesting"
        }
        val snackbar = remember { SnackbarHostState() }
        var feedback by remember { mutableStateOf<String?>(null) }
        val showNotice: (String) -> Unit = { feedback = it }
        LaunchedEffect(notice) {
            val text = notice ?: return@LaunchedEffect
            repository.consumeNotice(text)
            feedback = text
        }
        // 新提示替换旧提示。全屏远控弹层使用同一个 host，避免消息被挡在背后。
        LaunchedEffect(feedback) {
            val text = feedback ?: return@LaunchedEffect
            snackbar.showSnackbar(text, withDismissAction = true)
            if (feedback == text) feedback = null
        }
        val ambience = LocalSkinAmbience.current
        val ready = state as? EngineState.Ready

        // 背景晕染铺满全屏(含浮动底栏下方),Scaffold 透明,
        // 底栏做 iOS 式浮动玻璃胶囊:选中指示只用中性半透明,
        // 图标线性无背景、不染皮肤(定版审美)。
        Box(
            modifier = Modifier.fillMaxSize()
                .background(ambience.backgroundBrush),
        ) {
        Scaffold(
            containerColor = androidx.compose.ui.graphics.Color.Transparent,
            snackbarHost = { if (!showRemoteScreen) SnackbarHost(snackbar) },
            bottomBar = {
                Column {
                    if (!showRemoteScreen && ready != null && remoteState != null &&
                        remoteState.state in listOf("active", "requesting")) {
                        Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp),
                            verticalAlignment = Alignment.CenterVertically) {
                            TextButton(onClick = { showRemoteScreen = true }, modifier = Modifier.weight(1f)) {
                                Text("返回协助 · " + ready.peerName(remoteState.peerId), maxLines = 1)
                            }
                            TextButton(onClick = { repository.remoteEnd() }) {
                                Text(if (remoteState.state == "active") "断开" else "取消申请",
                                    color = MaterialTheme.colorScheme.error)
                            }
                        }
                    }
                Box(
                    modifier = Modifier.fillMaxWidth()
                        .padding(horizontal = 16.dp, vertical = 10.dp)
                        .liquidGlass(
                            ambience,
                            androidx.compose.foundation.shape
                                .RoundedCornerShape(28.dp),
                        ),
                ) {
                    NavigationBar(
                        containerColor =
                            androidx.compose.ui.graphics.Color.Transparent,
                        tonalElevation = 0.dp,
                    ) {
                        Destination.entries.filter { it.inBottomBar }
                            .forEach { dest ->
                                NavigationBarItem(
                                    selected = destination == dest &&
                                        openChat == null && openPeer == null,
                                    onClick = {
                                        destination = dest
                                        openChat = null
                                        openPeer = null
                                        showScanPair = false
                                    },
                                    colors = androidx.compose.material3
                                        .NavigationBarItemDefaults.colors(
                                            indicatorColor = androidx.compose
                                                .material3.MaterialTheme
                                                .colorScheme.onSurface
                                                .copy(alpha = 0.08f),
                                        ),
                                    icon = {
                                        dest.icon?.let { icon ->
                                            val badge = badgeCount(dest, ready)
                                            if (badge > 0) {
                                                BadgedBox(badge = {
                                                    Badge { Text("$badge") }
                                                }) {
                                                    Icon(
                                                        icon,
                                                        contentDescription =
                                                            dest.label,
                                                    )
                                                }
                                            } else {
                                                Icon(
                                                    icon,
                                                    contentDescription =
                                                        dest.label,
                                                )
                                            }
                                        }
                                    },
                                    label = { Text(dest.label) },
                                )
                            }
                    }
                }
                }
            },
        ) { padding ->
            Box(
                modifier = Modifier.fillMaxSize().padding(padding),
            ) {
                val chat = openChat
                val peer = openPeer
                when {
                    showScanPair -> ScanPairScreen(
                        repository = repository,
                        initialMyCode = scanPairMyCode,
                        onBack = { showScanPair = false },
                        onNotice = showNotice,
                    )
                    chat != null -> ChatScreen(
                        conversation = chat,
                        state = state,
                        repository = repository,
                        onBack = { openChat = null },
                        onNotice = showNotice,
                    )
                    peer != null -> DeviceDetailScreen(
                        peer = peer,
                        state = state,
                        repository = repository,
                        onBack = { openPeer = null },
                        onOpenChat = { item ->
                            openPeer = null
                            openChat = item
                        },
                        onOpenAssist = { target ->
                            openPeer = null
                            assistOrigin = destination
                            assistTarget = target
                            destination = Destination.ASSIST
                        },
                    )
                    else -> when (destination) {
                        Destination.WORKBENCH -> WorkbenchScreen(
                            state = state,
                            transportSettings = transportSettings,
                            repository = repository,
                            onOpenAssist = {
                                assistOrigin = destination
                                assistTarget = null
                                destination = Destination.ASSIST
                            },
                            onOpenDevices = { destination = Destination.DEVICES },
                            onOpenFiles = { destination = Destination.FILES },
                            onOpenChat = { openChat = it },
                            onOpenDevice = { openPeer = it },
                            onScanPair = { myCode ->
                                scanPairMyCode = myCode
                                showScanPair = true
                            },
                        )
                        Destination.DEVICES -> DevicesScreen(
                            state = state,
                            repository = repository,
                            onOpenDevice = { openPeer = it },
                            onScanPair = { myCode ->
                                scanPairMyCode = myCode
                                showScanPair = true
                            },
                        )
                        Destination.MESSAGES -> MessagesScreen(
                            state = state,
                            repository = repository,
                            onOpenChat = { openChat = it },
                            onNotice = showNotice,
                        )
                        Destination.FILES -> FilesScreen(
                            state = state,
                            repository = repository,
                            onNotice = showNotice,
                        )
                        Destination.ASSIST -> AssistScreen(
                            state = state,
                            repository = repository,
                            targetPeer = assistTarget,
                            onBack = {
                                openPeer = ready?.peers?.firstOrNull { it.deviceId == assistTarget?.deviceId }
                                destination = assistOrigin
                            },
                            onPair = { scanPairMyCode = false; showScanPair = true },
                        )
                        Destination.SETTINGS -> SettingsScreen(
                            state = state,
                            repository = repository,
                            skin = skin,
                            onSkinChange = {
                                skinName = it.name
                                context.getSharedPreferences(
                                    "littlelaw_ui",
                                    android.content.Context.MODE_PRIVATE,
                                ).edit().putString("skin", it.name).apply()
                            },
                            onNotice = showNotice,
                        )
                    }
                }
            }
        }
        }

        // 配对请求弹窗:安全码核对后确认/拒绝(pairing.respond)。
        pairAlert?.let { request ->
            AlertDialog(
                onDismissRequest = { repository.dismissPairAlert() },
                title = { Text("配对请求") },
                text = {
                    Text(
                        "「${request.displayName}」请求与你配对。\n" +
                            "安全码 ${formatPinForDialog(request.pin)}," +
                            "请与对方核对一致后再确认。",
                    )
                },
                confirmButton = {
                    TextButton(onClick = {
                        repository.respondPair(request, accept = true)
                    }) { Text("确认配对") }
                },
                dismissButton = {
                    TextButton(onClick = {
                        repository.respondPair(request, accept = false)
                    }) { Text("拒绝") }
                },
            )
        }

        // 被控邀请弹窗:权限勾选(不超过对方申请范围)后
        // remote.respond;不可点外部误关,只能接受/拒绝,
        // 避免邀请无声消失对方一直等。
        remoteAlert?.let { incoming ->
            var grantInput by remember(incoming.requestKey) {
                mutableStateOf(incoming.requestedInput && repository.permInput)
            }
            var grantClipboard by remember(incoming.requestKey) {
                mutableStateOf(incoming.requestedClipboard && repository.permClipboard)
            }
            var grantFile by remember(incoming.requestKey) {
                mutableStateOf(incoming.requestedFile && repository.permFile)
            }
            var now by remember(incoming.requestKey) { mutableStateOf(System.currentTimeMillis()) }
            LaunchedEffect(incoming.requestKey) {
                while (now < incoming.deadlineMs) {
                    delay(500)
                    now = System.currentTimeMillis()
                }
            }
            val left = ((incoming.deadlineMs - now + 999) / 1000).coerceAtLeast(0L)
            val inviter = ready?.peers
                ?.firstOrNull { it.deviceId == incoming.peerId }
            AlertDialog(
                onDismissRequest = { /* 必须接受或拒绝 */ },
                title = { Text("共享你的屏幕？") },
                text = {
                    Column(
                        modifier = Modifier.verticalScroll(rememberScrollState()),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(incoming.peerName, style = MaterialTheme.typography.titleMedium)
                        RouteBadge(inviter)
                        if (incoming.safetyCode.isNotEmpty()) {
                            Text("核对安全码  " + incoming.safetyCode,
                                style = MaterialTheme.typography.titleLarge)
                        }
                        Text("本次允许对方 · " + left + " 秒后过期")
                        if (incoming.reason.isNotBlank()) {
                            Text(incoming.reason.take(120), maxLines = 3)
                        }
                        PermCheckRow(
                            "查看屏幕", checked = true, enabled = false,
                        ) {}
                        PermCheckRow(
                            "操作(鼠标/键盘/触控)",
                            checked = grantInput,
                            enabled = !incoming.requestedKnown ||
                                incoming.requestedInput,
                        ) { grantInput = it }
                        PermCheckRow(
                            "同步剪贴板",
                            checked = grantClipboard,
                            enabled = !incoming.requestedKnown ||
                                incoming.requestedClipboard,
                        ) { grantClipboard = it }
                        PermCheckRow(
                            "传输文件",
                            checked = grantFile,
                            enabled = !incoming.requestedKnown ||
                                incoming.requestedFile,
                        ) { grantFile = it }
                        if (incoming.requestedKnown && (grantInput != incoming.requestedInput ||
                                grantClipboard != incoming.requestedClipboard || grantFile != incoming.requestedFile)) {
                            val requested = listOfNotNull(
                                "屏幕", "操作".takeIf { incoming.requestedInput },
                                "剪贴板".takeIf { incoming.requestedClipboard },
                                "文件".takeIf { incoming.requestedFile },
                            ).joinToString("、")
                            TextButton(enabled = left > 0, onClick = {
                                repository.remoteRespond(incoming.peerId, accept = true,
                                    requestKey = incoming.requestKey, input = incoming.requestedInput,
                                    clipboard = incoming.requestedClipboard, file = incoming.requestedFile)
                            }) { Text("按申请允许 · " + requested) }
                        }
                        Text("共享前还需系统确认。可在通知栏随时停止。")
                    }
                },
                confirmButton = {
                    Button(enabled = left > 0, onClick = {
                        repository.remoteRespond(
                            incoming.peerId, accept = true, requestKey = incoming.requestKey,
                            input = grantInput,
                            clipboard = grantClipboard,
                            file = grantFile,
                        )
                    }) { Text(if (grantInput) "允许操作" else "共享屏幕") }
                },
                dismissButton = {
                    OutlinedButton(onClick = {
                        repository.remoteRespond(
                            incoming.peerId, accept = false, requestKey = incoming.requestKey,
                        )
                    }) { Text("拒绝") }
                },
            )
        }

        // 来电弹窗:语音/视频 + 连接模式,接听/拒绝;
        // 不可点外部误关(此前误关后对方一直响铃无提示)。
        callAlert?.let { peerId ->
            val caller = ready?.peers
                ?.firstOrNull { it.deviceId == peerId }
            val callerName = caller?.displayName
                ?: ready?.peerName(peerId) ?: peerId.take(8) + "…"
            AlertDialog(
                onDismissRequest = { /* 必须接听或拒绝 */ },
                title = {
                    Text(
                        if (callState.video) "视频来电" else "语音来电",
                    )
                },
                text = {
                    Column(
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("「$callerName」请求与你通话")
                        RouteBadge(caller)
                    }
                },
                confirmButton = {
                    Button(onClick = {
                        repository.callRespond(peerId, accept = true)
                    }) { Text("接听") }
                },
                dismissButton = {
                    OutlinedButton(onClick = {
                        repository.callRespond(peerId, accept = false)
                    }) { Text("拒绝") }
                },
            )
        }

        // 独立通话界面(呼叫/连接/进行中自动打开)。
        if (showCallScreen && callState.state != "idle" &&
            callState.state != "incoming"
        ) {
            androidx.compose.ui.window.Dialog(
                onDismissRequest = { showCallScreen = false },
                properties =
                    androidx.compose.ui.window.DialogProperties(
                        usePlatformDefaultWidth = false,
                    ),
            ) {
                Box(
                    Modifier.fillMaxSize().background(
                        androidx.compose.material3.MaterialTheme
                            .colorScheme.background,
                    ),
                ) {
                    CallScreen(
                        peer = ready?.peers?.firstOrNull {
                            it.deviceId == callState.peerId
                        },
                        ready = ready,
                        repository = repository,
                        onClose = { showCallScreen = false },
                    )
                }
            }
        }

        // 独立远控界面(会话 active 自动打开,协助页也可进入)。
        if (showRemoteScreen) {
            androidx.compose.ui.window.Dialog(
                onDismissRequest = { showRemoteScreen = false },
                properties =
                    androidx.compose.ui.window.DialogProperties(
                        usePlatformDefaultWidth = false,
                    ),
            ) {
                Column(
                    Modifier.fillMaxSize().background(
                        androidx.compose.material3.MaterialTheme
                            .colorScheme.background,
                    ),
                ) {
                    SnackbarHost(snackbar)
                    Box(Modifier.weight(1f)) {
                        RemoteScreen(
                            ready = ready,
                            repository = repository,
                            onClose = { showRemoteScreen = false },
                            onNotice = showNotice,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun PermCheckRow(
    label: String,
    checked: Boolean,
    enabled: Boolean,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth().toggleable(
            value = checked, enabled = enabled, role = Role.Checkbox,
            onValueChange = onCheckedChange,
        ),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Checkbox(
            checked = checked,
            onCheckedChange = null,
            enabled = enabled,
        )
        Text(
            label + if (!enabled && !checked) "(对方未申请)" else "",
            modifier = Modifier.padding(start = 4.dp),
        )
    }
}

private fun badgeCount(dest: Destination, ready: EngineState.Ready?): Int {
    if (ready == null) return 0
    return when (dest) {
        Destination.MESSAGES -> ready.totalUnread
        Destination.WORKBENCH, Destination.DEVICES ->
            ready.pendingPairRequests.size + ready.unpairedDiscovered.size
        else -> 0
    }
}

private fun formatPinForDialog(pin: String): String =
    if (pin.length == 6) pin.take(3) + " " + pin.takeLast(3) else pin.ifEmpty { "—" }
