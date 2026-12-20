package dev.littlelaw.android.ui

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaMetadataRetriever
import android.widget.MediaController
import android.widget.VideoView
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import dev.littlelaw.android.core.ChatMessage
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.core.EngineState
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** 图片/视频消息(kind 1/3,或扩展名命中)。 */
internal fun ChatMessage.isMedia(): Boolean {
    if (kind == 1 || kind == 3) return true
    val ext = fileName.substringAfterLast('.', "").lowercase()
    return ext in setOf(
        "jpg", "jpeg", "png", "gif", "webp", "bmp", "heic",
        "mp4", "mov", "mkv", "webm", "avi", "m4v",
    )
}

internal fun ChatMessage.isVideoMedia(): Boolean {
    if (kind == 3) return true
    val ext = fileName.substringAfterLast('.', "").lowercase()
    return ext in setOf("mp4", "mov", "mkv", "webm", "avi", "m4v")
}

/** 旧保险库加密文件(.llenc):需解密导出后才能打开/预览。 */
internal fun ChatMessage.isVaultEncrypted(): Boolean =
    filePath.endsWith(".llenc")

private fun localFile(message: ChatMessage): File? =
    message.filePath.takeIf { it.isNotEmpty() }
        ?.let { File(it) }?.takeIf { it.isFile }

/** 明文原文件(加密文件返回 null,走解密导出)。 */
private fun plainFile(message: ChatMessage): File? =
    if (message.isVaultEncrypted()) null else localFile(message)

/**
 * 解码缓存:高清图左右滑动来回切不再重复解码卡顿。
 * 上限取可用内存 1/8,按 Bitmap 字节数计费 LRU 淘汰。
 */
private object BitmapCache {
    private val cache = object : android.util.LruCache<String, Bitmap>(
        (Runtime.getRuntime().maxMemory() / 8).toInt().coerceAtLeast(8 * 1024 * 1024),
    ) {
        override fun sizeOf(key: String, value: Bitmap): Int =
            value.byteCount.coerceAtLeast(1)
    }

    fun get(key: String): Bitmap? = cache.get(key)
    fun put(key: String, bitmap: Bitmap) { cache.put(key, bitmap) }
}

private fun cacheKey(file: File, maxDim: Int): String =
    "${file.absolutePath}|${file.lastModified()}|${file.length()}|$maxDim"

/**
 * 降采样解码到显示尺寸:inSampleSize 先砍到 2 倍以内,
 * 再精确缩放到 maxDim,高清原图不全尺寸进内存/上屏。
 * 结果进 [BitmapCache];须在后台线程调用。
 */
private fun decodeSampled(path: String, maxDim: Int): Bitmap? {
    val file = File(path)
    val key = cacheKey(file, maxDim)
    BitmapCache.get(key)?.let { return it }
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    while (bounds.outWidth / (sample * 2) >= maxDim ||
        bounds.outHeight / (sample * 2) >= maxDim
    ) {
        sample *= 2
    }
    val decoded = BitmapFactory.decodeFile(
        path,
        BitmapFactory.Options().apply {
            inSampleSize = sample
            inPreferredConfig = Bitmap.Config.ARGB_8888
        },
    ) ?: return null
    val longest = maxOf(decoded.width, decoded.height)
    val result = if (longest > maxDim) {
        val ratio = maxDim.toFloat() / longest
        Bitmap.createScaledBitmap(
            decoded,
            (decoded.width * ratio).toInt().coerceAtLeast(1),
            (decoded.height * ratio).toInt().coerceAtLeast(1),
            true,
        ).also { if (it !== decoded) decoded.recycle() }
    } else {
        decoded
    }
    BitmapCache.put(key, result)
    return result
}

private fun videoFrame(path: String): Bitmap? {
    val key = cacheKey(File(path), 480) + "|video"
    BitmapCache.get(key)?.let { return it }
    val frame = runCatching {
    val retriever = MediaMetadataRetriever()
    try {
        retriever.setDataSource(path)
        retriever.getFrameAtTime(0)
    } finally {
        retriever.release()
    }
}.getOrNull()
    if (frame != null) {
        val longest = maxOf(frame.width, frame.height)
        val scaled = if (longest > 480) {
            val ratio = 480f / longest
            Bitmap.createScaledBitmap(
                frame,
                (frame.width * ratio).toInt().coerceAtLeast(1),
                (frame.height * ratio).toInt().coerceAtLeast(1),
                true,
            ).also { if (it !== frame) frame.recycle() }
        } else {
            frame
        }
        BitmapCache.put(key, scaled)
        return scaled
    }
    return null
}

/** 聊天/文件列表里的媒体缩略图;未下载时显示占位文案。 */
@Composable
internal fun MediaThumbnail(
    message: ChatMessage,
    modifier: Modifier = Modifier,
) {
    val file = plainFile(message)
    val bitmap by produceState<Bitmap?>(null, message.msgId, message.filePath) {
        value = if (file == null) {
            null
        } else {
            withContext(Dispatchers.IO) {
                if (message.isVideoMedia()) {
                    videoFrame(file.absolutePath)
                } else {
                    decodeSampled(file.absolutePath, 480)
                }
            }
        }
    }
    Box(
        modifier = modifier
            .background(
                MaterialTheme.colorScheme.surfaceVariant,
                RoundedCornerShape(10.dp),
            ),
        contentAlignment = Alignment.Center,
    ) {
        val current = bitmap
        if (current != null) {
            Image(
                bitmap = current.asImageBitmap(),
                contentDescription = message.fileName,
                modifier = Modifier.fillMaxSize(),
                contentScale = ContentScale.Crop,
            )
            if (message.isVideoMedia()) {
                Text(
                    "▶",
                    color = Color.White,
                    style = MaterialTheme.typography.titleLarge,
                    modifier = Modifier
                        .background(Color.Black.copy(alpha = 0.45f),
                            RoundedCornerShape(20.dp))
                        .padding(horizontal = 12.dp, vertical = 4.dp),
                )
            }
        } else {
            Text(
                if (file == null) {
                    when {
                        message.isVaultEncrypted() -> "已加密 · 解密导出后查看"
                        message.isVideoMedia() -> "视频 · 未下载"
                        else -> "图片 · 未下载"
                    }
                } else if (message.isVideoMedia()) {
                    "▶ 视频"
                } else {
                    "图片"
                },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

/**
 * 图片/视频全屏预览:点击直接进,不弹信息参数;左右滑动切换
 * 同会话媒体,图片双指缩放/拖动/双击复位,视频直接播放
 * (系统 MediaController 控件)。右上角感叹号点开才显示
 * 信息参数面板(文件名/大小/尺寸时长/状态/发送者/时间/路径)。
 */
@Composable
internal fun MediaPreviewDialog(
    media: List<ChatMessage>,
    initialIndex: Int,
    ready: EngineState.Ready?,
    repository: EngineRepository,
    onDismiss: () -> Unit,
    onNotice: (String) -> Unit,
) {
    if (media.isEmpty()) return
    val pagerState = rememberPagerState(
        initialPage = initialIndex.coerceIn(0, media.size - 1),
    ) { media.size }
    var showInfo by remember { mutableStateOf(false) }
    // 当前页缩放>1 时禁用 Pager 滑动(拖动平移图片),
    // 缩放=1 时左右滑动切换媒体,不被图片手势吞掉。
    var currentScale by remember { mutableStateOf(1f) }
    val current = media[pagerState.currentPage.coerceIn(0, media.size - 1)]

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Box(
            modifier = Modifier.fillMaxSize().background(Color.Black),
        ) {
            HorizontalPager(
                state = pagerState,
                modifier = Modifier.fillMaxSize(),
                beyondViewportPageCount = 1,
                userScrollEnabled = currentScale <= 1.01f,
            ) { page ->
                MediaPage(
                    message = media[page],
                    active = page == pagerState.currentPage,
                    ready = ready,
                    repository = repository,
                    onNotice = onNotice,
                    onScaleChange = { scale ->
                        if (page == pagerState.currentPage) {
                            currentScale = scale
                        }
                    },
                )
            }
            // 顶栏:左关闭,右感叹号(信息参数)+ 计数。
            Row(
                modifier = Modifier.fillMaxWidth()
                    .align(Alignment.TopCenter)
                    .padding(horizontal = 8.dp, vertical = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = onDismiss) {
                    Icon(
                        Icons.Outlined.Close,
                        contentDescription = "关闭预览",
                        tint = Color.White,
                    )
                }
                Text(
                    if (media.size > 1) {
                        "${pagerState.currentPage + 1} / ${media.size}"
                    } else {
                        ""
                    },
                    color = Color.White,
                    style = MaterialTheme.typography.bodyMedium,
                    modifier = Modifier.weight(1f),
                )
                IconButton(onClick = { showInfo = !showInfo }) {
                    Icon(
                        Icons.Outlined.Info,
                        contentDescription = "查看信息参数",
                        tint = Color.White,
                    )
                }
            }
            if (showInfo) {
                MediaInfoPanel(
                    message = current,
                    ready = ready,
                    repository = repository,
                    onNotice = onNotice,
                    modifier = Modifier.align(Alignment.BottomCenter)
                        .fillMaxWidth()
                        .padding(16.dp),
                )
            }
        }
    }
}

@Composable
private fun MediaPage(
    message: ChatMessage,
    active: Boolean,
    ready: EngineState.Ready?,
    repository: EngineRepository,
    onNotice: (String) -> Unit,
    onScaleChange: (Float) -> Unit = {},
) {
    val file = plainFile(message)
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        when {
            message.isVaultEncrypted() && localFile(message) != null -> {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                    modifier = Modifier.padding(24.dp),
                ) {
                    Text(
                        "该文件为旧保险库加密文件",
                        color = Color.White,
                        style = MaterialTheme.typography.titleMedium,
                    )
                    Text(
                        "解密导出为明文原名后即可打开;新接收文件默认明文存放",
                        color = Color.White.copy(alpha = 0.75f),
                        style = MaterialTheme.typography.bodySmall,
                    )
                    Button(onClick = {
                        repository.decryptExport(message) { path, error ->
                            onNotice(
                                if (path != null) {
                                    "已解密导出:$path"
                                } else {
                                    error ?: "解密导出失败"
                                },
                            )
                        }
                    }) { Text("一键解密导出") }
                }
            }
            file == null -> {
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                    modifier = Modifier.padding(24.dp),
                ) {
                    Text(
                        if (message.isVideoMedia()) {
                            "视频尚未下载到本机"
                        } else {
                            "图片尚未下载到本机"
                        },
                        color = Color.White,
                        style = MaterialTheme.typography.titleMedium,
                    )
                    Text(
                        "${message.fileName} · " +
                            EngineRepository.fileStateText(message.fileState),
                        color = Color.White.copy(alpha = 0.75f),
                        style = MaterialTheme.typography.bodySmall,
                    )
                    val received = ready != null &&
                        message.senderId != ready.self.deviceId
                    if (received && message.fileState != 3) {
                        Button(onClick = {
                            repository.receiveFile(
                                message.senderId, message.msgId,
                            )
                            onNotice("已开始接收,收完后重新打开预览")
                        }) { Text("接收文件") }
                    }
                }
            }
            message.isVideoMedia() -> VideoPage(file, active)
            else -> ImagePage(file, onScaleChange)
        }
    }
}

@Composable
private fun ImagePage(file: File, onScaleChange: (Float) -> Unit = {}) {
    // 解码到屏幕显示尺寸(封顶 2048),后台线程 + LruCache,
    // 高清图滑动切换不全尺寸解码、不重复解码。
    val configuration = LocalConfiguration.current
    val density = androidx.compose.ui.platform.LocalDensity.current
    val maxDim = with(density) {
        maxOf(configuration.screenWidthDp.dp, configuration.screenHeightDp.dp)
            .roundToPx()
    }.coerceIn(720, 2048)
    val bitmap by produceState<Bitmap?>(
        BitmapCache.get(cacheKey(file, maxDim)), file.absolutePath, maxDim,
    ) {
        if (value == null) {
            value = withContext(Dispatchers.IO) {
                decodeSampled(file.absolutePath, maxDim)
            }
        }
    }
    var scale by remember(file.absolutePath) { mutableStateOf(1f) }
    var offset by remember(file.absolutePath) { mutableStateOf(Offset.Zero) }
    LaunchedEffect(scale) { onScaleChange(scale) }
    val current = bitmap
    if (current == null) {
        Text("图片加载中…", color = Color.White)
        return
    }
    Image(
        bitmap = current.asImageBitmap(),
        contentDescription = file.name,
        contentScale = ContentScale.Fit,
        modifier = Modifier.fillMaxSize()
            .pointerInput(file.absolutePath) {
                // 手势分工:单指且未放大时不消费事件,交给
                // HorizontalPager 左右滑动切图;双指缩放、
                // 放大后单指平移才消费。
                awaitPointerEventScope {
                    while (true) {
                        val event = awaitPointerEvent()
                        val pressed = event.changes.filter { it.pressed }
                        when {
                            pressed.size >= 2 -> {
                                val (a, b) = pressed[0] to pressed[1]
                                val prevDistance = (a.previousPosition -
                                    b.previousPosition).getDistance()
                                val distance = (a.position - b.position)
                                    .getDistance()
                                if (prevDistance > 0f && distance > 0f) {
                                    val zoom = distance / prevDistance
                                    scale = (scale * zoom).coerceIn(1f, 6f)
                                    if (scale <= 1f) offset = Offset.Zero
                                }
                                val pan = (a.positionChange() +
                                    b.positionChange()) / 2f
                                if (scale > 1f) offset += pan
                                pressed.forEach { it.consume() }
                            }
                            pressed.size == 1 && scale > 1f -> {
                                offset += pressed[0].positionChange()
                                pressed[0].consume()
                            }
                            else -> Unit // 交给 Pager 滑动切换
                        }
                    }
                }
            }
            .pointerInput(file.absolutePath) {
                detectTapGestures(
                    onDoubleTap = {
                        if (scale > 1f) {
                            scale = 1f
                            offset = Offset.Zero
                        } else {
                            scale = 2.5f
                        }
                    },
                )
            }
            .graphicsLayer(
                scaleX = scale,
                scaleY = scale,
                translationX = offset.x,
                translationY = offset.y,
            ),
    )
}

@Composable
private fun VideoPage(file: File, active: Boolean) {
    val context = LocalContext.current
    var videoView by remember(file.absolutePath) {
        mutableStateOf<VideoView?>(null)
    }
    AndroidView(
        factory = { ctx ->
            VideoView(ctx).apply {
                setVideoPath(file.absolutePath)
                val controller = MediaController(ctx)
                controller.setAnchorView(this)
                setMediaController(controller)
                setOnPreparedListener { player ->
                    player.isLooping = false
                    if (active) start()
                }
                setOnErrorListener { _, what, extra ->
                    android.util.Log.w(
                        "LittleLaw", "video error what=$what extra=$extra",
                    )
                    true
                }
                videoView = this
            }
        },
        modifier = Modifier.fillMaxSize(),
    )
    LaunchedEffect(active) {
        val view = videoView ?: return@LaunchedEffect
        if (active) {
            if (!view.isPlaying) view.start()
        } else if (view.isPlaying) {
            view.pause()
        }
    }
    DisposableEffect(file.absolutePath) {
        onDispose { videoView?.stopPlayback() }
    }
    // context 仅用于保持与 AndroidView factory 同源,无额外用途。
    @Suppress("UNUSED_EXPRESSION") context
}

@Composable
private fun MediaInfoPanel(
    message: ChatMessage,
    ready: EngineState.Ready?,
    repository: EngineRepository,
    onNotice: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    var showForward by remember(message.msgId) { mutableStateOf(false) }
    val file = localFile(message)
    val detail by produceState("", message.msgId, message.filePath) {
        value = if (file == null) {
            ""
        } else {
            withContext(Dispatchers.IO) {
                if (message.isVideoMedia()) {
                    runCatching {
                        val retriever = MediaMetadataRetriever()
                        try {
                            retriever.setDataSource(file.absolutePath)
                            val w = retriever.extractMetadata(
                                MediaMetadataRetriever
                                    .METADATA_KEY_VIDEO_WIDTH,
                            )
                            val h = retriever.extractMetadata(
                                MediaMetadataRetriever
                                    .METADATA_KEY_VIDEO_HEIGHT,
                            )
                            val dur = retriever.extractMetadata(
                                MediaMetadataRetriever
                                    .METADATA_KEY_DURATION,
                            )?.toLongOrNull()
                            listOfNotNull(
                                if (w != null && h != null) "$w×$h" else null,
                                dur?.let { "${it / 1000} 秒" },
                            ).joinToString(" · ")
                        } finally {
                            retriever.release()
                        }
                    }.getOrDefault("")
                } else {
                    val bounds = BitmapFactory.Options()
                        .apply { inJustDecodeBounds = true }
                    BitmapFactory.decodeFile(file.absolutePath, bounds)
                    if (bounds.outWidth > 0) {
                        "${bounds.outWidth}×${bounds.outHeight}"
                    } else {
                        ""
                    }
                }
            }
        }
    }
    val time = if (message.createdAtMs > 0) {
        SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.CHINA)
            .format(Date(message.createdAtMs))
    } else {
        "—"
    }
    Column(
        modifier = modifier
            .background(
                Color.Black.copy(alpha = 0.78f),
                RoundedCornerShape(14.dp),
            )
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(
            message.fileName.ifEmpty {
                EngineRepository.kindTag(message.kind)
            },
            color = Color.White,
            style = MaterialTheme.typography.titleMedium,
        )
        val rows = listOf(
            "类型" to if (message.isVideoMedia()) "视频" else "图片",
            "大小" to formatBytes(message.fileSize),
            "尺寸/时长" to detail.ifEmpty { "—" },
            "状态" to EngineRepository.fileStateText(message.fileState),
            "发送者" to (ready?.peerName(message.senderId) ?: message.senderId),
            "时间" to time,
            "本机路径" to when {
                message.isVaultEncrypted() ->
                    "${message.filePath}(保险库加密)"
                file != null -> file.absolutePath
                else -> "未下载到本机"
            },
        )
        rows.forEach { (key, value) ->
            Row(Modifier.fillMaxWidth()) {
                Text(
                    key,
                    color = Color.White.copy(alpha = 0.65f),
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.size(width = 76.dp, height = 18.dp),
                )
                Text(
                    value,
                    color = Color.White,
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.weight(1f),
                )
            }
        }
        if (message.text.isNotEmpty()) {
            Text(
                message.text,
                color = Color.White.copy(alpha = 0.85f),
                style = MaterialTheme.typography.bodySmall,
            )
        }
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Button(onClick = { showForward = true }) { Text("转发") }
            if (message.isVaultEncrypted()) {
                Button(onClick = {
                    repository.decryptExport(message) { path, error ->
                        onNotice(
                            if (path != null) "已解密导出:$path"
                            else error ?: "解密导出失败",
                        )
                    }
                }) { Text("解密导出") }
            }
        }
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
}

/** 转发目标选择:其他会话/设备列表,点选即转发。 */
@Composable
internal fun ForwardDialog(
    message: ChatMessage,
    ready: EngineState.Ready?,
    repository: EngineRepository,
    onDismiss: () -> Unit,
    onNotice: (String) -> Unit,
) {
    val targets = ready?.conversations ?: emptyList()
    androidx.compose.material3.AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("转发到") },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                if (targets.isEmpty()) {
                    Text("暂无其他会话,先配对设备或建群")
                }
                targets.forEach { target ->
                    Row(
                        modifier = Modifier.fillMaxWidth()
                            .clickable {
                                repository.forwardMessage(
                                    message, target,
                                ) { _, text -> onNotice(text) }
                                onDismiss()
                            }
                            .padding(vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            target.name,
                            style = MaterialTheme.typography.bodyLarge,
                            modifier = Modifier.weight(1f),
                        )
                        if (!target.isGroup) {
                            RouteBadge(
                                ready?.peers?.firstOrNull {
                                    it.deviceId == target.peerId
                                },
                            )
                        } else {
                            Text(
                                "群聊",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme
                                    .onSurfaceVariant,
                            )
                        }
                    }
                }
            }
        },
        confirmButton = {},
        dismissButton = {
            androidx.compose.material3.TextButton(onClick = onDismiss) {
                Text("取消")
            }
        },
    )
}

private fun formatBytes(bytes: Long): String = when {
    bytes < 0 -> "未知大小"
    bytes < 1024 -> "$bytes B"
    bytes < 1024 * 1024 ->
        String.format(Locale.US, "%.1f KB", bytes / 1024.0)
    bytes < 1024L * 1024 * 1024 ->
        String.format(Locale.US, "%.1f MB", bytes / 1048576.0)
    else -> String.format(Locale.US, "%.2f GB", bytes / 1073741824.0)
}
