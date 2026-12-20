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
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.ui.theme.LittleLawTheme
import dev.littlelaw.android.ui.theme.LocalSkinAmbience
import dev.littlelaw.android.ui.theme.Skin
import kotlinx.coroutines.launch

/**
 * 一级导航(方案 §3.1):底部 工作台/设备/消息/文件/设置;
 * 协助为一级入口但不占底栏,从工作台与设备页双入口进。
 * 图标线性、无背景、不跟皮肤变色;选中态只用中性色区分。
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
    var skinName by rememberSaveable { mutableStateOf(Skin.ORIGINAL.name) }
    val skin = Skin.valueOf(skinName)

    LittleLawTheme(skin = skin) {
        val state by repository.state.collectAsState()
        val transportSettings by repository.transportSettings.collectAsState()
        var destination by rememberSaveable { mutableStateOf(Destination.WORKBENCH) }
        val snackbar = remember { SnackbarHostState() }
        val scope = rememberCoroutineScope()
        // 骨架未接功能统一明确提示,不做假装可用的死按钮。
        val stub: (String) -> Unit = { feature ->
            scope.launch { snackbar.showSnackbar("「$feature」骨架阶段未接,见 native/android/README") }
        }
        val ambience = LocalSkinAmbience.current

        Scaffold(
            snackbarHost = { SnackbarHost(snackbar) },
            bottomBar = {
                NavigationBar {
                    Destination.entries.filter { it.inBottomBar }.forEach { dest ->
                        NavigationBarItem(
                            selected = destination == dest,
                            onClick = { destination = dest },
                            icon = {
                                dest.icon?.let {
                                    Icon(it, contentDescription = dest.label)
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
                when (destination) {
                    Destination.WORKBENCH -> WorkbenchScreen(
                        state = state,
                        transportSettings = transportSettings,
                        onOpenAssist = { destination = Destination.ASSIST },
                        onOpenDevices = { destination = Destination.DEVICES },
                        onStubAction = stub,
                    )
                    Destination.DEVICES -> DevicesScreen(
                        state = state,
                        onOpenAssist = { destination = Destination.ASSIST },
                        onStubAction = stub,
                    )
                    Destination.MESSAGES -> MessagesScreen(stub)
                    Destination.FILES -> FilesScreen(stub)
                    Destination.ASSIST -> AssistScreen(
                        state = state,
                        onBack = { destination = Destination.WORKBENCH },
                    )
                    Destination.SETTINGS -> SettingsScreen(
                        state = state,
                        repository = repository,
                        skin = skin,
                        onSkinChange = { skinName = it.name },
                        onStubAction = stub,
                    )
                }
            }
        }
    }
}
