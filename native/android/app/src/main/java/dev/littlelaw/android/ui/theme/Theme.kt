package dev.littlelaw.android.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color

/**
 * 皮肤只染氛围(方案 §3.2):背景晕染、个人卡、我方气泡。
 * 图标保持普通线性、无背景、不跟皮肤变色;文字与控件走中性色。
 */
enum class Skin(val label: String) {
    ORIGINAL("原版"),
    ICE_BLUE("冰蓝"),
    WARM_SAND("暖沙"),
}

data class SkinAmbience(
    /** 页面背景晕染(淡,不抢内容)。 */
    val backgroundBrush: Brush,
    /** 个人卡氛围色。 */
    val personalCard: Color,
    /** 我方消息气泡氛围色。 */
    val ownBubble: Color,
)

val LocalSkinAmbience = staticCompositionLocalOf<SkinAmbience> {
    error("SkinAmbience 未提供:请在 LittleLawTheme 内使用")
}

private fun ambience(skin: Skin, dark: Boolean): SkinAmbience = when (skin) {
    Skin.ORIGINAL -> SkinAmbience(
        backgroundBrush = Brush.verticalGradient(
            if (dark) listOf(Color(0xFF14181F), Color(0xFF101318))
            else listOf(Color(0xFFF4F6FA), Color(0xFFEEF1F6)),
        ),
        personalCard = if (dark) Color(0xFF1E2633) else Color(0xFFE3EAF6),
        ownBubble = if (dark) Color(0xFF274268) else Color(0xFFD6E4F8),
    )
    Skin.ICE_BLUE -> SkinAmbience(
        backgroundBrush = Brush.verticalGradient(
            if (dark) listOf(Color(0xFF0E1B26), Color(0xFF0B141D))
            else listOf(Color(0xFFEAF3FA), Color(0xFFE2EEF8)),
        ),
        personalCard = if (dark) Color(0xFF17303F) else Color(0xFFCFE6F5),
        ownBubble = if (dark) Color(0xFF1D4A63) else Color(0xFFBFE0F2),
    )
    Skin.WARM_SAND -> SkinAmbience(
        backgroundBrush = Brush.verticalGradient(
            if (dark) listOf(Color(0xFF201A14), Color(0xFF171310))
            else listOf(Color(0xFFFAF3E8), Color(0xFFF5ECDC)),
        ),
        personalCard = if (dark) Color(0xFF382C1E) else Color(0xFFF0DFC2),
        ownBubble = if (dark) Color(0xFF5A4326) else Color(0xFFF2DDB4),
    )
}

@Composable
fun LittleLawTheme(
    skin: Skin = Skin.ORIGINAL,
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    // 中性色系:不让皮肤污染控件/图标/文字。
    val colors = if (darkTheme) {
        darkColorScheme(
            primary = Color(0xFF9DB8E8),
            onPrimary = Color(0xFF10233F),
            surface = Color(0xFF1A1E26),
            onSurface = Color(0xFFE6E9EF),
            surfaceVariant = Color(0xFF232833),
            onSurfaceVariant = Color(0xFFB9C0CC),
            outline = Color(0xFF3A4150),
        )
    } else {
        lightColorScheme(
            primary = Color(0xFF2F5FB3),
            onPrimary = Color.White,
            surface = Color.White,
            onSurface = Color(0xFF1B1F27),
            surfaceVariant = Color(0xFFEEF1F6),
            onSurfaceVariant = Color(0xFF5A6373),
            outline = Color(0xFFD3D9E4),
        )
    }
    CompositionLocalProvider(LocalSkinAmbience provides ambience(skin, darkTheme)) {
        MaterialTheme(colorScheme = colors, content = content)
    }
}
