package dev.littlelaw.android.ui

import android.app.Activity
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material.icons.outlined.SupportAgent
import androidx.compose.material.icons.outlined.UploadFile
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
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.core.EngineState
import dev.littlelaw.android.core.TransportSettings
import dev.littlelaw.android.remote.RemoteAccessibilityService
import dev.littlelaw.android.remote.RemoteGate
import dev.littlelaw.android.remote.RemoteSessionController
import dev.littlelaw.android.remote.ScreenCaptureService
import dev.littlelaw.android.ui.theme.LocalSkinAmbience
import dev.littlelaw.android.ui.theme.Skin

/**
 * 六个一级页面(方案 §3.1 原创 IA):工作台/设备/消息/文件/协助/设置。
 * 骨架阶段:真实数据只接引擎只读快照(身份/已配对/发现),
 * 其余为空状态+动作入口;空状态无大图标,只有文字与动作。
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
    return "$relay · 在线 ${state.transport.onlinePeerIds.size} 台"
}

// ---------------------------------------------------------------- 工作台

@Composable
fun WorkbenchScreen(
    state: EngineState,
    transportSettings: TransportSettings,
    onOpenAssist: () -> Unit,
    onOpenDevices: () -> Unit,
    onStubAction: (String) -> Unit,
) {
    val ambience = LocalSkinAmbience.current
    PageColumn {
        // 个人卡:皮肤只染这里的氛围;含扫一扫入口。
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
                                "ID ${shortId(state.self.deviceId)} · 安全码 ${state.self.fingerprint.take(8)}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            // 在线/中继状态:运行状态认 engine.info,
                            // 是否配置中转认持久化配置。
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
                // 线性图标、无背景、不跟皮肤变色。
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

        SectionTitle("待处理")
        EmptyState("没有待处理的配对请求、远控申请或传输任务")

        SectionTitle("快捷动作")
        // 只排一排,不重复入口。
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            QuickAction(Icons.Outlined.QrCodeScanner, "扫码配对") { onStubAction("扫码配对") }
            QuickAction(Icons.Outlined.UploadFile, "发文件") { onStubAction("发文件") }
            QuickAction(Icons.Outlined.ContentPaste, "剪贴板") { onStubAction("剪贴板同步") }
            QuickAction(Icons.Outlined.SupportAgent, "申请协助", onOpenAssist)
        }

        SectionTitle("我的设备")
        when (state) {
            is EngineState.Ready -> {
                val others = state.peers.filter { !it.isSelf }
                if (others.isEmpty() && state.discovered.isEmpty()) {
                    EmptyState("还没有已配对设备", "去设备页添加", onOpenDevices)
                } else {
                    others.forEach { peer ->
                        ListRow(peer.deviceName, "${peer.platform} · 已配对")
                    }
                    state.discovered.forEach { device ->
                        ListRow(device.deviceName, "${device.host}:${device.port} · 局域网发现")
                    }
                }
            }
            else -> EmptyState("引擎就绪后显示设备全景")
        }

        SectionTitle("最近协作")
        EmptyState("最近传过文件、同步过剪贴板或协助过的设备会显示在这里")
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

// ---------------------------------------------------------------- 设备

@Composable
fun DevicesScreen(
    state: EngineState,
    onOpenAssist: () -> Unit,
    onStubAction: (String) -> Unit,
) {
    PageColumn {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("设备", style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold)
            OutlinedButton(onClick = { onStubAction("添加设备") }) { Text("添加设备") }
        }
        Text(
            "发消息、传文件、剪贴板、远程协助都在设备面板内完成",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )

        SectionTitle("已配对")
        when (state) {
            is EngineState.Ready -> {
                val others = state.peers.filter { !it.isSelf }
                if (others.isEmpty()) {
                    EmptyState("还没有已配对设备", "扫码配对") { onStubAction("扫码配对") }
                } else {
                    others.forEach { peer ->
                        ListRow(peer.deviceName, "${peer.platform} · ID ${shortId(peer.deviceId)}") {
                            onStubAction("设备面板:${peer.deviceName}")
                        }
                    }
                }
                SectionTitle("局域网发现")
                if (state.discovered.isEmpty()) {
                    EmptyState("未发现局域网设备(确认对方已开启传输且在同一网络)")
                } else {
                    state.discovered.forEach { device ->
                        ListRow(device.deviceName, "${device.host}:${device.port}")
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

// ---------------------------------------------------------------- 消息

@Composable
fun MessagesScreen(onStubAction: (String) -> Unit) {
    PageColumn {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("消息", style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold)
            OutlinedButton(onClick = { onStubAction("新建群聊") }) { Text("新建群聊") }
        }
        // 会话列表接 store.conversationSummaries;骨架阶段为空状态。
        // 不做全部/私聊/群聊/未读文件夹标签(减法)。
        EmptyState("还没有会话,去设备页选一台设备发消息")
    }
}

// ---------------------------------------------------------------- 文件

@Composable
fun FilesScreen(onStubAction: (String) -> Unit) {
    PageColumn {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("文件", style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold)
            OutlinedButton(onClick = { onStubAction("发送文件") }) { Text("发送文件") }
        }
        SectionTitle("传输任务")
        EmptyState("没有进行中的传输")
        SectionTitle("已收文件")
        EmptyState("收到的文件会显示在这里,可按设备筛选与清理存储")
        SectionTitle("剪贴板历史")
        EmptyState("与已配对设备同步的剪贴板内容会显示在这里")
    }
}

// ---------------------------------------------------------------- 协助

@Composable
fun AssistScreen(state: EngineState, onBack: () -> Unit) {
    val context = LocalContext.current
    val gateState by RemoteSessionController.state.collectAsState()
    var notice by remember { mutableStateOf<String?>(null) }

    // MediaProjection 系统授权:每次会话单独弹窗,结果一次性使用。
    val captureLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        val data = result.data
        if (result.resultCode == Activity.RESULT_OK && data != null) {
            val peerName = (gateState as? RemoteGate.State.Active)?.peer?.deviceName
                ?: "本机自检"
            ScreenCaptureService.start(context, result.resultCode, data, peerName)
            notice = "截屏已启动,常驻通知中可一键断开"
        } else {
            notice = "你取消了截屏授权,远控画面未启动"
            RemoteSessionController.disconnect(context, "用户取消截屏授权")
        }
    }

    PageColumn {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("‹ 返回", modifier = Modifier.clickable(onClick = onBack).padding(end = 12.dp),
                color = MaterialTheme.colorScheme.primary)
            Text("远程协助", style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold)
        }
        Text(
            "仅已配对设备可申请;每次会话单独授权;被控期间常驻指示,可一键断开",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(top = 4.dp),
        )

        // 常驻指示(应用内):会话进行中醒目展示 + 一键断开。
        when (val s = gateState) {
            is RemoteGate.State.Pending -> {
                SectionTitle("待批准申请")
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("${s.peer.deviceName} 请求控制本机",
                            style = MaterialTheme.typography.titleMedium)
                        Text("安全码 ${s.peer.fingerprint.take(8)} · 请与对方口头核对后再批准",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant)
                        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            Button(onClick = {
                                when (val r = RemoteSessionController.approve()) {
                                    is RemoteGate.Result.Rejected -> notice = r.detail
                                    RemoteGate.Result.Ok -> {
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
            is RemoteGate.State.Active -> {
                SectionTitle("进行中")
                Card(
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.errorContainer,
                    ),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("${s.peer.deviceName} 正在查看并操作本机",
                            style = MaterialTheme.typography.titleMedium,
                            color = MaterialTheme.colorScheme.onErrorContainer)
                        Button(onClick = {
                            RemoteSessionController.disconnect(context)
                            notice = "已断开远程协助"
                        }) { Text("一键断开") }
                    }
                }
            }
            RemoteGate.State.Idle -> {
                SectionTitle("当前状态")
                EmptyState("没有进行中的协助会话")
            }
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
            // 本机自检入口:用户主动发起自己的截屏通路验证。
            // 正式远控由批准流程触发,不经此入口。
            val manager = context.getSystemService(MediaProjectionManager::class.java)
            if (manager == null) notice = "系统不支持截屏(MediaProjectionManager 不可用)"
            else captureLauncher.launch(manager.createScreenCaptureIntent())
        }

        SectionTitle("无人值守")
        var unattended by remember { mutableStateOf(RemoteSessionController.gate.unattendedEnabled) }
        Row(
            modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text("允许无人值守接入", style = MaterialTheme.typography.bodyLarge)
                Text("默认关;开启后仍须独立密码校验,骨架阶段密码设置未接",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Switch(checked = unattended, onCheckedChange = {
                unattended = it
                RemoteSessionController.gate.unattendedEnabled = it
            })
        }

        SectionTitle("协助记录")
        val log = RemoteSessionController.gate.operationLog
        if (log.isEmpty()) EmptyState("申请、批准、断开与注入记录会显示在这里")
        else log.takeLast(20).forEach {
            Text(it, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(vertical = 2.dp))
        }

        if (state is EngineState.Failed) {
            Spacer(Modifier.height(12.dp))
            Text("引擎未启动:远控信令不可用,本页仅本机骨架自检",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error)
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
    // transport 编辑草稿:点「保存并重启引擎」才落盘生效,
    // 避免打字打一半就重建引擎。生效配置变化时同步草稿。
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
                ListRow("安全码(指纹)", state.self.fingerprint.take(16) + "…")
                ListRow("内核 ABI", "v${state.self.abiVersion}")
            }
            EngineState.Loading -> EmptyState("引擎启动中…")
            is EngineState.Failed -> EmptyState("引擎未启动")
        }

        SectionTitle("网络与中转")
        // 运行状态只认 engine.info 的 transport 字段,
        // 配置开了但节点没跑起来时如实显示「未运行」。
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
                    "中继连接",
                    when {
                        applied.normalizedRendezvousUrl.isEmpty() -> "未配置中转"
                        state.transport.rendezvousConnected -> "已连接"
                        else -> "未连接"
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
        ListRow("关于", "LittleLaw 原生版骨架(Compose + Rust 内核)") { onStubAction("关于") }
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
