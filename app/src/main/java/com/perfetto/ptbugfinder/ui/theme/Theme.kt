package com.perfetto.ptbugfinder.ui.theme

import android.os.Build
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

// Precision telemetry obsidian-slate palette matching the Vulkan timeline canvas.
// All surface/container tokens are 100% opaque (0xFF alpha) so bars and sheets render flat
// with crisp separation and zero HWUI alpha-blend shader churn on Adreno GPUs.
private val DarkColorScheme = darkColorScheme(
    primary = Color(0xFF22D3EE),
    onPrimary = Color(0xFF062028),
    primaryContainer = Color(0xFF0E4A59),
    onPrimaryContainer = Color(0xFFB7F4FF),
    secondary = Color(0xFF38BDF8),
    onSecondary = Color(0xFF072333),
    secondaryContainer = Color(0xFF123852),
    onSecondaryContainer = Color(0xFFCDEEFF),
    tertiary = Color(0xFF34D399),
    onTertiary = Color(0xFF052418),
    error = Color(0xFFEF4444),
    onError = Color(0xFFFFFFFF),
    errorContainer = Color(0xFF5C1515),
    onErrorContainer = Color(0xFFFFD6D6),
    background = Color(0xFF0B111A),
    onBackground = Color(0xFFE2E8F0),
    surface = Color(0xFF0E1520),
    onSurface = Color(0xFFF1F5F9),
    surfaceVariant = Color(0xFF152033),
    onSurfaceVariant = Color(0xFF94A3B8),
    surfaceContainerLowest = Color(0xFF070C12),
    surfaceContainerLow = Color(0xFF0F172A),
    surfaceContainer = Color(0xFF131D2E),
    surfaceContainerHigh = Color(0xFF19263B),
    surfaceContainerHighest = Color(0xFF22314A),
    surfaceTint = Color.Transparent,
    outline = Color(0xFF334155),
    outlineVariant = Color(0xFF1E293B),
    scrim = Color(0x99000000),
)

private val LightColorScheme = lightColorScheme(
    primary = Color(0xFF0284C7),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFBAE6FD),
    onPrimaryContainer = Color(0xFF082F49),
    secondary = Color(0xFF0D9488),
    onSecondary = Color(0xFFFFFFFF),
    error = Color(0xFFDC2626),
    onError = Color(0xFFFFFFFF),
    background = Color(0xFFF8FAFC),
    onBackground = Color(0xFF0F172A),
    surface = Color(0xFFFFFFFF),
    onSurface = Color(0xFF0F172A),
    surfaceVariant = Color(0xFFE2E8F0),
    onSurfaceVariant = Color(0xFF475569),
    surfaceContainerLowest = Color(0xFFFFFFFF),
    surfaceContainerLow = Color(0xFFF1F5F9),
    surfaceContainer = Color(0xFFEAF0F6),
    surfaceContainerHigh = Color(0xFFE2E8F0),
    surfaceContainerHighest = Color(0xFFD5DFEC),
    surfaceTint = Color.Transparent,
    outline = Color(0xFF94A3B8),
    outlineVariant = Color(0xFFCBD5E1),
    scrim = Color(0x99000000),
)

val PtTypography = Typography(
    headlineMedium = TextStyle(fontSize = 22.sp, lineHeight = 28.sp, fontWeight = FontWeight.SemiBold, letterSpacing = (-0.2).sp),
    titleLarge = TextStyle(fontSize = 18.sp, lineHeight = 24.sp, fontWeight = FontWeight.SemiBold),
    titleMedium = TextStyle(fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold),
    titleSmall = TextStyle(fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.Medium),
    bodyMedium = TextStyle(fontSize = 13.sp, lineHeight = 19.sp, fontWeight = FontWeight.Normal),
    bodySmall = TextStyle(fontSize = 12.sp, lineHeight = 16.sp, fontWeight = FontWeight.Normal),
    labelLarge = TextStyle(fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.SemiBold),
    labelMedium = TextStyle(fontSize = 11.sp, lineHeight = 15.sp, fontWeight = FontWeight.Medium, fontFamily = FontFamily.Monospace),
    labelSmall = TextStyle(fontSize = 10.sp, lineHeight = 14.sp, fontWeight = FontWeight.Medium, fontFamily = FontFamily.Monospace),
)

val PtShapes = Shapes(
    small = RoundedCornerShape(8.dp),
    medium = RoundedCornerShape(12.dp),
    large = RoundedCornerShape(16.dp),
    extraLarge = RoundedCornerShape(24.dp),
)

object PtSemanticColors {
    val Critical = Color(0xFFEF4444)
    val High = Color(0xFFF97316)
    val Medium = Color(0xFFF59E0B)
    val Low = Color(0xFF38BDF8)
    val Healthy = Color(0xFF10B981)
    val ModalScrim = Color(0x99000000)
}

@Composable
fun PTBugFinderTheme(
    darkTheme: Boolean = true,
    dynamicColor: Boolean = false,
    content: @Composable () -> Unit,
) {
    val colorScheme = when {
        dynamicColor && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
            val ctx = LocalContext.current
            if (darkTheme) dynamicDarkColorScheme(ctx) else dynamicLightColorScheme(ctx)
        }
        darkTheme -> DarkColorScheme
        else -> LightColorScheme
    }

    MaterialTheme(
        colorScheme = colorScheme,
        typography = PtTypography,
        shapes = PtShapes,
        content = content,
    )
}
