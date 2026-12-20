package dev.littlelaw.android.ui.theme

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * 皮肤只染氛围(方案 §3.2):背景晕染、个人卡、我方气泡。
 * 图标保持普通线性、无背景、不跟皮肤变色;文字与控件走中性色。
 *
 * 质感对齐 iOS 壳(Theme.swift liquidGlass):大圆角(卡 18-20、
 * 胶囊 28)、半透明玻璃面 + 1dp 高光描边 + 柔和投影、标题
 * SemiBold 紧字距、正文 15/22。Android 无系统 backdrop 材质,
 * 玻璃面用半透明渐变 + 描边逼近,不引第三方 blur 库;底栏/
 * 输入栏浮在背景晕染之上时透感成立,压在滚动内容上是近似。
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
    /** 玻璃面(半透明,中性不染皮肤)。 */
    val glassSurface: Color,
    /** 玻璃描边(高光边,中性)。 */
    val glassBorder: Color,
    /** 是否深色(玻璃渐变方向/投影强度用)。 */
    val dark: Boolean,
)

val LocalSkinAmbience = staticCompositionLocalOf<SkinAmbience> {
    error("SkinAmbience 未提供:请在 LittleLawTheme 内使用")
}

/**
 * 液态玻璃面:柔和投影 + 半透明竖向渐变(上亮下透)+ 高光描边。
 * 用在浮动底栏、聊天输入胶囊、个人卡等悬浮元素;普通列表行
 * 不用,避免满屏玻璃花哨。
 */
fun Modifier.liquidGlass(
    ambience: SkinAmbience,
    shape: Shape = RoundedCornerShape(20.dp),
): Modifier = this
    .shadow(
        elevation = if (ambience.dark) 10.dp else 14.dp,
        shape = shape,
        clip = false,
        ambientColor = Color.Black.copy(alpha = if (ambience.dark) 0.35f else 0.10f),
        spotColor = Color.Black.copy(alpha = if (ambience.dark) 0.35f else 0.10f),
    )
    .background(
        brush = Brush.verticalGradient(
            listOf(
                ambience.glassSurface,
                ambience.glassSurface.copy(
                    alpha = ambience.glassSurface.alpha * 0.72f,
                ),
            ),
        ),
        shape = shape,
    )
    .border(
        width = 1.dp,
        brush = Brush.verticalGradient(
            listOf(
                ambience.glassBorder,
                ambience.glassBorder.copy(alpha = ambience.glassBorder.alpha * 0.35f),
            ),
        ),
        shape = shape,
    )

private fun ambience(skin: Skin, dark: Boolean): SkinAmbience {
    val glassSurface = if (dark) Color(0x2E2A303C) else Color(0xB8FFFFFF)
    val glassBorder = if (dark) Color(0x2EFFFFFF) else Color(0xA6FFFFFF)
    return when (skin) {
        Skin.ORIGINAL -> SkinAmbience(
            backgroundBrush = Brush.verticalGradient(
                if (dark) listOf(Color(0xFF14181F), Color(0xFF101318))
                else listOf(Color(0xFFF4F6FA), Color(0xFFEEF1F6)),
            ),
            personalCard = if (dark) Color(0xFF1E2633) else Color(0xFFE3EAF6),
            ownBubble = if (dark) Color(0xFF274268) else Color(0xFFD6E4F8),
            glassSurface = glassSurface,
            glassBorder = glassBorder,
            dark = dark,
        )
        Skin.ICE_BLUE -> SkinAmbience(
            backgroundBrush = Brush.verticalGradient(
                if (dark) listOf(Color(0xFF0E1B26), Color(0xFF0B141D))
                else listOf(Color(0xFFEAF3FA), Color(0xFFE2EEF8)),
            ),
            personalCard = if (dark) Color(0xFF17303F) else Color(0xFFCFE6F5),
            ownBubble = if (dark) Color(0xFF1D4A63) else Color(0xFFBFE0F2),
            glassSurface = glassSurface,
            glassBorder = glassBorder,
            dark = dark,
        )
        Skin.WARM_SAND -> SkinAmbience(
            backgroundBrush = Brush.verticalGradient(
                if (dark) listOf(Color(0xFF201A14), Color(0xFF171310))
                else listOf(Color(0xFFFAF3E8), Color(0xFFF5ECDC)),
            ),
            personalCard = if (dark) Color(0xFF382C1E) else Color(0xFFF0DFC2),
            ownBubble = if (dark) Color(0xFF5A4326) else Color(0xFFF2DDB4),
            glassSurface = glassSurface,
            glassBorder = glassBorder,
            dark = dark,
        )
    }
}

/** iOS 式大圆角:小元素 10、行/气泡 14、卡 18、大卡/弹窗 24、胶囊 28。 */
private val LittleLawShapes = Shapes(
    extraSmall = RoundedCornerShape(10.dp),
    small = RoundedCornerShape(14.dp),
    medium = RoundedCornerShape(18.dp),
    large = RoundedCornerShape(24.dp),
    extraLarge = RoundedCornerShape(28.dp),
)

/** 排版对齐 iOS:大标题 22 SemiBold 紧字距,正文 15/22,辅助 13/18。 */
private val LittleLawTypography = Typography(
    headlineMedium = TextStyle(
        fontSize = 26.sp, lineHeight = 32.sp,
        fontWeight = FontWeight.SemiBold, letterSpacing = (-0.3).sp,
    ),
    titleLarge = TextStyle(
        fontSize = 22.sp, lineHeight = 28.sp,
        fontWeight = FontWeight.SemiBold, letterSpacing = (-0.2).sp,
    ),
    titleMedium = TextStyle(
        fontSize = 17.sp, lineHeight = 23.sp, fontWeight = FontWeight.SemiBold,
    ),
    titleSmall = TextStyle(
        fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold,
    ),
    bodyLarge = TextStyle(fontSize = 16.sp, lineHeight = 24.sp),
    bodyMedium = TextStyle(fontSize = 15.sp, lineHeight = 22.sp),
    bodySmall = TextStyle(fontSize = 13.sp, lineHeight = 18.sp),
    labelLarge = TextStyle(
        fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold,
    ),
    labelMedium = TextStyle(
        fontSize = 13.sp, lineHeight = 17.sp, fontWeight = FontWeight.Medium,
    ),
    labelSmall = TextStyle(
        fontSize = 12.sp, lineHeight = 16.sp, fontWeight = FontWeight.Medium,
    ),
)

@Composable
fun LittleLawTheme(
    skin: Skin = Skin.ORIGINAL,
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    // 中性色系:不让皮肤污染控件/图标/文字。surfaceTint 透明,
    // 去掉 Material 默认色调叠加,保持 iOS 式干净的面。
    val colors = if (darkTheme) {
        darkColorScheme(
            primary = Color(0xFF9DB8E8),
            onPrimary = Color(0xFF10233F),
            background = Color(0xFF101318),
            onBackground = Color(0xFFE6E9EF),
            surface = Color(0xFF1A1E26),
            onSurface = Color(0xFFE6E9EF),
            surfaceVariant = Color(0xFF232833),
            onSurfaceVariant = Color(0xFFB9C0CC),
            surfaceContainerLow = Color(0xFF171B22),
            surfaceContainer = Color(0xFF1D222C),
            surfaceContainerHigh = Color(0xFF242B37),
            outline = Color(0xFF3A4150),
            outlineVariant = Color(0xFF2A303C),
            surfaceTint = Color.Transparent,
        )
    } else {
        lightColorScheme(
            primary = Color(0xFF2F5FB3),
            onPrimary = Color.White,
            background = Color(0xFFF2F4F8),
            onBackground = Color(0xFF1B1F27),
            surface = Color.White,
            onSurface = Color(0xFF1B1F27),
            surfaceVariant = Color(0xFFEEF1F6),
            onSurfaceVariant = Color(0xFF5A6373),
            surfaceContainerLow = Color(0xFFF7F9FC),
            surfaceContainer = Color(0xFFEFF2F7),
            surfaceContainerHigh = Color(0xFFE6EBF3),
            outline = Color(0xFFD3D9E4),
            outlineVariant = Color(0xFFE2E7F0),
            surfaceTint = Color.Transparent,
        )
    }
    CompositionLocalProvider(LocalSkinAmbience provides ambience(skin, darkTheme)) {
        MaterialTheme(
            colorScheme = colors,
            shapes = LittleLawShapes,
            typography = LittleLawTypography,
            content = content,
        )
    }
}
