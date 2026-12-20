package dev.littlelaw.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.Devices
import androidx.compose.material.icons.outlined.FolderOpen
import androidx.compose.material.icons.outlined.Settings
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
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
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
import kotlinx.coroutines.launch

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
    ASSIST("协助", null, false),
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
        var showScanPair by remember { mutableStateOf(false) }
        var scanPairMyCode by remember { mutableStateOf(false) }
        val callAlert by repository.callAlert.collectAsState()
        val snackbar = remember { SnackbarHostState() }
        val scope = rememberCoroutineScope()
        val showNotice: (String) -> Unit = { text ->
            scope.launch { snackbar.showSnackbar(text) }
        }
        LaunchedEffect(notice) {
            val text = notice ?: return@LaunchedEffect
            snackbar.showSnackbar(text)
            repository.consumeNotice()
        }
        val ambience = LocalSkinAmbience.current
        val ready = state as? EngineState.Ready

        Scaffold(
            snackbarHost = { SnackbarHost(snackbar) },
            bottomBar = {
                NavigationBar {
                    Destination.entries.filter { it.inBottomBar }.forEach { dest ->
                        NavigationBarItem(
                            selected = destination == dest && openChat == null &&
                                openPeer == null,
                            onClick = {
                                destination = dest
                                openChat = null
                                openPeer = null
                                showScanPair = false
                            },
                            icon = {
                                dest.icon?.let { icon ->
                                    val badge = badgeCount(dest, ready)
                                    if (badge > 0) {
                                        BadgedBox(badge = {
                                            Badge { Text("$badge") }
                                        }) {
                                            Icon(icon, contentDescription = dest.label)
                                        }
                                    } else {
                                        Icon(icon, contentDescription = dest.label)
                                    }
                                }
                            },
                            label = { Text(dest.label) },
                        )
                    }
                }
            },
        ) { padding ->
            Box(
                modifier = Modifier.fillMaxSize()
                    .background(ambience.backgroundBrush)
                    .padding(padding),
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
                            onOpenAssist = {
                                assistTarget = null
                                destination = Destination.ASSIST
                            },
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
                            onBack = { destination = Destination.WORKBENCH },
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

        // 协助授权弹窗:remote.respond 接受/拒绝。
        remoteAlert?.let { incoming ->
            AlertDialog(
                onDismissRequest = { repository.dismissRemoteAlert() },
                title = { Text("协助请求") },
                text = {
                    Text(
                        buildString {
                            append(
                                "「${incoming.peerName}」请求" +
                                    if (repository.permInput) {
                                        "查看并操作你的屏幕。"
                                    } else {
                                        "查看你的屏幕。"
                                    },
                            )
                            if (incoming.safetyCode.isNotEmpty()) {
                                append("\n安全码 ${incoming.safetyCode},请与对方核对。")
                            }
                            if (incoming.reason.isNotEmpty()) {
                                append("\n对方说明:${incoming.reason}")
                            }
                            append("\n允许后你可随时在协助页断开。")
                        },
                    )
                },
                confirmButton = {
                    TextButton(onClick = {
                        repository.remoteRespond(incoming.peerId, accept = true)
                    }) { Text("允许") }
                },
                dismissButton = {
                    TextButton(onClick = {
                        repository.remoteRespond(incoming.peerId, accept = false)
                    }) { Text("拒绝") }
                },
            )
        }

        // 来电弹窗(callRequested 事件;接听/拒绝走 call.respond)。
        callAlert?.let { peerId ->
            val callerName = ready?.peerName(peerId) ?: peerId.take(8) + "…"
            AlertDialog(
                onDismissRequest = { repository.dismissCallAlert() },
                title = { Text("来电") },
                text = { Text("「$callerName」请求与你通话") },
                confirmButton = {
                    TextButton(onClick = {
                        repository.callRespond(peerId, accept = true)
                    }) { Text("接听") }
                },
                dismissButton = {
                    TextButton(onClick = {
                        repository.callRespond(peerId, accept = false)
                    }) { Text("拒绝") }
                },
            )
        }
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
