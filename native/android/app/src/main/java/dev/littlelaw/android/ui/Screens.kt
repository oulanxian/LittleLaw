package dev.littlelaw.android.ui

import android.app.Activity
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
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
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
import dev.littlelaw.android.core.TransportSettings
import dev.littlelaw.android.remote.RemoteAccessibilityService
import dev.littlelaw.android.remote.RemoteSessionController
import dev.littlelaw.android.remote.ScreenCaptureService
import dev.littlelaw.android.ui.theme.LocalSkinAmbience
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
        Text(text, style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
        if (actionLabel != null && onAction != null) {
            OutlinedButton(onClick = onAction) { Text(actionLabel) }
        }
    }
}

@Composable
private fun SectionTitle(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.titleSmall,
        fontWeight = FontWeight.SemiBold,
        modifier = Modifier.padding(top = 20.dp, bottom = 8.dp),
    )
}

@Composable
private fun PageColumn(content: @Composable () -> Unit) {
    Column(
        modifier = Modifier.fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp, vertical = 12.dp),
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
    onStubAction: (String) -> Unit,
) {
    val ambience = LocalSkinAmbience.current
    PageColumn {
        Card(
            colors = CardDefaults.cardColors(containerColor = ambience.personalCard),
            shape = RoundedCornerShape(16.dp),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth().padding(16.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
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
                        .clickable { onStubAction("扫码配对") }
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
                            onOpenAssist,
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
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            QuickAction(Icons.Outlined.QrCodeScanner, "扫码配对") { onStubAction("扫码配对") }
            QuickAction(Icons.Outlined.UploadFile, "发文件", onOpenFiles)
            QuickAction(Icons.Outlined.ContentPaste, "剪贴板", onOpenDevices)
            QuickAction(Icons.Outlined.SupportAgent, "申请协助", onOpenAssist)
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
private fun QuickAction(icon: ImageVector, label: String, onClick: () -> Unit) {
    Column(
        horizontalAlignment = Alignment.CenterHorizontally,
        modifier = Modifier.clickable(onClick = onClick).padding(8.dp),
    ) {
        Icon(icon, contentDescription = label, modifier = Modifier.size(24.dp))
        Spacer(Modifier.height(4.dp))
        Text(label, style = MaterialTheme.typography.labelSmall)
    }
}

@Composable
private fun ListRow(title: String, subtitle: String, onClick: (() -> Unit)? = null) {
    Column(
        modifier = Modifier.fillMaxWidth()
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(vertical = 10.dp),
    ) {
        Text(title, style = MaterialTheme.typography.bodyLarge)
        Text(subtitle, style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.5f))
}

@Composable
private fun ConversationRow(
    item: ConversationItem,
    state: EngineState.Ready,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onClick)
            .padding(vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(item.name, style = MaterialTheme.typography.bodyLarge)
            Text(
                item.preview.ifEmpty { "还没有消息" },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
        Column(horizontalAlignment = Alignment.End) {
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
    HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.5f))
}

// ---------------------------------------------------------------- 设备

@Composable
fun DevicesScreen(
    state: EngineState,
    repository: EngineRepository,
    onOpenDevice: (PeerInfo) -> Unit,
    onOpenAssist: () -> Unit,
) {
    PageColumn {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("设备", style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold)
            OutlinedButton(onClick = { repository.rescanDiscovery() }) {
                Text("重新发现")
            }
        }
        Text(
            "发消息、传文件、剪贴板、远程协助都在设备面板内完成",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )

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

        SectionTitle("远程协助")
        ListRow("申请控制对方设备 / 管理被申请授权", "协助中心", onOpenAssist)
    }
}

@Composable
private fun PeerRow(peer: PeerInfo, onClick: () -> Unit) {
    Row(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onClick)
            .padding(vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(peer.displayName, style = MaterialTheme.typography.bodyLarge)
            val sub = listOf(
                peer.deviceModel.ifEmpty { peer.platform },
                if (peer.online) "" else "最近在线 ${formatRelativeMs(peer.lastSeenMs)}",
            ).filter { it.isNotEmpty() }.joinToString(" · ")
            Text(
                sub.ifEmpty { "已配对" },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Text(
            peer.linkText,
            style = MaterialTheme.typography.bodySmall,
            color = if (peer.online) {
                MaterialTheme.colorScheme.primary
            } else {
                MaterialTheme.colorScheme.onSurfaceVariant
            },
        )
    }
    HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.5f))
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
            Text("‹ 返回", modifier = Modifier.clickable(onClick = onBack)
                .padding(end = 12.dp),
                color = MaterialTheme.colorScheme.primary)
            Text(current.displayName, style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold)
        }

        SectionTitle("协作")
        if (conversation != null) {
            ListRow("发消息", "端到端加密") { onOpenChat(conversation) }
            ListRow("传文件", "在会话里选文件发送,直连优先") { onOpenChat(conversation) }
        }
        ListRow("同步剪贴板", "把本机剪贴板文本同步到这台设备") {
            repository.sendClipboard(
                current, clipboard.getText()?.text ?: "",
            )
        }
        ListRow("远程协助", "申请查看/控制") { onOpenAssist(current) }
        ListRow("语音通话", "媒体(WebRTC)未接")

        SectionTitle("连接详情")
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
    onOpenChat: (ConversationItem) -> Unit,
) {
    PageColumn {
        Text("消息", style = MaterialTheme.typography.titleLarge,
            fontWeight = FontWeight.SemiBold)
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
    var sending by remember(conversation.convId) { mutableStateOf(false) }
    val listState = rememberLazyListState()
    val ready = state as? EngineState.Ready
    // 会话摘要变化(新消息事件驱动 refresh)时重拉记录。
    val summaryStamp = ready?.conversations
        ?.firstOrNull { it.convId == conversation.convId }
        ?.let { "${it.atMs}-${it.unread}-${it.preview}" } ?: ""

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
            Text("‹ 返回", modifier = Modifier.clickable(onClick = onBack)
                .padding(end = 12.dp),
                color = MaterialTheme.colorScheme.primary)
            Text(conversation.name, style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.weight(1f))
            Text("端到端加密", style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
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
                MessageBubble(message, conversation, ready)
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth().padding(12.dp),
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
}

@Composable
private fun MessageBubble(
    message: ChatMessage,
    conversation: ConversationItem,
    ready: EngineState.Ready?,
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
                .widthIn(max = 320.dp)
                .background(
                    if (mine) {
                        ambience.ownBubble
                    } else {
                        MaterialTheme.colorScheme.surfaceVariant
                    },
                    RoundedCornerShape(14.dp),
                )
                .padding(horizontal = 12.dp, vertical = 9.dp),
        ) {
            if (message.isFileLike) {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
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
    if (progress != null && progress.size == 2 && progress[1] > 0 &&
        message.fileState != 3
    ) {
        meta += " · ${progress[0] * 100 / progress[1]}%"
    }
    return meta
}

// ---------------------------------------------------------------- 文件

@Composable
fun FilesScreen(state: EngineState) {
    var selected by remember { mutableStateOf<ChatMessage?>(null) }
    val current = selected?.let { sel ->
        (state as? EngineState.Ready)?.fileMessages
            ?.firstOrNull { it.msgId == sel.msgId } ?: sel
    }
    if (current != null && state is EngineState.Ready) {
        FileDetailScreen(current, state) { selected = null }
        return
    }
    PageColumn {
        Text("文件", style = MaterialTheme.typography.titleLarge,
            fontWeight = FontWeight.SemiBold)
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
                        FileRow(message, state) { selected = message }
                    }
                }
                SectionTitle("文件往来")
                if (state.fileMessages.isEmpty()) {
                    EmptyState("还没有文件往来,在会话里发送或接收文件后显示在这里")
                } else {
                    state.fileMessages.forEach { message ->
                        FileRow(message, state) { selected = message }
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
                        FileRow(message, state) { selected = message }
                    }
                }
            }
            EngineState.Loading -> EmptyState("引擎启动中…")
            is EngineState.Failed -> EmptyState("引擎未启动,无法读取文件")
        }
        SectionTitle("剪贴板历史")
        EmptyState("暂无剪贴板记录,本机未保存剪贴板历史;剪贴板只在已配对设备间加密同步")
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
    Row(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onClick)
            .padding(vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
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
            if (progress != null && progress.size == 2 && progress[1] > 0 &&
                message.fileState != 3
            ) {
                "${progress[0] * 100 / progress[1]}%"
            } else {
                formatTimeMs(message.createdAtMs)
            },
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    HorizontalDivider(color = MaterialTheme.colorScheme.outline.copy(alpha = 0.5f))
}

@Composable
private fun FileDetailScreen(
    message: ChatMessage,
    state: EngineState.Ready,
    onBack: () -> Unit,
) {
    PageColumn {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("‹ 返回", modifier = Modifier.clickable(onClick = onBack)
                .padding(end = 12.dp),
                color = MaterialTheme.colorScheme.primary)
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
        if (progress != null && progress.size == 2 && progress[1] > 0) {
            ListRow("进度", "${formatSize(progress[0])} / ${formatSize(progress[1])}")
        }
        if (message.filePath.isNotEmpty()) {
            ListRow("本机路径", message.filePath)
        } else {
            ListRow("本机路径", "文件本体不在本机(未下载或已清理)")
        }
    }
}

// ---------------------------------------------------------------- 协助

@Composable
fun AssistScreen(
    state: EngineState,
    repository: EngineRepository,
    targetPeer: PeerInfo?,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val gateState by RemoteSessionController.state.collectAsState()
    var notice by remember { mutableStateOf<String?>(null) }
    var permInput by remember { mutableStateOf(repository.permInput) }
    var permClipboard by remember { mutableStateOf(repository.permClipboard) }
    var permFile by remember { mutableStateOf(repository.permFile) }

    val captureLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val data = result.data
        if (result.resultCode == Activity.RESULT_OK && data != null) {
            val peerName = (gateState as? dev.littlelaw.android.remote.RemoteGate.State.Active)
                ?.peer?.deviceName ?: "本机自检"
            ScreenCaptureService.start(context, result.resultCode, data, peerName)
            notice = "截屏已启动,常驻通知中可一键断开"
        } else {
            notice = "你取消了截屏授权,远控画面未启动"
            RemoteSessionController.disconnect(context, "用户取消截屏授权")
        }
    }

    PageColumn {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("‹ 返回", modifier = Modifier.clickable(onClick = onBack)
                .padding(end = 12.dp),
                color = MaterialTheme.colorScheme.primary)
            Text("远程协助", style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold)
        }
        Text(
            "仅已配对设备可申请;每次会话单独授权;被控期间常驻指示,可一键断开。" +
                "信令经中转加密通道真路由,画面媒体未接,不显示假画面。",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(top = 4.dp),
        )

        // 待确认配对请求(弹窗之外也能处理,弹窗关掉不丢)。
        val ready = state as? EngineState.Ready
        SectionTitle("待确认请求")
        if (ready == null || ready.pendingPairRequests.isEmpty()) {
            EmptyState("暂无待确认的请求,有人请求配对或协助时会出现在这里")
        } else {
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

        // 申请协助(remote.request 真信令)。
        SectionTitle("申请协助")
        when {
            targetPeer != null -> {
                val current = ready?.peers
                    ?.firstOrNull { it.deviceId == targetPeer.deviceId } ?: targetPeer
                ListRow("目标设备", "${current.displayName} · ${current.linkText}")
                Button(
                    onClick = { repository.remoteRequest(current) },
                    enabled = ready?.remote?.state == "idle",
                ) { Text("申请查看对方屏幕") }
            }
            ready == null -> EmptyState("引擎就绪后可申请协助")
            ready.peers.isEmpty() ->
                EmptyState("还没有可协助的设备,先配对一台设备")
            else -> ready.peers.forEach { peer ->
                Row(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(peer.displayName,
                            style = MaterialTheme.typography.bodyLarge)
                        Text(peer.linkText,
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                    OutlinedButton(
                        onClick = { repository.remoteRequest(peer) },
                        enabled = ready.remote.state == "idle",
                    ) { Text("申请协助") }
                }
                HorizontalDivider(
                    color = MaterialTheme.colorScheme.outline.copy(alpha = 0.5f),
                )
            }
        }
        SettingsSwitchRow(
            title = "允许对方操作",
            subtitle = "鼠标与键盘(无障碍注入);关闭即仅查看",
            checked = permInput,
            onCheckedChange = {
                permInput = it
                repository.permInput = it
            },
        )
        SettingsSwitchRow(
            title = "同步剪贴板",
            subtitle = "协助期间双向同步",
            checked = permClipboard,
            onCheckedChange = {
                permClipboard = it
                repository.permClipboard = it
            },
        )
        SettingsSwitchRow(
            title = "传输文件",
            subtitle = "拖拽文件到对方设备",
            checked = permFile,
            onCheckedChange = {
                permFile = it
                repository.permFile = it
            },
        )

        // 远控会话(remote.state 真状态)。
        SectionTitle("远控会话")
        if (ready == null) {
            EmptyState("引擎未启动,远控信令不可用")
        } else {
            val remote = ready.remote
            val peerName = remote.peerId.takeIf { it.isNotEmpty() }
                ?.let { ready.peerName(it) } ?: ""
            ListRow(
                "状态",
                when (remote.state) {
                    "requesting" -> "等待 $peerName 授权"
                    "incoming" -> "${remote.pendingPeerName.ifEmpty { peerName }} 请求协助,待你授权"
                    "active" -> "与 $peerName 协助中"
                    else -> "未连接"
                },
            )
            if (remote.queuedSignals > 0) {
                ListRow(
                    "排队信令",
                    "${remote.queuedSignals} 条(中转连上后自动发出)",
                )
            }
            if (remote.state == "incoming" && remote.peerId.isNotEmpty()) {
                Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Button(onClick = {
                        repository.remoteRespond(remote.peerId, accept = true)
                    }) { Text("接受") }
                    OutlinedButton(onClick = {
                        repository.remoteRespond(remote.peerId, accept = false)
                    }) { Text("拒绝") }
                }
            }
            if (remote.state != "idle") {
                OutlinedButton(onClick = { repository.remoteEnd() }) {
                    Text(if (remote.state == "requesting") "取消申请" else "断开")
                }
            }
            Text(
                "画面未接:媒体(WebRTC/帧管线)尚未接入,不显示假画面。" +
                    "信令已通:申请经中转加密通道发出,结果见状态日志。",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }

        // 本机被控门控(壳侧第二道门 + 截屏/无障碍)。
        when (val s = gateState) {
            is dev.littlelaw.android.remote.RemoteGate.State.Pending -> {
                SectionTitle("待批准申请(本机门控)")
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("${s.peer.deviceName} 请求控制本机",
                            style = MaterialTheme.typography.titleMedium)
                        Text("安全码 ${s.peer.fingerprint.take(8)} · 请与对方口头核对后再批准",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant)
                        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            Button(onClick = {
                                when (val r = RemoteSessionController.approve()) {
                                    is dev.littlelaw.android.remote.RemoteGate.Result.Rejected ->
                                        notice = r.detail
                                    dev.littlelaw.android.remote.RemoteGate.Result.Ok -> {
                                        val manager = context.getSystemService(
                                            MediaProjectionManager::class.java,
                                        )
                                        if (manager == null) {
                                            notice = "系统不支持截屏(MediaProjectionManager 不可用)"
                                        } else {
                                            captureLauncher.launch(
                                                manager.createScreenCaptureIntent(),
                                            )
                                        }
                                    }
                                }
                            }) { Text("批准并共享屏幕") }
                            OutlinedButton(onClick = {
                                RemoteSessionController.deny()
                                notice = "已拒绝该申请"
                            }) { Text("拒绝") }
                        }
                    }
                }
            }
            is dev.littlelaw.android.remote.RemoteGate.State.Active -> {
                SectionTitle("进行中(本机门控)")
                Card(
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.errorContainer,
                    ),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("${s.peer.deviceName} 正在查看并操作本机",
                            style = MaterialTheme.typography.titleMedium,
                            color = MaterialTheme.colorScheme.onErrorContainer)
                        Button(onClick = {
                            RemoteSessionController.disconnect(context)
                            repository.remoteEnd()
                            notice = "已断开远程协助"
                        }) { Text("一键断开") }
                    }
                }
            }
            dev.littlelaw.android.remote.RemoteGate.State.Idle -> Unit
        }

        notice?.let {
            Text(it, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.primary,
                modifier = Modifier.padding(top = 8.dp))
        }
        ScreenCaptureService.lastError?.let {
            Text(it, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.padding(top = 4.dp))
        }

        SectionTitle("被控能力")
        ListRow(
            "无障碍控制(点/滑/按键)",
            if (RemoteAccessibilityService.isEnabled) "已开启"
            else "未开启,需在系统设置中手动开启",
        ) {
            context.startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
        }
        ListRow("屏幕共享", "每次会话经系统弹窗授权,不缓存授权") {
            val manager = context.getSystemService(MediaProjectionManager::class.java)
            if (manager == null) notice = "系统不支持截屏(MediaProjectionManager 不可用)"
            else captureLauncher.launch(manager.createScreenCaptureIntent())
        }

        SectionTitle("无人值守")
        var unattended by remember {
            mutableStateOf(RemoteSessionController.gate.unattendedEnabled)
        }
        Row(
            modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("允许无人值守接入", style = MaterialTheme.typography.bodyLarge)
                Text("默认关;开启后仍须独立密码校验,密码设置未接",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Switch(checked = unattended, onCheckedChange = {
                unattended = it
                RemoteSessionController.gate.unattendedEnabled = it
            })
        }

        SectionTitle("协助状态日志")
        val log = ready?.remoteLog ?: emptyList()
        if (log.isEmpty()) {
            EmptyState("暂无日志,发起或接受协助后这里记录信令结果")
        } else {
            log.forEach {
                Text(it, style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(vertical = 2.dp))
            }
        }

        SectionTitle("协助记录")
        val gateLog = RemoteSessionController.gate.operationLog
        if (gateLog.isEmpty()) EmptyState("申请、批准、断开与注入记录会显示在这里")
        else gateLog.takeLast(20).forEach {
            Text(it, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(vertical = 2.dp))
        }
    }
}

// ---------------------------------------------------------------- 设置

@Composable
fun SettingsScreen(
    state: EngineState,
    repository: EngineRepository,
    skin: Skin,
    onSkinChange: (Skin) -> Unit,
    onStubAction: (String) -> Unit,
) {
    val applied by repository.transportSettings.collectAsState()
    var draft by remember(applied) { mutableStateOf(applied) }
    var applyNotice by remember { mutableStateOf<String?>(null) }
    var applying by remember { mutableStateOf(false) }

    PageColumn {
        Text("设置", style = MaterialTheme.typography.titleLarge,
            fontWeight = FontWeight.SemiBold)

        SectionTitle("身份")
        when (state) {
            is EngineState.Ready -> {
                ListRow(state.self.deviceName, state.self.deviceModel)
                ListRow("设备 ID", shortId(state.self.deviceId))
                ListRow("证书指纹", shortFingerprint(state.self.fingerprint))
                if (state.self.dataDir.isNotEmpty()) {
                    ListRow("数据目录", state.self.dataDir)
                }
                ListRow("文件保险库", if (state.self.vaultEnabled) "已开启" else "未开启")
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

        SectionTitle("数据")
        ListRow("备份与迁移", "加密备份导出/导入,换机迁移") { onStubAction("备份与迁移") }
        ListRow("通知", "消息与协助申请提醒") { onStubAction("通知设置") }
        ListRow("本地 API", "机器人与自动化接口") { onStubAction("本地 API") }
        ListRow("关于", "LittleLaw 原生版(Compose + Rust 内核)") { onStubAction("关于") }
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
    Row(
        modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.bodyLarge)
            Text(subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Switch(checked = checked, onCheckedChange = onCheckedChange, enabled = enabled)
    }
}
