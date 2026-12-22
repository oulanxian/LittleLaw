package dev.littlelaw.android.ui

import dev.littlelaw.android.BuildConfig

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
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
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.AttachFile
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material.icons.outlined.Refresh
import androidx.compose.material.icons.outlined.SupportAgent
import androidx.compose.material.icons.outlined.UploadFile
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.outlined.Devices
import androidx.compose.material.icons.outlined.FolderOpen
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.SupportAgent
import androidx.compose.material.icons.outlined.SpaceDashboard
import androidx.compose.material.icons.outlined.Call
import androidx.compose.material.icons.outlined.Videocam
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.Lock
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.Link
import androidx.compose.material.icons.outlined.Smartphone
import androidx.compose.material.icons.outlined.Computer
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.outlined.Fingerprint
import androidx.compose.material.icons.outlined.Pin
import androidx.compose.material.icons.outlined.PersonAdd
import androidx.compose.material.icons.outlined.MarkChatUnread
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.Wifi
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.GroupAdd
import androidx.compose.material.icons.outlined.Send
import androidx.compose.material.icons.outlined.ArrowBack
import androidx.compose.material.icons.outlined.Check
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.QrCode2
import androidx.compose.material.icons.outlined.CloudUpload
import androidx.compose.material.icons.outlined.Backup
import androidx.compose.material.icons.outlined.Notifications
import androidx.compose.material.icons.outlined.Palette
import androidx.compose.material.icons.outlined.Api
import androidx.compose.material.icons.outlined.HelpOutline
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.Movie
import androidx.compose.material.icons.outlined.AudioFile
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.Lan
import androidx.compose.material.icons.outlined.VpnKey
import androidx.compose.material.icons.outlined.Monitor
import androidx.compose.material.icons.outlined.Keyboard
import androidx.compose.material.icons.outlined.Mouse
import androidx.compose.material.icons.outlined.ScreenShare
import androidx.compose.material.icons.outlined.History
import androidx.compose.material.icons.outlined.Star
import androidx.compose.material.icons.outlined.Download
import androidx.compose.material.icons.outlined.Upload
import androidx.compose.material.icons.outlined.Share
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.ChevronRight
import androidx.compose.material.icons.outlined.SignalCellularAlt
import androidx.compose.material.icons.outlined.Hub
import androidx.compose.material.icons.outlined.PhoneAndroid
import androidx.compose.material.icons.outlined.Laptop
import androidx.compose.material.icons.outlined.Tablet
import androidx.compose.material.icons.outlined.Watch
import androidx.compose.material.icons.outlined.Tv
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.runtime.saveable.rememberSaveable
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
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.littlelaw.android.core.ChatMessage
import dev.littlelaw.android.core.ConversationItem
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.core.EngineState
import dev.littlelaw.android.core.PeerInfo
import dev.littlelaw.android.core.supportsViewOnly
import dev.littlelaw.android.core.TransportSettings
import dev.littlelaw.android.remote.RemoteAccessibilityService
import dev.littlelaw.android.remote.RemoteSessionController
import dev.littlelaw.android.remote.ScreenCaptureService
import dev.littlelaw.android.ui.theme.LocalSkinAmbience
import dev.littlelaw.android.ui.theme.liquidGlass
import dev.littlelaw.android.ui.theme.Skin
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Date
import java.util.Locale

/**
 * 六个一级页面(方案 §3.1 原创 IA):工作台/设备/消息/文件/协助/设置。
 * 真数据批:全部从 EngineRepository 快照渲染(与 Qt 壳同口径),
 * 空库真实空状态,演示数据不默认出现;发送/配对/附件/协助走
 * facade 真动作,失败原因经 Snackbar 如实回报。
 */

@Composable
fun EmptyState(text: String, actionLabel: String? = null, onAction: (() -> Unit)? = null) {
    Column(
        modifier = Modifier.fillMaxWidth().padding(vertical = 20.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        IconTile(Icons.Outlined.Info, size = 48, seed = text)
        Text(text, style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
        if (actionLabel != null && onAction != null) {
            OutlinedButton(onClick = onAction) { Text(actionLabel) }
        }
    }
}

@Composable
private fun SectionTitle(text: String) {
    Row(
        modifier = Modifier.padding(top = 24.dp, bottom = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.size(width = 4.dp, height = 16.dp)
            .background(MaterialTheme.colorScheme.primary, RoundedCornerShape(2.dp)))
        Spacer(Modifier.width(8.dp))
        Text(text, style = MaterialTheme.typography.titleSmall,
            fontWeight = FontWeight.SemiBold)
    }
}

@Composable
private fun PageColumn(content: @Composable () -> Unit) {
    Column(
        modifier = Modifier.fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 16.dp),
    ) { content() }
}

private fun shortId(id: String): String =
    if (id.length <= 12) id else id.take(6) + "…" + id.takeLast(4)

private fun shortFingerprint(fingerprint: String): String =
    if (fingerprint.length <= 12) {
        fingerprint.ifEmpty { "—" }
    } else {
        fingerprint.take(6) + "…" + fingerprint.takeLast(4)
    }

private fun formatPin(pin: String): String =
    if (pin.length == 6) pin.take(3) + " " + pin.takeLast(3) else pin.ifEmpty { "—" }

private fun formatTimeMs(ms: Long): String {
    if (ms <= 0) return ""
    val date = Date(ms)
    val now = Calendar.getInstance()
    val cal = Calendar.getInstance().apply { time = date }
    val pattern = when {
        cal.get(Calendar.YEAR) == now.get(Calendar.YEAR) &&
            cal.get(Calendar.DAY_OF_YEAR) == now.get(Calendar.DAY_OF_YEAR) -> "HH:mm"
        cal.get(Calendar.YEAR) == now.get(Calendar.YEAR) -> "M月d日"
        else -> "yyyy-MM-dd"
    }
    return SimpleDateFormat(pattern, Locale.CHINA).format(date)
}

private fun formatRelativeMs(ms: Long): String {
    if (ms <= 0) return "从未"
    val diffMin = (System.currentTimeMillis() - ms) / 60000
    return when {
        diffMin < 1 -> "刚刚"
        diffMin < 60 -> "$diffMin 分钟前"
        diffMin < 60 * 24 -> "${diffMin / 60} 小时前"
        else -> formatTimeMs(ms)
    }
}

private fun formatSize(bytes: Long): String = when {
    bytes < 0 -> "未知大小"
    bytes < 1024 -> "$bytes B"
    bytes < 1024 * 1024 -> String.format(Locale.US, "%.1f KB", bytes / 1024.0)
    bytes < 1024L * 1024 * 1024 ->
        String.format(Locale.US, "%.1f MB", bytes / 1048576.0)
    else -> String.format(Locale.US, "%.2f GB", bytes / 1073741824.0)
}

/** 在线/中继状态一句话(工作台与设置页共用口径)。 */
private fun transportStatusText(
    settings: TransportSettings,
    state: EngineState.Ready,
): String {
    if (!settings.enabled) return "传输已关闭"
    if (!state.transport.running) return "传输未运行"
    val relay = if (settings.normalizedRendezvousUrl.isEmpty()) {
        "未配置中转"
    } else if (state.transport.rendezvousConnected) {
        "中继已连接"
    } else {
        "中继未连接"
    }
    val online = state.peers.count { it.online }
    return "${state.peers.size} 台已配对 · $online 台在线 · $relay"
}

// ---------------------------------------------------------------- 工作台

@Composable
fun WorkbenchScreen(
    state: EngineState,
    transportSettings: TransportSettings,
    repository: EngineRepository,
    onOpenAssist: () -> Unit,
    onOpenDevices: () -> Unit,
    onOpenFiles: () -> Unit,
    onOpenChat: (ConversationItem) -> Unit,
    onOpenDevice: (PeerInfo) -> Unit,
    onScanPair: (Boolean) -> Unit,
) {
    val ambience = LocalSkinAmbience.current
    PageColumn {
        PageHeader(Icons.Outlined.SpaceDashboard, "工作台", "设备、消息与协助总览")
        // 个人卡:玻璃面 + 皮肤氛围色薄染(只染氛围,不染控件)。
        Box(
            modifier = Modifier.fillMaxWidth()
                .liquidGlass(ambience, RoundedCornerShape(20.dp))
                .background(
                    ambience.personalCard.copy(alpha = 0.45f),
                    RoundedCornerShape(20.dp),
                ),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth().padding(18.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Avatar(
                    (state as? EngineState.Ready)?.self?.deviceName ?: "我",
                    size = 52,
                )
                Spacer(Modifier.width(12.dp))
                Column(modifier = Modifier.weight(1f)) {
                    when (state) {
                        is EngineState.Ready -> {
                            Text(state.self.deviceName,
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.SemiBold)
                            Text(
                                "指纹 ${shortFingerprint(state.self.fingerprint)}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Text(
                                transportStatusText(transportSettings, state),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        EngineState.Loading ->
                            Text("引擎启动中…", style = MaterialTheme.typography.titleMedium)
                        is EngineState.Failed ->
                            Text("引擎未启动", style = MaterialTheme.typography.titleMedium)
                    }
                }
                Icon(
                    Icons.Outlined.Refresh, contentDescription = "刷新",
                    modifier = Modifier.size(24.dp)
                        .clickable { repository.refresh() }
                        .padding(2.dp),
                )
                Icon(
                    Icons.Outlined.QrCodeScanner, contentDescription = "扫码配对",
                    modifier = Modifier.size(26.dp)
                        .clickable { onScanPair(false) }
                        .padding(2.dp),
                )
            }
        }

        if (state is EngineState.Failed) {
            Spacer(Modifier.height(12.dp))
            Card(
                colors = CardDefaults.cardColors(
                    containerColor = MaterialTheme.colorScheme.errorContainer,
                ),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(
                    state.detail,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onErrorContainer,
                    modifier = Modifier.padding(12.dp),
                )
            }
        }
        if (state is EngineState.Ready && state.loadError != null) {
            Spacer(Modifier.height(12.dp))
            Text(
                state.loadError,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
            )
        }

        SectionTitle("待处理")
        when (state) {
            is EngineState.Ready -> {
                val unread = state.conversations.filter { it.unread > 0 }
                val activeFiles = state.fileMessages.filter { it.fileState != 3 }
                if (state.pendingPairRequests.isEmpty() && unread.isEmpty() &&
                    activeFiles.isEmpty() && state.unpairedDiscovered.isEmpty()
                ) {
                    EmptyState("没有待处理事项")
                } else {
                    state.pendingPairRequests.forEach { request ->
                        ListRow(
                            "配对请求 · ${request.displayName}",
                            "安全码 ${formatPin(request.pin)},请核对后确认",
                            onOpenDevices,
                        )
                    }
                    unread.take(3).forEach { item ->
                        ListRow("${item.name} · ${item.unread} 条未读", item.preview) {
                            onOpenChat(item)
                        }
                    }
                    activeFiles.take(3).forEach { message ->
                        ListRow(
                            "${EngineRepository.fileStateText(message.fileState)} · " +
                                message.fileName.ifEmpty {
                                    EngineRepository.kindTag(message.kind)
                                },
                            "${formatSize(message.fileSize)} · ${formatTimeMs(message.createdAtMs)}",
                            onOpenFiles,
                        )
                    }
                    if (state.unpairedDiscovered.isNotEmpty()) {
                        ListRow(
                            "发现 ${state.unpairedDiscovered.size} 台未配对设备",
                            "局域网内可配对",
                            onOpenDevices,
                        )
                    }
                }
            }
            else -> EmptyState("引擎就绪后显示待处理事项")
        }

        SectionTitle("快捷动作")
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            QuickAction(Icons.Outlined.QrCodeScanner, "扫码配对", Modifier.weight(1f)) { onScanPair(false) }
            QuickAction(Icons.Outlined.UploadFile, "发文件", Modifier.weight(1f), onOpenFiles)
            QuickAction(Icons.Outlined.ContentPaste, "剪贴板", Modifier.weight(1f), onOpenDevices)
            QuickAction(Icons.Outlined.SupportAgent, "远程协助", Modifier.weight(1f), onOpenAssist)
        }

        SectionTitle("我的设备")
        when (state) {
            is EngineState.Ready -> {
                if (state.peers.isEmpty()) {
                    EmptyState("还没有已配对设备", "去设备页添加", onOpenDevices)
                } else {
                    state.peers.take(4).forEach { peer ->
                        ListRow(
                            peer.displayName,
                            "${peer.platform.ifEmpty { "已配对" }} · ${peer.linkText}",
                        ) { onOpenDevice(peer) }
                    }
                }
            }
            else -> EmptyState("引擎就绪后显示设备全景")
        }

        SectionTitle("最近协作")
        when (state) {
            is EngineState.Ready -> {
                val recent = state.conversations.filter { it.atMs > 0 }.take(4)
                if (recent.isEmpty()) {
                    EmptyState("还没有消息往来,配对设备后最近的会话会出现在这里")
                } else {
                    recent.forEach { item ->
                        ConversationRow(item, state) { onOpenChat(item) }
                    }
                }
            }
            else -> EmptyState("引擎就绪后显示最近协作")
        }
    }
}

@Composable
private fun QuickAction(icon: ImageVector, label: String, modifier: Modifier = Modifier, onClick: () -> Unit) {
    ActionTile(icon, label, modifier, onClick)
}

@Composable
private fun ListRow(title: String, subtitle: String, onClick: (() -> Unit)? = null) {
    val icon = when {
        "配对" in title -> Icons.Outlined.PersonAdd
        "未读" in title || "消息" in title -> Icons.Outlined.ChatBubbleOutline
        "剪贴板" in title -> Icons.Outlined.ContentPaste
        "协助" in title -> Icons.Outlined.SupportAgent
        "通话" in title -> Icons.Outlined.Videocam
        "连接" in title || "链路" in title -> Icons.Outlined.Link
        "平台" in title || "型号" in title -> Icons.Outlined.Devices
        "地址" in title -> Icons.Outlined.Lan
        "最近在线" in title || "配对时间" in title -> Icons.Outlined.Schedule
        "安全码" in title -> Icons.Outlined.Pin
        "指纹" in title -> Icons.Outlined.Fingerprint
        "加密" in title -> Icons.Outlined.Lock
        "发现" in title -> Icons.Outlined.Wifi
        "权限" in title -> Icons.Outlined.VpnKey
        "无障碍" in title -> Icons.Outlined.Settings
        "临时" in title -> Icons.Outlined.Schedule
        "历史" in title || "记录" in title -> Icons.Outlined.History
        "备份" in title -> Icons.Outlined.Backup
        "通知" in title -> Icons.Outlined.Notifications
        "皮肤" in title -> Icons.Outlined.Palette
        "API" in title -> Icons.Outlined.Api
        "关于" in title -> Icons.Outlined.Info
        "保险库" in title -> Icons.Outlined.Lock
        "传输" in title || "中继" in title || "在线" in title -> Icons.Outlined.Hub
        "端口" in title -> Icons.Outlined.Lan
        "占用" in title || "目录" in title -> Icons.Outlined.FolderOpen
        "设备" in title -> Icons.Outlined.Devices
        else -> Icons.Outlined.Description
    }
    CardRow(icon, title, subtitle, onClick)
}

@Composable
private fun ConversationRow(
    item: ConversationItem,
    state: EngineState.Ready,
    onClick: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp)
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surface.copy(alpha = 0.92f)),
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
    ) {
    Row(
        modifier = Modifier.fillMaxWidth().padding(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Avatar(item.name, online = if (item.isGroup) null else
            state.peers.firstOrNull { it.deviceId == item.peerId }?.online)
        Spacer(Modifier.width(12.dp))
        Column(modifier = Modifier.weight(1f)) {
            Text(item.name, style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.Medium)
            Text(
                item.preview.ifEmpty { "还没有消息" },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
        Column(horizontalAlignment = Alignment.End) {
            if (!item.isGroup) {
                RouteBadge(
                    state.peers.firstOrNull { it.deviceId == item.peerId },
                )
            }
            if (item.atMs > 0) {
                Text(
                    formatTimeMs(item.atMs),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (item.unread > 0) {
                Text(
                    "${item.unread}",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onPrimary,
                    modifier = Modifier
                        .background(
                            MaterialTheme.colorScheme.primary,
                            RoundedCornerShape(50),
                        )
                        .padding(horizontal = 6.dp, vertical = 1.dp),
                )
            }
        }
    }
    }
}

// ---------------------------------------------------------------- 设备

@Composable
fun DevicesScreen(
    state: EngineState,
    repository: EngineRepository,
    onOpenDevice: (PeerInfo) -> Unit,
    onScanPair: (Boolean) -> Unit,
) {
    PageColumn {
        PageHeader(Icons.Outlined.Devices, "设备", "已配对与局域网发现") {
            OutlinedButton(onClick = { repository.rescanDiscovery() }) {
                IconLabel(Icons.Outlined.Refresh, "重新发现")
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            ActionTile(Icons.Outlined.QrCodeScanner, "扫码配对", Modifier.weight(1f)) { onScanPair(false) }
            ActionTile(Icons.Outlined.QrCode2, "我的二维码", Modifier.weight(1f)) { onScanPair(true) }
        }
        Text(
            "发消息、传文件、剪贴板、远程协助都在设备面板内完成",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )

        val ready = state as? EngineState.Ready
        if (ready != null && ready.pendingPairRequests.isNotEmpty()) {
            SectionTitle("待确认配对")
            ready.pendingPairRequests.forEach { request ->
                Card(modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp)) {
                    Column(
                        Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("${request.displayName} 请求与你配对",
                            style = MaterialTheme.typography.titleMedium)
                        Text(
                            "安全码 ${formatPin(request.pin)} · 请与对方核对一致后再确认",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            Button(onClick = {
                                repository.respondPair(request, accept = true)
                            }) { Text("确认配对") }
                            OutlinedButton(onClick = {
                                repository.respondPair(request, accept = false)
                            }) { Text("拒绝") }
                        }
                    }
                }
            }
        }

        // 本机局域网地址(多网卡列全):手动配对时对方填此地址。
        var localAddresses by remember {
            mutableStateOf<List<String>>(emptyList())
        }
        LaunchedEffect(Unit) {
            repository.fetchLocalAddresses { localAddresses = it }
        }
        SectionTitle("本机地址")
        if (localAddresses.isEmpty()) {
            EmptyState("未检测到局域网 IP(未连 Wi-Fi/局域网时手动配对不可用)")
        } else {
            localAddresses.forEach { address ->
                ListRow(address, "手动配对填此地址") {}
            }
        }

        when (state) {
            is EngineState.Ready -> {
                val mine = state.peers.filter { it.isSelf }
                val friends = state.peers.filter { !it.isSelf }
                if (mine.isNotEmpty()) {
                    SectionTitle("我的设备")
                    mine.forEach { peer -> PeerRow(peer) { onOpenDevice(peer) } }
                }
                SectionTitle("好友设备")
                if (friends.isEmpty() && mine.isEmpty()) {
                    EmptyState("还没有已配对设备,在同一网络打开另一台设备的 LittleLaw 后局域网发现配对")
                } else if (friends.isEmpty()) {
                    EmptyState("暂无好友设备")
                } else {
                    friends.forEach { peer -> PeerRow(peer) { onOpenDevice(peer) } }
                }
                SectionTitle("局域网发现 · 未配对")
                if (state.unpairedDiscovered.isEmpty()) {
                    EmptyState("未发现未配对设备(确认对方已开启传输且在同一网络)")
                } else {
                    state.unpairedDiscovered.forEach { device ->
                        Row(
                            modifier = Modifier.fillMaxWidth().padding(vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(device.displayName,
                                    style = MaterialTheme.typography.bodyLarge)
                                Text(
                                    "局域网发现 · ${device.host}:${device.port}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            Button(onClick = { repository.requestPair(device) }) {
                                Text("配对")
                            }
                        }
                        HorizontalDivider(
                            color = MaterialTheme.colorScheme.outline.copy(alpha = 0.5f),
                        )
                    }
                }
            }
            EngineState.Loading -> EmptyState("引擎启动中…")
            is EngineState.Failed -> EmptyState("引擎未启动,设备列表不可用")
        }

    }
}

@Composable
private fun PeerRow(peer: PeerInfo, onClick: () -> Unit) {
    Card(
        modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp)
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surface.copy(alpha = 0.92f)),
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
    ) {
        Row(Modifier.fillMaxWidth().padding(12.dp),
            verticalAlignment = Alignment.CenterVertically) {
            Avatar(peer.displayName, online = peer.online)
            Spacer(Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(peer.displayName, style = MaterialTheme.typography.bodyLarge,
                    fontWeight = FontWeight.Medium)
                val sub = listOf(
                    peer.deviceModel.ifEmpty { peer.platform },
                    if (peer.online) "在线" else "最近在线 ${formatRelativeMs(peer.lastSeenMs)}",
                ).filter { it.isNotEmpty() }.joinToString(" · ")
                Text(sub.ifEmpty { "已配对" },
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            RouteBadge(peer)
            Icon(Icons.Outlined.ChevronRight, contentDescription = null,
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.size(20.dp))
        }
    }
}

/** 设备协作面板:发消息/传文件/剪贴板/协助/连接详情/解除配对。 */
@Composable
fun DeviceDetailScreen(
    peer: PeerInfo,
    state: EngineState,
    repository: EngineRepository,
    onBack: () -> Unit,
    onOpenChat: (ConversationItem) -> Unit,
    onOpenAssist: (PeerInfo) -> Unit,
) {
    val clipboard = LocalClipboardManager.current
    var confirmUnpair by remember { mutableStateOf(false) }
    // 用最新快照里的同 id 设备(链路/安全码随 refresh 更新)。
    val current = (state as? EngineState.Ready)?.peers
        ?.firstOrNull { it.deviceId == peer.deviceId } ?: peer
    val conversation = (state as? EngineState.Ready)?.conversations
        ?.firstOrNull { it.peerId == peer.deviceId }

    PageColumn {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Outlined.ArrowBack, contentDescription = "返回",
                tint = MaterialTheme.colorScheme.primary,
                modifier = Modifier.clickable(onClick = onBack).padding(end = 12.dp))
            Text(current.displayName, style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.weight(1f))
            RouteBadge(current)
        }

        SectionTitle("协作")
        if (conversation != null) {
            ListRow("发消息与文件", "打开加密会话") { onOpenChat(conversation) }
        }
        ListRow("同步剪贴板", "把本机剪贴板文本同步到这台设备") {
            repository.sendClipboard(
                current, clipboard.getText()?.text ?: "",
            )
        }
        ListRow("远程协助", "查看屏幕、操作设备或邀请对方帮我") {
            onOpenAssist(current)
        }
        var showCall by remember { mutableStateOf(false) }
        ListRow("语音/视频通话", "端到端加密通话 · ${current.routeText}") {
            showCall = true
        }
        if (showCall) {
            androidx.compose.ui.window.Dialog(
                onDismissRequest = { showCall = false },
                properties = androidx.compose.ui.window.DialogProperties(
                    usePlatformDefaultWidth = false,
                ),
            ) {
                Box(
                    Modifier.fillMaxSize().background(
                        MaterialTheme.colorScheme.background,
                    ),
                ) {
                    CallScreen(
                        peer = current,
                        ready = state as? EngineState.Ready,
                        repository = repository,
                        onClose = { showCall = false },
                    )
                }
            }
        }

        SectionTitle("连接详情")
        ListRow("连接模式", current.routeText)
        ListRow("链路", current.linkText)
        ListRow("平台", current.platform.ifEmpty { "未知" })
        if (current.deviceModel.isNotEmpty()) {
            ListRow("型号", current.deviceModel)
        }
        ListRow(
            "地址",
            when {
                current.lastHost.isEmpty() -> "—"
                current.lastPort > 0 -> "${current.lastHost}:${current.lastPort}"
                else -> current.lastHost
            },
        )
        ListRow("最近在线", formatRelativeMs(current.lastSeenMs))
        ListRow("安全码", formatPin(current.safetyCode))
        ListRow("证书指纹", shortFingerprint(current.certFingerprint))
        ListRow(
            "配对时间",
            formatTimeMs(current.pairedAtMs).ifEmpty { "—" },
        )
        ListRow("加密", "端到端 · 证书锁定")

        Spacer(Modifier.height(16.dp))
        OutlinedButton(onClick = { confirmUnpair = true }) {
            Text("解除配对", color = MaterialTheme.colorScheme.error)
        }
    }

    if (confirmUnpair) {
        AlertDialog(
            onDismissRequest = { confirmUnpair = false },
            title = { Text("解除配对") },
            text = {
                Text("解除与「${current.displayName}」的配对?本机将删除该设备的配对记录并通知对方。")
            },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnpair = false
                    repository.unpair(current)
                    onBack()
                }) { Text("解除配对") }
            },
            dismissButton = {
                TextButton(onClick = { confirmUnpair = false }) { Text("取消") }
            },
        )
    }
}

// ---------------------------------------------------------------- 消息

@Composable
fun MessagesScreen(
    state: EngineState,
    repository: EngineRepository,
    onOpenChat: (ConversationItem) -> Unit,
    onNotice: (String) -> Unit,
) {
    var query by remember { mutableStateOf("") }
    var results by remember { mutableStateOf<List<ChatMessage>?>(null) }
    var searchError by remember { mutableStateOf<String?>(null) }
    var showCreateGroup by remember { mutableStateOf(false) }
    PageColumn {
        PageHeader(Icons.Outlined.ChatBubbleOutline, "消息", "端到端加密会话") {
            OutlinedButton(onClick = { showCreateGroup = true }) {
                IconLabel(Icons.Outlined.GroupAdd, "建群")
            }
        }
        OutlinedTextField(
            value = query,
            onValueChange = { query = it },
            label = { Text("搜索消息") },
            leadingIcon = { Icon(Icons.Outlined.Search, contentDescription = null) },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
        )
        if (query.isNotBlank()) {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Button(onClick = {
                    repository.searchMessages(query) { found, error ->
                        results = found
                        searchError = error
                    }
                }) { Text("搜索") }
                OutlinedButton(onClick = {
                    query = ""
                    results = null
                    searchError = null
                }) { Text("清除") }
            }
            searchError?.let {
                Text(it, color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodySmall)
            }
            val found = results
            if (found != null) {
                SectionTitle("搜索结果(${found.size})")
                if (found.isEmpty()) {
                    EmptyState("没有匹配的消息")
                } else {
                    val ready = state as? EngineState.Ready
                    found.forEach { message ->
                        ListRow(
                            message.text.ifEmpty {
                                EngineRepository.kindTag(message.kind)
                            },
                            "${ready?.peerName(message.senderId) ?: ""} · " +
                                formatTimeMs(message.createdAtMs),
                        ) {
                            val conv = ready?.conversations
                                ?.firstOrNull { it.convId == message.convId }
                            if (conv != null) onOpenChat(conv)
                            else onNotice("该会话不在列表中,无法打开")
                        }
                    }
                }
            }
        }
        // 不做全部/私聊/群聊/未读文件夹标签(减法)。
        when (state) {
            is EngineState.Ready -> {
                if (state.conversations.isEmpty()) {
                    EmptyState("还没有会话,配对设备后这里会出现会话")
                } else {
                    state.conversations.forEach { item ->
                        ConversationRow(item, state) { onOpenChat(item) }
                    }
                }
            }
            EngineState.Loading -> EmptyState("引擎启动中…")
            is EngineState.Failed -> EmptyState("引擎未启动,无法读取会话")
        }
    }
    if (showCreateGroup) {
        CreateGroupDialog(
            state = state,
            repository = repository,
            onDismiss = { showCreateGroup = false },
        )
    }
}

@Composable
private fun CreateGroupDialog(
    state: EngineState,
    repository: EngineRepository,
    onDismiss: () -> Unit,
) {
    var name by remember { mutableStateOf("") }
    var selected by remember { mutableStateOf<Set<String>>(emptySet()) }
    val peers = (state as? EngineState.Ready)?.peers
        ?.filter { !it.isSelf } ?: emptyList()
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("创建群聊") },
        text = {
            Column(
                modifier = Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("群名") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                if (peers.isEmpty()) {
                    Text(
                        "还没有已配对设备,先配对设备再建群",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                peers.forEach { peer ->
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier = Modifier.fillMaxWidth()
                            .clickable {
                                selected = if (peer.deviceId in selected) {
                                    selected - peer.deviceId
                                } else {
                                    selected + peer.deviceId
                                }
                            }
                            .padding(vertical = 6.dp),
                    ) {
                        androidx.compose.material3.Checkbox(
                            checked = peer.deviceId in selected,
                            onCheckedChange = { checked ->
                                selected = if (checked) {
                                    selected + peer.deviceId
                                } else {
                                    selected - peer.deviceId
                                }
                            },
                        )
                        Text(peer.displayName)
                    }
                }
            }
        },
        confirmButton = {
            TextButton(
                onClick = {
                    repository.createGroup(name, selected.toList())
                    onDismiss()
                },
                enabled = name.isNotBlank() && selected.isNotEmpty(),
            ) { Text("创建") }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}

/**
 * 聊天页:store.listMessages 真记录 + sync.sendText/sendGroupText
 * 真落库投递 + transfer.sendFile 附件。发送失败保留输入并报原因。
 */
@Composable
fun ChatScreen(
    conversation: ConversationItem,
    state: EngineState,
    repository: EngineRepository,
    onBack: () -> Unit,
    onNotice: (String) -> Unit,
) {
    var messages by remember(conversation.convId) {
        mutableStateOf<List<ChatMessage>>(emptyList())
    }
    var loadError by remember(conversation.convId) { mutableStateOf<String?>(null) }
    var draft by remember(conversation.convId) { mutableStateOf("") }
    var actionMessage by remember(conversation.convId) {
        mutableStateOf<ChatMessage?>(null)
    }
    var sending by remember(conversation.convId) { mutableStateOf(false) }
    val listState = rememberLazyListState()
    val ready = state as? EngineState.Ready
    // 会话摘要变化(新消息事件驱动 refresh)时重拉记录。
    // 摘要变化或本会话文件状态变化(传输终态)时重拉记录:
    // 此前只看摘要,最后一个文件收完 fileState 已变但摘要不变,
    // 气泡停在旧状态/0%,要发下一个才被带刷新。
    val fileStateStamp = ready?.fileMessages
        ?.filter { it.convId == conversation.convId }
        ?.joinToString(",") { "${it.msgId}:${it.fileState}" } ?: ""
    val summaryStamp = (ready?.conversations
        ?.firstOrNull { it.convId == conversation.convId }
        ?.let { "${it.atMs}-${it.unread}-${it.preview}" } ?: "") +
        "|" + fileStateStamp
    var previewIndex by remember(conversation.convId) {
        mutableStateOf<Int?>(null)
    }

    fun reload() {
        repository.loadMessages(conversation) { loaded, error ->
            messages = loaded
            loadError = error
        }
    }

    LaunchedEffect(conversation.convId, summaryStamp) { reload() }
    LaunchedEffect(messages.size) {
        if (messages.isNotEmpty()) {
            listState.animateScrollToItem(messages.size - 1)
        }
    }

    val filePicker = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris: List<Uri> ->
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        sending = true
        repository.sendFiles(
            conversation, uris, draft.trim(),
        ) { ok, message ->
            sending = false
            if (ok) {
                draft = ""
                reload()
            }
            onNotice(message)
        }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(Icons.Outlined.ArrowBack, contentDescription = "返回",
                tint = MaterialTheme.colorScheme.primary,
                modifier = Modifier.clickable(onClick = onBack).padding(end = 12.dp))
            Text(conversation.name, style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold)
            if (!conversation.isGroup) {
                Spacer(Modifier.width(8.dp))
                RouteBadge(
                    ready?.peers
                        ?.firstOrNull { it.deviceId == conversation.peerId },
                )
            }
            Spacer(Modifier.weight(1f))
            var showCall by remember { mutableStateOf(false) }
            var showGroupActions by remember { mutableStateOf(false) }
            val peer = ready?.peers
                ?.firstOrNull { it.deviceId == conversation.peerId }
            if (!conversation.isGroup && peer != null) {
                Text(
                    "通话",
                    modifier = Modifier.clickable { showCall = true }
                        .padding(horizontal = 8.dp),
                    color = MaterialTheme.colorScheme.primary,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
            if (conversation.isGroup) {
                Text(
                    "群管理",
                    modifier = Modifier.clickable { showGroupActions = true }
                        .padding(horizontal = 8.dp),
                    color = MaterialTheme.colorScheme.primary,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
            Text("端到端加密", style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (showCall && peer != null) {
                androidx.compose.ui.window.Dialog(
                    onDismissRequest = { showCall = false },
                    properties =
                        androidx.compose.ui.window.DialogProperties(
                            usePlatformDefaultWidth = false,
                        ),
                ) {
                    Box(
                        Modifier.fillMaxSize().background(
                            MaterialTheme.colorScheme.background,
                        ),
                    ) {
                        CallScreen(
                            peer = peer,
                            ready = ready,
                            repository = repository,
                            onClose = { showCall = false },
                        )
                    }
                }
            }
            if (showGroupActions && conversation.groupId != null) {
                GroupActionsDialog(
                    conversation = conversation,
                    repository = repository,
                    onDismiss = { showGroupActions = false },
                    onLeft = {
                        showGroupActions = false
                        onBack()
                    },
                )
            }
        }
        HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.5f))

        LazyColumn(
            state = listState,
            modifier = Modifier.weight(1f).fillMaxWidth().padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            item {
                Text(
                    "消息端到端加密,只有你们能看",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
                )
            }
            if (loadError != null) {
                item { EmptyState("读取消息失败:$loadError") }
            } else if (messages.isEmpty()) {
                item { EmptyState("还没有消息,发一条消息开始协作") }
            }
            items(messages, key = { it.msgId }) { message ->
                MessageBubble(
                    message, conversation, ready,
                    onClick = { actionMessage = message },
                    onMediaClick = {
                        val media = messages.filter { it.isMedia() }
                        previewIndex = media.indexOfFirst {
                            it.msgId == message.msgId
                        }.takeIf { it >= 0 }
                    },
                )
            }
        }

        // 输入栏:iOS 式浮动玻璃胶囊(liquidGlassCapsule 对位)。
        Row(
            modifier = Modifier.fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 10.dp)
                .liquidGlass(
                    LocalSkinAmbience.current,
                    RoundedCornerShape(28.dp),
                )
                .padding(horizontal = 10.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                Icons.Outlined.AttachFile, contentDescription = "发送文件",
                modifier = Modifier.size(26.dp)
                    .clickable(enabled = !sending) {
                        filePicker.launch(arrayOf("*/*"))
                    }
                    .padding(2.dp),
            )
            OutlinedTextField(
                value = draft,
                onValueChange = { draft = it },
                placeholder = { Text("发消息…") },
                modifier = Modifier.weight(1f),
                maxLines = 4,
                shape = RoundedCornerShape(22.dp),
                colors = androidx.compose.material3
                    .OutlinedTextFieldDefaults.colors(
                        focusedBorderColor =
                            androidx.compose.ui.graphics.Color.Transparent,
                        unfocusedBorderColor =
                            androidx.compose.ui.graphics.Color.Transparent,
                        focusedContainerColor =
                            androidx.compose.ui.graphics.Color.Transparent,
                        unfocusedContainerColor =
                            androidx.compose.ui.graphics.Color.Transparent,
                    ),
            )
            Button(
                onClick = {
                    val text = draft.trim()
                    if (text.isEmpty() || sending) return@Button
                    sending = true
                    repository.sendText(conversation, text) { ok, message ->
                        sending = false
                        if (ok) {
                            draft = ""
                            reload()
                        }
                        onNotice(message)
                    }
                },
                enabled = !sending && draft.isNotBlank(),
            ) { Text(if (sending) "发送中" else "发送") }
        }
    }
    previewIndex?.let { index ->
        MediaPreviewDialog(
            media = messages.filter { it.isMedia() },
            initialIndex = index,
            ready = ready,
            repository = repository,
            onDismiss = { previewIndex = null },
            onNotice = onNotice,
        )
    }
    actionMessage?.let { message ->
        MessageActionsDialog(
            message = message,
            conversation = conversation,
            mine = ready != null && message.senderId == ready.self.deviceId,
            ready = ready,
            repository = repository,
            onNotice = onNotice,
            onDismiss = { actionMessage = null },
            onChanged = {
                actionMessage = null
                reload()
            },
        )
    }
}

@Composable
private fun MessageActionsDialog(
    message: ChatMessage,
    conversation: ConversationItem,
    mine: Boolean,
    ready: EngineState.Ready?,
    repository: EngineRepository,
    onNotice: (String) -> Unit,
    onDismiss: () -> Unit,
    onChanged: () -> Unit,
) {
    val clipboard = LocalClipboardManager.current
    val context = LocalContext.current
    var showForward by remember { mutableStateOf(false) }
    var editing by remember { mutableStateOf(false) }
    var editText by remember { mutableStateOf(message.text) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("消息操作") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (editing) {
                    OutlinedTextField(
                        value = editText,
                        onValueChange = { editText = it },
                        label = { Text("编辑消息") },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    TextButton(onClick = {
                        repository.editMessage(message.msgId, editText.trim())
                        onChanged()
                    }) { Text("保存编辑") }
                } else {
                    if (message.text.isNotEmpty()) {
                        TextButton(onClick = {
                            clipboard.setText(
                                androidx.compose.ui.text.AnnotatedString(message.text),
                            )
                            onDismiss()
                        }) { Text("复制文本") }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                        listOf("👍", "❤️", "😂", "🎉").forEach { emoji ->
                            TextButton(onClick = {
                                repository.setReaction(
                                    conversation, message.msgId, emoji,
                                )
                                onDismiss()
                            }) { Text(emoji) }
                        }
                    }
                    if (mine && !message.isFileLike) {
                        TextButton(onClick = { editing = true }) {
                            Text("编辑")
                        }
                    }
                    TextButton(onClick = { showForward = true }) {
                        Text("转发到其他会话/设备")
                    }
                    if (message.isFileLike &&
                        message.filePath.isNotEmpty() &&
                        !message.isVaultEncrypted()
                    ) {
                        TextButton(onClick = {
                            openLocalFile(context, message.filePath, onNotice)
                            onDismiss()
                        }) { Text("打开文件(明文原名)") }
                    }
                    if (message.isVaultEncrypted()) {
                        TextButton(onClick = {
                            repository.decryptExport(message) { path, error ->
                                if (path != null) {
                                    onNotice("已解密导出:$path")
                                    openLocalFile(context, path, onNotice)
                                } else {
                                    onNotice(error ?: "解密导出失败")
                                }
                            }
                            onDismiss()
                        }) { Text("一键解密导出并打开") }
                    }
                    if (mine && message.sendState == 2) {
                        TextButton(onClick = {
                            repository.resendMessage(message.msgId)
                            onChanged()
                        }) { Text("重新发送") }
                    }
                    TextButton(onClick = {
                        repository.deleteMessage(conversation, message.msgId)
                        onChanged()
                    }) {
                        Text("删除", color = MaterialTheme.colorScheme.error)
                    }
                }
            }
        },
        confirmButton = {},
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("关闭") }
        },
    )
    if (showForward) {
        ForwardDialog(
            message = message,
            ready = ready,
            repository = repository,
            onDismiss = { showForward = false },
            onNotice = onNotice,
        )
    }
}

@Composable
private fun GroupActionsDialog(
    conversation: ConversationItem,
    repository: EngineRepository,
    onDismiss: () -> Unit,
    onLeft: () -> Unit,
) {
    val clipboard = LocalClipboardManager.current
    var name by remember { mutableStateOf(conversation.name) }
    var confirmLeave by remember { mutableStateOf(false) }
    var confirmDissolve by remember { mutableStateOf(false) }
    val groupId = conversation.groupId ?: return
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("群管理") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("群名") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                TextButton(onClick = {
                    repository.renameGroup(groupId, name)
                    onDismiss()
                }) { Text("保存群名") }
                TextButton(onClick = {
                    repository.sendGroupClipboard(
                        groupId, clipboard.getText()?.text ?: "",
                    )
                    onDismiss()
                }) { Text("同步剪贴板到群") }
                if (confirmLeave) {
                    Text("确定退出该群?", color = MaterialTheme.colorScheme.error)
                    TextButton(onClick = {
                        repository.leaveGroup(groupId, dissolve = false)
                        onLeft()
                    }) { Text("确定退群") }
                } else {
                    TextButton(onClick = { confirmLeave = true }) {
                        Text("退出群聊")
                    }
                }
                if (confirmDissolve) {
                    Text("确定解散该群?所有成员都会收到解散通知。",
                        color = MaterialTheme.colorScheme.error)
                    TextButton(onClick = {
                        repository.leaveGroup(groupId, dissolve = true)
                        onLeft()
                    }) { Text("确定解散") }
                } else {
                    TextButton(onClick = { confirmDissolve = true }) {
                        Text("解散群聊")
                    }
                }
            }
        },
        confirmButton = {},
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("关闭") }
        },
    )
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun MessageBubble(
    message: ChatMessage,
    conversation: ConversationItem,
    ready: EngineState.Ready?,
    onClick: () -> Unit = {},
    onMediaClick: () -> Unit = {},
) {
    val ambience = LocalSkinAmbience.current
    val mine = ready != null && message.senderId == ready.self.deviceId
    if (message.isSystem) {
        Text(
            message.text,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.fillMaxWidth(),
        )
        return
    }
    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = if (mine) Alignment.End else Alignment.Start,
    ) {
        if (conversation.isGroup && !mine && ready != null) {
            Text(
                ready.peerName(message.senderId),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Box(
            modifier = Modifier
                .combinedClickable(
                    // 图片/视频点击直接全屏预览;长按出消息操作。
                    onClick = {
                        if (message.isMedia()) onMediaClick() else onClick()
                    },
                    onLongClick = onClick,
                )
                .widthIn(max = 320.dp)
                .background(
                    if (mine) {
                        ambience.ownBubble
                    } else {
                        MaterialTheme.colorScheme.surfaceVariant
                    },
                    // iOS 气泡非对称圆角:尾侧小圆角,其余 18。
                    RoundedCornerShape(
                        topStart = 18.dp,
                        topEnd = 18.dp,
                        bottomStart = if (mine) 18.dp else 6.dp,
                        bottomEnd = if (mine) 6.dp else 18.dp,
                    ),
                )
                .padding(horizontal = 14.dp, vertical = 10.dp),
        ) {
            if (message.isFileLike) {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    if (message.isMedia()) {
                        MediaThumbnail(
                            message,
                            Modifier.width(220.dp).height(150.dp),
                        )
                    }
                    Text(
                        message.fileName.ifEmpty {
                            EngineRepository.kindTag(message.kind)
                        },
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Text(
                        fileMetaText(message, ready),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    if (message.text.isNotEmpty()) {
                        Text(
                            message.text,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            } else {
                Text(message.text, style = MaterialTheme.typography.bodyMedium)
            }
        }
        val meta = buildString {
            append(formatTimeMs(message.createdAtMs))
            if (mine) {
                // 群消息 sendState 不落三态,不冒充已送达。
                val stateText = when {
                    conversation.isGroup -> "已落库 · 待投递"
                    message.read -> "对方已读"
                    else -> EngineRepository.sendStateText(message.sendState)
                }
                if (isNotEmpty()) append(" · ")
                append(stateText)
            }
            if (message.edited) append(" · 已编辑")
        }
        Text(
            meta,
            style = MaterialTheme.typography.bodySmall,
            color = if (mine && message.sendState == 2) {
                MaterialTheme.colorScheme.error
            } else {
                MaterialTheme.colorScheme.onSurfaceVariant
            },
        )
    }
}

private fun fileMetaText(message: ChatMessage, ready: EngineState.Ready?): String {
    var meta = "${formatSize(message.fileSize)} · " +
        EngineRepository.fileStateText(message.fileState)
    if (message.kind == 4 && message.durationMs > 0) {
        meta += " · ${message.durationMs / 1000} 秒"
    }
    val progress = ready?.transferProgress?.get(message.fileId)
    meta += when {
        message.fileState == 3 -> " · 100%"
        progress != null && progress.size == 2 && progress[1] > 0 ->
            " · ${(progress[0] * 100 / progress[1]).coerceIn(0, 100)}%"
        else -> ""
    }
    return meta
}

// ---------------------------------------------------------------- 文件

@Composable
fun FilesScreen(
    state: EngineState,
    repository: EngineRepository,
    onNotice: (String) -> Unit,
) {
    var selected by remember { mutableStateOf<ChatMessage?>(null) }
    var previewIndex by remember { mutableStateOf<Int?>(null) }
    val current = selected?.let { sel ->
        (state as? EngineState.Ready)?.fileMessages
            ?.firstOrNull { it.msgId == sel.msgId } ?: sel
    }
    if (current != null && state is EngineState.Ready) {
        FileDetailScreen(current, state, repository, onNotice) { selected = null }
        return
    }
    PageColumn {
        PageHeader(Icons.Outlined.FolderOpen, "文件", "传输任务与文件往来")
        when (state) {
            is EngineState.Ready -> {
                val active = state.fileMessages.filter { it.fileState != 3 }
                val receivedDone = state.fileMessages.filter {
                    it.senderId != state.self.deviceId && it.fileState == 3
                }
                SectionTitle("传输任务")
                if (active.isEmpty()) {
                    EmptyState("没有进行中的传输")
                } else {
                    active.forEach { message ->
                        FileRow(message, state) {
                            if (message.isMedia()) {
                                previewIndex = state.fileMessages
                                    .filter { it.isMedia() }
                                    .indexOfFirst { it.msgId == message.msgId }
                                    .takeIf { it >= 0 }
                            } else {
                                selected = message
                            }
                        }
                    }
                }
                SectionTitle("文件往来")
                if (state.fileMessages.isEmpty()) {
                    EmptyState("还没有文件往来,在会话里发送或接收文件后显示在这里")
                } else {
                    state.fileMessages.forEach { message ->
                        FileRow(message, state) {
                            if (message.isMedia()) {
                                previewIndex = state.fileMessages
                                    .filter { it.isMedia() }
                                    .indexOfFirst { it.msgId == message.msgId }
                                    .takeIf { it >= 0 }
                            } else {
                                selected = message
                            }
                        }
                    }
                }
                ListRow(
                    "文件占用",
                    "${state.fileStatsCount} 个 · ${formatSize(state.fileStatsBytes)}",
                )
                SectionTitle("已收文件")
                if (receivedDone.isEmpty()) {
                    EmptyState("暂无已收文件")
                } else {
                    receivedDone.take(5).forEach { message ->
                        FileRow(message, state) {
                            if (message.isMedia()) {
                                previewIndex = state.fileMessages
                                    .filter { it.isMedia() }
                                    .indexOfFirst { it.msgId == message.msgId }
                                    .takeIf { it >= 0 }
                            } else {
                                selected = message
                            }
                        }
                    }
                }
            }
            EngineState.Loading -> EmptyState("引擎启动中…")
            is EngineState.Failed -> EmptyState("引擎未启动,无法读取文件")
        }
        SectionTitle("剪贴板历史")
        EmptyState("暂无剪贴板记录,本机未保存剪贴板历史;剪贴板只在已配对设备间加密同步")
    }
    previewIndex?.let { index ->
        val readyState = state as? EngineState.Ready
        if (readyState != null) {
            MediaPreviewDialog(
                media = readyState.fileMessages.filter { it.isMedia() },
                initialIndex = index,
                ready = readyState,
                repository = repository,
                onDismiss = { previewIndex = null },
                onNotice = onNotice,
            )
        }
    }
}

private fun filePeerLabel(message: ChatMessage, state: EngineState.Ready): String {
    if (message.convId.startsWith("g:")) {
        val groupId = message.convId.substring(2)
        return state.groups.firstOrNull { it.id == groupId }?.name ?: "群聊"
    }
    val parts = message.convId.split(":")
    if (parts.size == 2) {
        return state.peerName(
            if (parts[0] == state.self.deviceId) parts[1] else parts[0],
        )
    }
    return state.peerName(message.senderId)
}

@Composable
private fun FileRow(
    message: ChatMessage,
    state: EngineState.Ready,
    onClick: () -> Unit,
) {
    val received = message.senderId != state.self.deviceId
    Card(
        modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp)
            .clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surface.copy(alpha = 0.92f)),
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
    ) {
    Row(
        modifier = Modifier.fillMaxWidth().padding(12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (message.isMedia()) {
            MediaThumbnail(message, Modifier.size(52.dp))
        } else {
            IconTile(
                when {
                    message.fileName.endsWith(".zip", true) ||
                        message.fileName.endsWith(".tar", true) -> Icons.Outlined.Archive
                    message.fileName.endsWith(".mp3", true) ||
                        message.fileName.endsWith(".wav", true) -> Icons.Outlined.AudioFile
                    else -> Icons.Outlined.Description
                },
                size = 48, seed = message.fileName,
            )
        }
        Column(modifier = Modifier.weight(1f)) {
            Text(
                message.fileName.ifEmpty { EngineRepository.kindTag(message.kind) },
                style = MaterialTheme.typography.bodyLarge,
                maxLines = 1,
            )
            Text(
                "${if (received) "接收" else "发送"} · ${filePeerLabel(message, state)} · " +
                    EngineRepository.fileStateText(message.fileState),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
        val progress = state.transferProgress[message.fileId]
        Text(
            when {
                message.fileState == 3 -> "100%"
                progress != null && progress.size == 2 && progress[1] > 0 ->
                    "${(progress[0] * 100 / progress[1]).coerceIn(0, 100)}%"
                else -> formatTimeMs(message.createdAtMs)
            },
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    }
}

@Composable
private fun FileDetailScreen(
    message: ChatMessage,
    state: EngineState.Ready,
    repository: EngineRepository,
    onNotice: (String) -> Unit,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    PageColumn {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Outlined.ArrowBack, contentDescription = "返回",
                tint = MaterialTheme.colorScheme.primary,
                modifier = Modifier.clickable(onClick = onBack).padding(end = 12.dp))
            Text(
                message.fileName.ifEmpty { "文件" },
                style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
            )
        }
        SectionTitle("详情")
        ListRow("方向", if (message.senderId == state.self.deviceId) "发送" else "接收")
        ListRow("对方", filePeerLabel(message, state))
        ListRow("大小", formatSize(message.fileSize))
        ListRow("状态", EngineRepository.fileStateText(message.fileState))
        ListRow("时间", formatTimeMs(message.createdAtMs))
        val progress = state.transferProgress[message.fileId]
        when {
            message.fileState == 3 -> ListRow(
                "进度", "${formatSize(message.fileSize)} / " +
                    "${formatSize(message.fileSize)} · 100%",
            )
            progress != null && progress.size == 2 && progress[1] > 0 ->
                ListRow(
                    "进度",
                    "${formatSize(progress[0])} / " +
                        "${formatSize(progress[1])} · " +
                        "${(progress[0] * 100 / progress[1]).coerceIn(0, 100)}%",
                )
        }
        if (message.isMedia()) {
            var showPreview by remember { mutableStateOf(false) }
            Button(onClick = { showPreview = true }) { Text("全屏预览") }
            if (showPreview) {
                MediaPreviewDialog(
                    media = listOf(message),
                    initialIndex = 0,
                    ready = state,
                    repository = repository,
                    onDismiss = { showPreview = false },
                    onNotice = onNotice,
                )
            }
        }
        if (message.filePath.isNotEmpty()) {
            ListRow(
                "本机路径",
                message.filePath +
                    if (message.isVaultEncrypted()) {
                        "(旧保险库加密文件)"
                    } else {
                        "(明文原名)"
                    },
            )
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                if (message.isVaultEncrypted()) {
                    Button(onClick = {
                        repository.decryptExport(message) { path, error ->
                            if (path != null) {
                                onNotice("已解密导出:$path")
                                openLocalFile(context, path, onNotice)
                            } else {
                                onNotice(error ?: "解密导出失败")
                            }
                        }
                    }) { Text("一键解密导出并打开") }
                } else {
                    Button(onClick = {
                        openLocalFile(context, message.filePath, onNotice)
                    }) { Text("打开文件") }
                }
                var showForward by remember { mutableStateOf(false) }
                OutlinedButton(onClick = { showForward = true }) {
                    Text("转发")
                }
                if (showForward) {
                    ForwardDialog(
                        message = message,
                        ready = state,
                        repository = repository,
                        onDismiss = { showForward = false },
                        onNotice = onNotice,
                    )
                }
            }
        } else {
            ListRow("本机路径", "文件本体不在本机(未下载或已清理)")
        }
        val received = message.senderId != state.self.deviceId
        if (received && message.fileState != 3) {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Button(onClick = {
                    repository.receiveFile(message.senderId, message.msgId)
                }) { Text("接收文件") }
                if (message.fileId.isNotEmpty()) {
                    OutlinedButton(onClick = {
                        repository.cancelReceive(message.fileId)
                    }) { Text("取消接收") }
                }
            }
        }
    }
}

/** 用系统应用打开已收文件(FileProvider 授权,不暴露 file://)。 */
private fun openLocalFile(
    context: android.content.Context,
    path: String,
    onNotice: (String) -> Unit,
) {
    val file = java.io.File(path)
    if (!file.isFile) {
        onNotice("文件不存在:$path")
        return
    }
    runCatching {
        val uri = androidx.core.content.FileProvider.getUriForFile(
            context, "dev.littlelaw.littlelaw.fileprovider", file,
        )
        val mime = context.contentResolver.getType(uri) ?: "*/*"
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, mime)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        context.startActivity(intent)
    }.onFailure {
        onNotice("打开文件失败:${it.message}(可能没有能打开此类型文件的应用)")
    }
}

// ---------------------------------------------------------------- 协助

private enum class AssistPanel { Permissions, Temporary, History }

@Composable
fun AssistScreen(
    state: EngineState,
    repository: EngineRepository,
    targetPeer: PeerInfo?,
    onBack: () -> Unit,
    onPair: () -> Unit,
) {
    androidx.activity.compose.BackHandler(onBack = onBack)
    val context = LocalContext.current
    val ready = state as? EngineState.Ready
    val peers = ready?.peers.orEmpty()
    val remoteInvite by repository.remoteInvite.collectAsState()
    var selectedId by rememberSaveable(targetPeer?.deviceId) { mutableStateOf(targetPeer?.deviceId) }
    val issuedCode = remember { mutableStateOf<String?>(null) }
    var picking by remember { mutableStateOf(false) }
    var inviting by remember { mutableStateOf<String?>(null) }
    var panel by rememberSaveable { mutableStateOf<AssistPanel?>(null) }
    val temporary = ready?.publicRemote
    val publicBusy = temporary?.hostState in listOf("incoming", "active")
    LaunchedEffect(temporary?.hostState, temporary?.codeIssued) {
        if (publicBusy || temporary?.codeIssued == true) panel = AssistPanel.Temporary
    }
    fun toggle(next: AssistPanel) {
        panel = if (next == panel) null else next
    }
    val session = ready?.remote
    val invite = remoteInvite
    val selected = if (selectedId != null) peers.firstOrNull { it.deviceId == selectedId }
        else peers.firstOrNull { it.online } ?: peers.firstOrNull()
    LaunchedEffect(selected?.deviceId) {
        if (selectedId == null && selected != null) selectedId = selected.deviceId
    }
    val log = ready?.remoteLog.orEmpty()
    val gateLog = RemoteSessionController.gate.operationLog
    PageColumn {
        PageHeader(Icons.Outlined.SupportAgent, "远程协助", "请求控制或邀请对方帮我") {
            TextButton(onClick = onBack) { IconLabel(Icons.Outlined.ArrowBack, "返回") }
        }
        Spacer(Modifier.height(12.dp))
        when {
            ready == null -> EmptyState("等待设备列表加载")
            session?.state != "idle" -> Text("请先处理当前协助会话。")
            invite != null -> Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text("等待 ${invite.peerName} 响应", style = MaterialTheme.typography.titleMedium)
                    Text("已预授权 ${invite.grantText()}，有效至 ${formatTimeMs(invite.expiresAtMs)}。共享屏幕仍需系统确认。")
                    OutlinedButton(onClick = { repository.remoteCancelInvite() }) { Text("取消邀请") }
                }
            }
            peers.isEmpty() -> EmptyState("先和对方配对，再发起远程协助", "扫码配对", onPair)
            else -> Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("协助设备", style = MaterialTheme.typography.labelLarge,
                        color = MaterialTheme.colorScheme.primary)
                    Box {
                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                            Column(Modifier.weight(1f)) {
                                Text(selected?.displayName ?: "设备已移除", maxLines = 1,
                                    style = MaterialTheme.typography.titleLarge)
                                if (selected != null) RouteBadge(selected)
                            }
                            if (peers.size > 1 || selected == null) {
                                TextButton(onClick = { picking = true }) { Text("切换设备 ▾") }
                            }
                        }
                        DropdownMenu(expanded = picking, onDismissRequest = { picking = false }) {
                            peers.sortedByDescending { it.online }.forEach { peer ->
                                DropdownMenuItem(text = {
                                    Column {
                                        Text(peer.displayName)
                                        Text("${peer.platform} · ${peer.linkText} · ${shortId(peer.deviceId)}",
                                            style = MaterialTheme.typography.bodySmall)
                                    }
                                }, onClick = { selectedId = peer.deviceId; picking = false })
                            }
                        }
                    }
                    if (selected != null) {
                        Text(when {
                            !selected.online -> "当前离线，建议等对方上线后再申请。"
                            selected.supportsViewOnly -> "此设备仅支持查看应用内画面。"
                            else -> "查看屏幕为必选，按需申请以下权限。"
                        }, style = MaterialTheme.typography.bodySmall)
                        var input by remember(selected.deviceId) { mutableStateOf(!selected.supportsViewOnly) }
                        var clip by remember(selected.deviceId) { mutableStateOf(false) }
                        var files by remember(selected.deviceId) { mutableStateOf(false) }
                        var key by remember(selected.deviceId) { mutableStateOf("") }
                        if (!selected.supportsViewOnly) {
                            SettingsSwitchRow("操作设备", "鼠标、键盘或触控", input) { input = it }
                            SettingsSwitchRow("剪贴板", "共享文本", clip) { clip = it }
                            SettingsSwitchRow("传输文件", "允许本次发送文件", files) { files = it }
                            if (!selected.platform.equals("android", ignoreCase = true)) {
                                OutlinedTextField(value = key, onValueChange = { key = it },
                                    modifier = Modifier.fillMaxWidth(), singleLine = true,
                                    visualTransformation = androidx.compose.ui.text.input.PasswordVisualTransformation(),
                                    label = { Text("预授权密钥（留空由对方确认）") })
                            }
                        }
                        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button(modifier = Modifier.weight(1f), onClick = {
                                repository.remoteRequest(selected, !input, clip, files, key)
                                key = ""
                            }) { Text(if (key.isEmpty()) "申请连接" else "密钥连接") }
                            OutlinedButton(modifier = Modifier.weight(1f),
                                onClick = { inviting = selected.deviceId }) { Text("邀请对方帮我") }
                        }
                    }
                }
            }
        }
        Spacer(Modifier.height(18.dp))
        ListRow("共享权限", if (panel == AssistPanel.Permissions) "收起" else "设置默认权限和无障碍服务") {
            toggle(AssistPanel.Permissions)
        }
        if (panel == AssistPanel.Permissions) {
            var permInput by remember { mutableStateOf(repository.permInput) }
            var permClipboard by remember { mutableStateOf(repository.permClipboard) }
            var permFile by remember { mutableStateOf(repository.permFile) }
            Text("每次共享前均可调整本次权限。", style = MaterialTheme.typography.bodySmall)
            SettingsSwitchRow(
                title = "允许对方操作",
                subtitle = "需要开启辅助功能，关闭后对方只能查看",
                checked = permInput,
                onCheckedChange = {
                    permInput = it
                    repository.permInput = it
                },
            )
            SettingsSwitchRow(
                title = "共享剪贴板",
                subtitle = "允许对方发送剪贴板文本",
                checked = permClipboard,
                onCheckedChange = {
                    permClipboard = it
                    repository.permClipboard = it
                },
            )
            SettingsSwitchRow(
                title = "传输文件",
                subtitle = "允许对方向本机发送文件",
                checked = permFile,
                onCheckedChange = {
                    permFile = it
                    repository.permFile = it
                },
            )
            ListRow("系统无障碍服务", if (RemoteAccessibilityService.isEnabled) "已开启" else "打开系统设置") {
                context.startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            }
        }
        ListRow("临时连接", when {
            publicBusy -> "请处理临时连接"
            temporary?.codeIssued == true -> "验证码已生成"
            else -> "仅验证与授权，暂不支持传输画面"
        }) { toggle(AssistPanel.Temporary) }
        if (panel == AssistPanel.Temporary || publicBusy) {
            PublicAssistSection(state = state, repository = repository, issuedCode = issuedCode)
        }
        if (log.isNotEmpty() || gateLog.isNotEmpty()) {
            ListRow("协助记录", if (panel == AssistPanel.History) "收起" else "查看最近连接与操作") {
                toggle(AssistPanel.History)
            }
            if (panel == AssistPanel.History) {
                (log + gateLog).distinct().takeLast(40).asReversed().forEach {
                    Text(it, style = MaterialTheme.typography.bodySmall, modifier = Modifier.padding(vertical = 4.dp))
                }
            }
        }
    }
    if (inviting != null && session?.state == "idle" && invite == null) {
        peers.firstOrNull { it.deviceId == inviting }?.let { target ->
            InviteControlDialog(target, repository, onDismiss = { inviting = null })
        }
    }
}

/**
 * 邀请控制确认:勾选预授权范围后发出邀请。查看屏幕恒开;
 * 操作默认开(邀请控制的本意),关掉即只邀请对方查看。
 */
@Composable
private fun InviteControlDialog(
    peer: PeerInfo,
    repository: EngineRepository,
    onDismiss: () -> Unit,
) {
    var grantInput by remember(peer.deviceId) { mutableStateOf(true) }
    var grantClipboard by remember(peer.deviceId) {
        mutableStateOf(repository.permClipboard)
    }
    var grantFile by remember(peer.deviceId) {
        mutableStateOf(repository.permFile)
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("邀请对方帮我") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(
                    "分享我的屏幕,邀请「${peer.displayName}」" +
                        if (grantInput) "操作本机。" else "查看本机屏幕。",
                )
                Text(
                    "10 分钟内自动接受这台设备的申请，权限以本次勾选为限。共享屏幕仍需你在系统弹窗中确认。",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                SettingsSwitchRow(
                    title = "查看屏幕",
                    subtitle = "对方能看到你的屏幕(邀请控制必开)",
                    checked = true,
                    enabled = false,
                    onCheckedChange = {},
                )
                SettingsSwitchRow(
                    title = "允许对方操作",
                    subtitle = "点按、滑动与按键(需无障碍服务已开启)",
                    checked = grantInput,
                    onCheckedChange = { grantInput = it },
                )
                SettingsSwitchRow(
                    title = "同步剪贴板",
                    subtitle = "允许对方发送剪贴板文本",
                    checked = grantClipboard,
                    onCheckedChange = { grantClipboard = it },
                )
                SettingsSwitchRow(
                    title = "传输文件",
                    subtitle = "对方可向本机传文件",
                    checked = grantFile,
                    onCheckedChange = { grantFile = it },
                )
            }
        },
        confirmButton = {
            Button(onClick = {
                repository.remoteInviteControl(
                    peer,
                    grantInput = grantInput,
                    grantClipboard = grantClipboard,
                    grantFile = grantFile,
                )
                onDismiss()
            }) { Text("发出邀请") }
        },
        dismissButton = {
            OutlinedButton(onClick = onDismiss) { Text("取消") }
        },
    )
}

/** 公网临时协助区:开启发码/刷新验证码/关闭 + 用 ID+码申请。 */
@Composable
private fun PublicAssistSection(
    issuedCode: androidx.compose.runtime.MutableState<String?>,
    state: EngineState,
    repository: EngineRepository,
) {
    val ready = state as? EngineState.Ready
    val pub = ready?.publicRemote
    var code by issuedCode
    var error by remember { mutableStateOf<String?>(null) }
    var targetId by remember { mutableStateOf("") }
    var targetCode by remember { mutableStateOf("") }

    if (ready == null) {
        EmptyState("引擎就绪后可开启临时协助")
        return
    }
    Text(
        "临时连接可用 9 位 ID 和一次性验证码申请授权，暂不传输实时画面。需要看屏时请先配对。",
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    if (pub != null && pub.publicId.isNotEmpty()) {
        ListRow("本机协助 ID", pub.publicId)
    }
    if (pub != null && pub.codeIssued) {
        ListRow(
            "状态",
            when (pub.hostState) {
                "waiting" -> "等待对方申请" +
                    if (pub.aliasConnected) "(中转已连接)" else "(中转未连接)"
                "incoming" -> "有临时协助申请待确认"
                "active" -> "临时协助进行中"
                else -> pub.hostState
            },
        )
        code?.let { ListRow("一次性验证码", it) }
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(onClick = {
                repository.publicIssueCode { newCode, err ->
                    code = newCode
                    error = err
                }
            }) { Text("刷新验证码") }
            OutlinedButton(onClick = {
                code = null
                repository.publicDisable()
            }) { Text("关闭临时协助") }
        }
        if (pub.hostState == "incoming") {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Button(onClick = { repository.publicRespond(true) }) {
                    Text("接受临时协助")
                }
                OutlinedButton(onClick = { repository.publicRespond(false) }) {
                    Text("拒绝")
                }
            }
        }
        if (pub.hostState == "active") {
            Text(
                "临时协助画面不可用:WebRTC 信令需配对会话," +
                    "且已取消 JPEG 回退",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
            )
            OutlinedButton(onClick = { repository.publicEnd() }) {
                Text("结束临时协助")
            }
        }
    } else {
        Button(onClick = {
            repository.publicEnable { _, newCode, err ->
                code = newCode
                error = err
            }
        }) { Text("开启临时协助") }
    }
    error?.let {
        Text(it, color = MaterialTheme.colorScheme.error,
            style = MaterialTheme.typography.bodySmall)
    }

    SectionTitle("申请临时协助")
    Row(
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OutlinedTextField(
            value = targetId,
            onValueChange = { targetId = it },
            label = { Text("对方 9 位 ID") },
            singleLine = true,
            modifier = Modifier.weight(1f),
        )
        OutlinedTextField(
            value = targetCode,
            onValueChange = { targetCode = it },
            label = { Text("验证码") },
            singleLine = true,
            modifier = Modifier.weight(0.7f),
        )
    }
    OutlinedButton(
        onClick = { repository.publicRequest(targetId, targetCode) },
        enabled = targetId.isNotBlank() && targetCode.isNotBlank(),
    ) { Text("申请临时协助") }
}

// ---------------------------------------------------------------- 设置

@Composable
fun SettingsScreen(
    state: EngineState,
    repository: EngineRepository,
    skin: Skin,
    onSkinChange: (Skin) -> Unit,
    onNotice: (String) -> Unit,
) {
    val applied by repository.transportSettings.collectAsState()
    var draft by remember(applied) { mutableStateOf(applied) }
    var applyNotice by remember { mutableStateOf<String?>(null) }
    var applying by remember { mutableStateOf(false) }

    PageColumn {
        PageHeader(Icons.Outlined.Settings, "设置", "身份、网络与备份")

        SectionTitle("身份")
        when (state) {
            is EngineState.Ready -> {
                ListRow(state.self.deviceName, state.self.deviceModel)
                ListRow("设备 ID", shortId(state.self.deviceId))
                ListRow("证书指纹", shortFingerprint(state.self.fingerprint))
                if (state.self.dataDir.isNotEmpty()) {
                    ListRow("数据目录", state.self.dataDir)
                }
                ListRow(
                    "文件保险库",
                    if (state.self.vaultEnabled) {
                        "已开启(新接收文件加密存放)"
                    } else {
                        "未开启(接收文件明文原名,可直接打开)"
                    },
                )
                ListRow("已配对设备", "${state.peers.size} 台")
                ListRow("内核 ABI", "v${state.self.abiVersion}")
                Text(
                    "身份私钥只存在本机,换机靠加密备份迁移;安全码与配对对象有关,在设备详情内核对",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            EngineState.Loading -> EmptyState("引擎启动中…")
            is EngineState.Failed -> EmptyState("引擎未启动")
        }

        SectionTitle("网络与中转")
        when (state) {
            is EngineState.Ready -> {
                ListRow(
                    "传输状态",
                    when {
                        !applied.enabled -> "已关闭"
                        state.transport.running -> "运行中"
                        else -> "未运行"
                    },
                )
                ListRow(
                    "当前生效",
                    applied.normalizedRendezvousUrl.ifEmpty { "未配置中转(仅局域网直连)" },
                )
                ListRow(
                    "中继连接",
                    when {
                        applied.normalizedRendezvousUrl.isEmpty() -> "未启用"
                        state.transport.rendezvousConnected -> "已连接"
                        else -> "未连接(内核自动重连中)"
                    },
                )
                ListRow("在线设备", "${state.transport.onlinePeerIds.size} 台")
                state.transport.discoveryPort?.let { port ->
                    ListRow("发现端口", "$port")
                }
            }
            EngineState.Loading -> EmptyState("引擎启动中…")
            is EngineState.Failed -> EmptyState("引擎未启动,传输状态不可用")
        }
        SettingsSwitchRow(
            title = "启用传输(局域网直连 + 中转)",
            subtitle = "关闭后设备不在线,消息只能等重新开启后补投",
            checked = draft.enabled,
            onCheckedChange = { draft = draft.copy(enabled = it) },
        )
        SettingsSwitchRow(
            title = "局域网发现",
            subtitle = "UDP 组播宣告与监听,发现同一网络内的设备",
            checked = draft.discoveryEnabled,
            enabled = draft.enabled,
            onCheckedChange = { draft = draft.copy(discoveryEnabled = it) },
        )
        OutlinedTextField(
            value = draft.rendezvousUrl,
            onValueChange = { draft = draft.copy(rendezvousUrl = it) },
            label = { Text("中转 URL(wss://…,可空)") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
        )
        Text(
            "中转 URL 留空则只走局域网直连;填了之后不在同一网络时经中转送达与离线补投。保存后重启引擎生效。",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        SettingsSwitchRow(
            title = "文件保险库(接收文件加密存放)",
            subtitle = "默认关:接收文件以明文原名存放可直接打开;" +
                "开启后新接收文件加密为 .llenc,旧加密文件可在" +
                "文件详情一键解密导出。保存后重启引擎生效",
            checked = draft.encryptFilesAtRest,
            onCheckedChange = { draft = draft.copy(encryptFilesAtRest = it) },
        )
        SettingsSwitchRow(
            title = "后台保活",
            subtitle = "前台服务 + 组播锁,保证后台局域网发现与消息到达(常驻通知)",
            checked = draft.keepAliveInBackground,
            enabled = draft.enabled,
            onCheckedChange = { draft = draft.copy(keepAliveInBackground = it) },
        )
        Button(
            onClick = {
                applying = true
                applyNotice = null
                repository.applyTransportSettings(draft) { error ->
                    applying = false
                    applyNotice = error ?: "已保存,引擎已按新配置重启"
                }
            },
            enabled = !applying && draft != applied,
            modifier = Modifier.padding(vertical = 8.dp),
        ) { Text(if (applying) "应用中…" else "保存并重启引擎") }
        applyNotice?.let {
            Text(it, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }

        SectionTitle("皮肤(只染氛围)")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Skin.entries.forEach { option ->
                if (option == skin) {
                    Button(onClick = { onSkinChange(option) }) { Text(option.label) }
                } else {
                    OutlinedButton(onClick = { onSkinChange(option) }) { Text(option.label) }
                }
            }
        }

        SectionTitle("备份与迁移")
        BackupSection(repository = repository, onNotice = onNotice)

        SectionTitle("通知")
        NotificationSection(onNotice = onNotice)

        SectionTitle("更多")
        var showLocalApi by remember { mutableStateOf(false) }
        var showAbout by remember { mutableStateOf(false) }
        ListRow("本地 API", "机器人与自动化接口") { showLocalApi = true }
        ListRow("关于", "LittleLaw 原生版(Compose + Rust 内核)") {
            showAbout = true
        }
        if (showLocalApi) {
            AlertDialog(
                onDismissRequest = { showLocalApi = false },
                title = { Text("本地 API") },
                text = {
                    Text(
                        "内核尚未提供本地 API / 机器人接口(facade 无 " +
                            "localApi.* 方法),此入口暂不可用。" +
                            "接入后将在此管理访问令牌与开关,默认关闭。",
                    )
                },
                confirmButton = {
                    TextButton(onClick = { showLocalApi = false }) {
                        Text("知道了")
                    }
                },
            )
        }
        if (showAbout) {
            val ready = state as? EngineState.Ready
            AlertDialog(
                onDismissRequest = { showAbout = false },
                title = { Text("关于 LittleLaw") },
                text = {
                    Text(
                        "原生版:Jetpack Compose + Rust 内核(llcore)。\n" +
                            "版本 ${BuildConfig.VERSION_NAME}" +
                            (ready?.let { " · 内核 ABI v${it.self.abiVersion}" }
                                ?: "") +
                            "\n数据只存在你的设备上,消息端到端加密。",
                    )
                },
                confirmButton = {
                    TextButton(onClick = { showAbout = false }) {
                        Text("关闭")
                    }
                },
            )
        }
    }
}

/** 备份导出/恢复:口令加密 LLBK,与现版同格式;SAF 选文件。 */
@Composable
private fun BackupSection(
    repository: EngineRepository,
    onNotice: (String) -> Unit,
) {
    val context = LocalContext.current
    var exportPass by remember { mutableStateOf("") }
    var restorePass by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var pendingExport by remember { mutableStateOf<ByteArray?>(null) }
    var confirmRestore by remember { mutableStateOf<ByteArray?>(null) }

    val createDocument = rememberLauncherForActivityResult(
        ActivityResultContracts.CreateDocument("application/octet-stream"),
    ) { uri: Uri? ->
        val bytes = pendingExport
        pendingExport = null
        if (uri == null || bytes == null) return@rememberLauncherForActivityResult
        val ok = runCatching {
            context.contentResolver.openOutputStream(uri)?.use {
                it.write(bytes)
            } ?: throw IllegalStateException("无法打开保存位置")
        }
        onNotice(
            if (ok.isSuccess) "备份已保存,请妥善保管口令"
            else "保存备份失败:${ok.exceptionOrNull()?.message}",
        )
    }
    val openDocument = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenDocument(),
    ) { uri: Uri? ->
        if (uri == null) return@rememberLauncherForActivityResult
        val bytes = runCatching {
            context.contentResolver.openInputStream(uri)?.use {
                it.readBytes()
            }
        }.getOrNull()
        if (bytes == null) {
            onNotice("备份文件读取失败")
        } else {
            confirmRestore = bytes
        }
    }

    Text(
        "备份含身份与消息库,口令加密(LLBK);导出/恢复时连接短暂中断。" +
            "恢复会覆盖本机身份与消息,请确认口令无误。",
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    OutlinedTextField(
        value = exportPass,
        onValueChange = { exportPass = it },
        label = { Text("备份口令(至少 6 字符)") },
        singleLine = true,
        visualTransformation =
            androidx.compose.ui.text.input.PasswordVisualTransformation(),
        modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
    )
    Button(
        onClick = {
            busy = true
            repository.exportBackup(exportPass) { bytes, error ->
                busy = false
                if (error != null) {
                    onNotice(error)
                } else if (bytes != null) {
                    pendingExport = bytes
                    val ts = java.text.SimpleDateFormat(
                        "yyyyMMdd-HHmm", Locale.US,
                    ).format(Date())
                    createDocument.launch("littlelaw-backup-$ts.llbk")
                }
            }
        },
        enabled = !busy && exportPass.length >= 6,
    ) { Text(if (busy) "处理中…" else "导出加密备份") }

    OutlinedTextField(
        value = restorePass,
        onValueChange = { restorePass = it },
        label = { Text("恢复口令") },
        singleLine = true,
        visualTransformation =
            androidx.compose.ui.text.input.PasswordVisualTransformation(),
        modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
    )
    OutlinedButton(
        onClick = { openDocument.launch(arrayOf("*/*")) },
        enabled = !busy && restorePass.isNotEmpty(),
    ) { Text("选择备份文件恢复") }

    confirmRestore?.let { bytes ->
        AlertDialog(
            onDismissRequest = { confirmRestore = null },
            title = { Text("恢复备份") },
            text = {
                Text(
                    "恢复将覆盖本机身份与消息库,现有配对关系以备份为准。" +
                        "确定继续?",
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    confirmRestore = null
                    busy = true
                    repository.restoreBackup(bytes, restorePass) { error ->
                        busy = false
                        onNotice(error ?: "备份已恢复,引擎已重启")
                    }
                }) { Text("确定恢复") }
            },
            dismissButton = {
                TextButton(onClick = { confirmRestore = null }) {
                    Text("取消")
                }
            },
        )
    }
}

/** 通知开关:持久化 + 系统权限申请/跳转。 */
@Composable
private fun NotificationSection(onNotice: (String) -> Unit) {
    val context = LocalContext.current
    var messageOn by remember {
        mutableStateOf(
            dev.littlelaw.android.core.NotificationPrefs.isEnabled(
                context, dev.littlelaw.android.core.NotificationPrefs.KEY_MESSAGE,
            ),
        )
    }
    var pairOn by remember {
        mutableStateOf(
            dev.littlelaw.android.core.NotificationPrefs.isEnabled(
                context, dev.littlelaw.android.core.NotificationPrefs.KEY_PAIR,
            ),
        )
    }
    var remoteOn by remember {
        mutableStateOf(
            dev.littlelaw.android.core.NotificationPrefs.isEnabled(
                context, dev.littlelaw.android.core.NotificationPrefs.KEY_REMOTE,
            ),
        )
    }
    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        if (!granted) {
            onNotice("通知权限未开启,后台提醒不会弹出;可在系统设置中开启")
        }
    }
    fun ensurePermission() {
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            val granted = androidx.core.content.ContextCompat
                .checkSelfPermission(
                    context, android.Manifest.permission.POST_NOTIFICATIONS,
                ) == android.content.pm.PackageManager.PERMISSION_GRANTED
            if (!granted) {
                permissionLauncher.launch(
                    android.Manifest.permission.POST_NOTIFICATIONS,
                )
            }
        }
    }
    SettingsSwitchRow(
        title = "新消息通知",
        subtitle = "后台收到消息时提醒(前台不弹)",
        checked = messageOn,
        onCheckedChange = {
            messageOn = it
            dev.littlelaw.android.core.NotificationPrefs.setEnabled(
                context,
                dev.littlelaw.android.core.NotificationPrefs.KEY_MESSAGE, it,
            )
            if (it) ensurePermission()
        },
    )
    SettingsSwitchRow(
        title = "配对请求通知",
        subtitle = "有人请求配对时提醒",
        checked = pairOn,
        onCheckedChange = {
            pairOn = it
            dev.littlelaw.android.core.NotificationPrefs.setEnabled(
                context,
                dev.littlelaw.android.core.NotificationPrefs.KEY_PAIR, it,
            )
            if (it) ensurePermission()
        },
    )
    SettingsSwitchRow(
        title = "协助请求通知",
        subtitle = "有人请求查看/控制屏幕时提醒",
        checked = remoteOn,
        onCheckedChange = {
            remoteOn = it
            dev.littlelaw.android.core.NotificationPrefs.setEnabled(
                context,
                dev.littlelaw.android.core.NotificationPrefs.KEY_REMOTE, it,
            )
            if (it) ensurePermission()
        },
    )
    ListRow("系统通知设置", "在系统设置中管理 LittleLaw 通知权限") {
        val intent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
        runCatching { context.startActivity(intent) }
            .onFailure { onNotice("无法打开系统通知设置:${it.message}") }
    }
}

@Composable
private fun SettingsSwitchRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    enabled: Boolean = true,
    onCheckedChange: (Boolean) -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp),
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surface.copy(alpha = 0.92f)),
        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
    ) {
        Row(Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically) {
            IconTile(when {
                "剪贴板" in title -> Icons.Outlined.ContentPaste
                "文件" in title -> Icons.Outlined.FolderOpen
                "屏幕" in title -> Icons.Outlined.ScreenShare
                "操作" in title -> Icons.Outlined.Mouse
                "通知" in title || "提醒" in title -> Icons.Outlined.Notifications
                "保活" in title -> Icons.Outlined.Hub
                "发现" in title -> Icons.Outlined.Wifi
                else -> Icons.Outlined.Settings
            }, seed = title)
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Text(title, style = MaterialTheme.typography.bodyLarge,
                    fontWeight = FontWeight.Medium)
                Text(subtitle, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Switch(checked = checked, onCheckedChange = onCheckedChange, enabled = enabled)
        }
    }
}
