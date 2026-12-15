package org.ts6mobile.feature

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.unit.LayoutDirection

internal data class Palette(
    val rail: Color,
    val canvas: Color,
    val raised: Color,
    val field: Color,
    val ink: Color,
    val secondary: Color,
    val accent: Color,
    val onAccent: Color,
    val live: Color,
    val danger: Color,
    val line: Color,
)

private val night = Palette(
    rail = Color(0xFF0F1119), canvas = Color(0xFF151821), raised = Color(0xFF222732),
    field = Color(0xFF1C202B), ink = Color(0xFFF6F6FA), secondary = Color(0xFFAAB2C4),
    accent = Color(0xFFFFB590), onAccent = Color(0xFF26160E), live = Color(0xFF75E6C2),
    danger = Color(0xFFFF9099), line = Color(0xFF363C4A),
)

private val day = Palette(
    rail = Color(0xFFEDEEF3), canvas = Color.White, raised = Color(0xFFF5F3F6),
    field = Color(0xFFF0EFF3), ink = Color(0xFF191D28), secondary = Color(0xFF535C70),
    accent = Color(0xFF933D19), onAccent = Color.White, live = Color(0xFF06654C),
    danger = Color(0xFFA02237), line = Color(0xFFD8DBE4),
)

internal val LocalPalette = staticCompositionLocalOf { night }
internal val corners = RoundedCornerShape(14.dp)
internal fun systemCanvas(dark: Boolean) = if (dark) night.canvas else day.canvas

private val clientType = Typography(
    headlineSmall = TextStyle(fontSize = 24.sp, lineHeight = 30.sp, fontWeight = FontWeight.SemiBold),
    titleLarge = TextStyle(fontSize = 21.sp, lineHeight = 27.sp, fontWeight = FontWeight.SemiBold),
    titleMedium = TextStyle(fontSize = 16.sp, lineHeight = 22.sp, fontWeight = FontWeight.SemiBold),
    bodyLarge = TextStyle(fontSize = 16.sp, lineHeight = 23.sp),
    bodyMedium = TextStyle(fontSize = 14.sp, lineHeight = 20.sp),
    labelLarge = TextStyle(fontSize = 14.sp, lineHeight = 19.sp, fontWeight = FontWeight.SemiBold),
    labelMedium = TextStyle(fontSize = 12.sp, lineHeight = 17.sp, fontWeight = FontWeight.SemiBold),
)

@Composable
internal fun ClientTheme(dark: Boolean, content: @Composable () -> Unit) {
    val p = if (dark) night else day
    val scheme = if (dark) darkColorScheme() else lightColorScheme()
    CompositionLocalProvider(LocalPalette provides p) {
        MaterialTheme(
            colorScheme = scheme.copy(
                primary = p.accent, onPrimary = p.onAccent, primaryContainer = p.raised,
                onPrimaryContainer = p.accent, secondary = p.live, secondaryContainer = p.raised,
                onSecondaryContainer = p.ink, background = p.canvas, onBackground = p.ink,
                surface = p.canvas, onSurface = p.ink, surfaceVariant = p.field,
                onSurfaceVariant = p.secondary, outline = p.secondary, error = p.danger,
            ),
            typography = clientType,
            content = content,
        )
    }
}

internal enum class Glyph {
    Messages, Search, Plus, Back, Down, Chevron, Close, Hash, Room, Lock, Mic, MicOff,
    Headphones, Share, More, Leave, Send, Speaker, Mountain, Stop, Check, Settings, Expand,
}

@Composable
internal fun Symbol(
    glyph: Glyph,
    modifier: Modifier = Modifier,
    tint: Color = LocalPalette.current.secondary,
) {
    val mirror = LocalLayoutDirection.current == LayoutDirection.Rtl &&
        (glyph == Glyph.Back || glyph == Glyph.Chevron)
    Canvas(modifier.size(22.dp)) {
        val unit = minOf(size.width, size.height) / 24f
        val origin = Offset((size.width - 24 * unit) / 2, (size.height - 24 * unit) / 2)
        val stroke = 1.7f * unit
        fun point(x: Float, y: Float) = origin + Offset((if (mirror) 24f - x else x) * unit, y * unit)
        fun line(x: Float, y: Float, endX: Float, endY: Float) {
            drawLine(tint, point(x, y), point(endX, endY), stroke, StrokeCap.Round)
        }
        fun outline(x: Float, y: Float, w: Float, h: Float, radius: Float = 2f) {
            drawRoundRect(tint, point(x, y), Size(w * unit, h * unit), CornerRadius(radius * unit), style = Stroke(stroke))
        }
        fun arc(x: Float, y: Float, w: Float, h: Float, start: Float, sweep: Float) {
            drawArc(tint, start, sweep, false, point(x, y), Size(w * unit, h * unit), style = Stroke(stroke, cap = StrokeCap.Round))
        }
        fun dot(x: Float, y: Float, radius: Float = 1.6f) {
            drawCircle(tint, radius * unit, point(x, y))
        }
        when (glyph) {
            Glyph.Messages -> {
                outline(3f, 4f, 18f, 13f, 3f)
                line(8f, 17f, 5f, 21f)
                line(8f, 9f, 16f, 9f)
                line(8f, 13f, 13f, 13f)
            }
            Glyph.Search -> {
                arc(4f, 4f, 12f, 12f, 0f, 360f)
                line(14.5f, 14.5f, 20f, 20f)
            }
            Glyph.Plus -> {
                line(5f, 12f, 19f, 12f)
                line(12f, 5f, 12f, 19f)
            }
            Glyph.Back -> {
                line(20f, 12f, 5f, 12f)
                line(5f, 12f, 11f, 6f)
                line(5f, 12f, 11f, 18f)
            }
            Glyph.Down -> {
                line(5f, 9f, 12f, 16f)
                line(12f, 16f, 19f, 9f)
            }
            Glyph.Chevron -> {
                line(9f, 5f, 16f, 12f)
                line(16f, 12f, 9f, 19f)
            }
            Glyph.Close -> {
                line(6f, 6f, 18f, 18f)
                line(6f, 18f, 18f, 6f)
            }
            Glyph.Hash -> {
                line(10f, 4f, 7f, 20f)
                line(17f, 4f, 14f, 20f)
                line(5f, 9f, 20f, 9f)
                line(4f, 15f, 19f, 15f)
            }
            Glyph.Room, Glyph.Speaker -> {
                line(4f, 9f, 8f, 9f)
                line(4f, 9f, 4f, 15f)
                line(4f, 15f, 8f, 15f)
                line(8f, 9f, 13f, 5f)
                line(13f, 5f, 13f, 19f)
                line(8f, 15f, 13f, 19f)
                arc(11f, 8f, 7f, 8f, -52f, 104f)
                if (glyph == Glyph.Speaker) arc(9f, 4f, 13f, 16f, -48f, 96f)
            }
            Glyph.Lock -> {
                outline(5f, 10f, 14f, 10f)
                arc(8f, 3f, 8f, 12f, 180f, 180f)
                dot(12f, 15f)
            }
            Glyph.Mic, Glyph.MicOff -> {
                outline(9f, 3f, 6f, 12f, 3f)
                arc(5f, 5f, 14f, 13f, 0f, 180f)
                line(12f, 18f, 12f, 21f)
                line(9f, 21f, 15f, 21f)
                if (glyph == Glyph.MicOff) line(4f, 4f, 20f, 20f)
            }
            Glyph.Headphones -> {
                arc(4f, 4f, 16f, 18f, 180f, 180f)
                outline(4f, 12f, 4f, 8f)
                outline(16f, 12f, 4f, 8f)
            }
            Glyph.Share -> {
                outline(3f, 4f, 18f, 13f)
                line(12f, 17f, 12f, 21f)
                line(8f, 21f, 16f, 21f)
                line(12f, 13f, 12f, 7f)
                line(9f, 10f, 12f, 7f)
                line(12f, 7f, 15f, 10f)
            }
            Glyph.More -> {
                dot(5f, 12f)
                dot(12f, 12f)
                dot(19f, 12f)
            }
            Glyph.Leave -> {
                arc(2f, 8f, 20f, 12f, 205f, 130f)
                outline(2f, 11f, 5f, 5f)
                outline(17f, 11f, 5f, 5f)
            }
            Glyph.Send -> {
                line(3f, 5f, 21f, 12f)
                line(21f, 12f, 3f, 19f)
                line(3f, 19f, 7f, 12f)
                line(7f, 12f, 3f, 5f)
                line(7f, 12f, 21f, 12f)
            }
            Glyph.Mountain -> {
                line(3f, 18f, 11f, 5f)
                line(11f, 5f, 17f, 15f)
                line(15f, 11f, 18f, 8f)
                line(18f, 8f, 22f, 18f)
                line(3f, 18f, 22f, 18f)
            }
            Glyph.Stop -> outline(7f, 7f, 10f, 10f, 1f)
            Glyph.Check -> {
                line(5f, 12f, 10f, 17f)
                line(10f, 17f, 19f, 7f)
            }
            Glyph.Settings -> {
                repeat(3) { index ->
                    val y = 6f + index * 6f
                    line(3f, y, 21f, y)
                    dot(7f + (index % 2) * 9f, y, 2.5f)
                }
            }
            Glyph.Expand -> {
                line(4f, 10f, 4f, 4f)
                line(4f, 4f, 10f, 4f)
                line(14f, 20f, 20f, 20f)
                line(20f, 20f, 20f, 14f)
            }
        }
    }
}

@Composable
internal fun GlyphButton(
    glyph: Glyph,
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    tint: Color = LocalPalette.current.ink,
    fill: Color = Color.Transparent,
    enabled: Boolean = true,
) {
    Box(
        modifier = modifier.defaultMinSize(48.dp, 48.dp).clip(corners).background(fill)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Symbol(glyph, tint = if (enabled) tint else LocalPalette.current.secondary)
    }
}

@Composable
internal fun MainButton(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    Button(
        onClick = onClick,
        modifier = modifier.defaultMinSize(minHeight = 52.dp),
        enabled = enabled,
        shape = corners,
        colors = ButtonDefaults.buttonColors(),
    ) {
        Text(label, style = MaterialTheme.typography.titleMedium)
    }
}

@Composable
internal fun SectionLabel(label: String, modifier: Modifier = Modifier) {
    Text(
        text = label,
        style = MaterialTheme.typography.labelMedium,
        color = LocalPalette.current.secondary,
        modifier = modifier,
    )
}

@Composable
internal fun Rule(modifier: Modifier = Modifier) {
    HorizontalDivider(modifier = modifier, color = LocalPalette.current.line)
}

@Composable
internal fun LabeledRow(
    title: String,
    detail: String? = null,
    glyph: Glyph? = null,
    onClick: () -> Unit,
) {
    val p = LocalPalette.current
    Row(
        Modifier.fillMaxWidth().defaultMinSize(minHeight = 52.dp)
            .clickable(role = Role.Button, onClick = onClick).padding(horizontal = 16.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (glyph != null) {
            Symbol(glyph)
            Spacer(Modifier.width(12.dp))
        }
        androidx.compose.foundation.layout.Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.bodyLarge, color = p.ink)
            detail?.let { Text(it, color = p.secondary, style = MaterialTheme.typography.bodyMedium) }
        }
        Spacer(Modifier.width(8.dp))
        Symbol(Glyph.Chevron, Modifier.size(16.dp))
    }
}

private data class PortraitPaint(val background: Color, val face: Color, val detail: Color, val highlight: Color)

private val portraits = mapOf(
    Portrait.Mira to PortraitPaint(Color(0xFFF2B695), Color(0xFF723F52), Color(0xFFDA8C84), Color(0xFFFFE1C5)),
    Portrait.Jonah to PortraitPaint(Color(0xFF8BCAB4), Color(0xFF265551), Color(0xFF5FA58E), Color(0xFFE6F7D2)),
    Portrait.Sage to PortraitPaint(Color(0xFFA8BFE2), Color(0xFF414B74), Color(0xFF8195BA), Color(0xFFE3EAF8)),
    Portrait.Finley to PortraitPaint(Color(0xFFD0A7CE), Color(0xFF604373), Color(0xFFAB7DA9), Color(0xFFFFD5EB)),
    Portrait.River to PortraitPaint(Color(0xFFE6C38E), Color(0xFF5B4E53), Color(0xFFB99B6F), Color(0xFFFFE0AF)),
    Portrait.Luca to PortraitPaint(Color(0xFFB1A4DA), Color(0xFF434165), Color(0xFF7A76A9), Color(0xFFE2D8F8)),
    Portrait.Kai to PortraitPaint(Color(0xFFFFBC98), Color(0xFF69414D), Color(0xFFD28272), Color(0xFFFFE0B9)),
)

@Composable
internal fun Avatar(portrait: Portrait, modifier: Modifier, speaking: Boolean = false) {
    val paint = portraits.getValue(portrait)
    val ring = LocalPalette.current.live
    val framed = if (speaking) modifier.border(2.dp, ring, CircleShape).padding(3.dp) else modifier
    Canvas(framed.clip(CircleShape)) {
        val unit = size.minDimension
        val earHeight = .16f + .035f * (portrait.ordinal % 3)
        drawRect(paint.background)
        val ears = Path().apply {
            moveTo(unit * .18f, unit * .55f)
            lineTo(unit * .22f, unit * earHeight)
            lineTo(unit * .43f, unit * .40f)
            lineTo(unit * .62f, unit * .39f)
            lineTo(unit * .77f, unit * (earHeight + .04f))
            lineTo(unit * .83f, unit * .53f)
            close()
        }
        drawPath(ears, paint.face)
        drawRoundRect(
            paint.face, Offset(unit * .17f, unit * .36f),
            Size(unit * .66f, unit * .45f), CornerRadius(unit * .20f),
        )
        drawRoundRect(
            paint.detail, Offset(unit * .34f, unit * .67f),
            Size(unit * .32f, unit * .14f), CornerRadius(unit * .07f),
        )
        listOf(.36f, .64f).forEach { x ->
            drawRoundRect(
                paint.highlight, Offset(unit * (x - .028f), unit * .48f),
                Size(unit * .056f, unit * .10f), CornerRadius(unit * .028f),
            )
        }
        drawCircle(paint.face, unit * .026f, Offset(unit * .50f, unit * .70f))
    }
}

private fun silhouette(width: Float, height: Float, vararg points: Pair<Float, Float>) = Path().apply {
    moveTo(points.first().first * width, points.first().second * height)
    points.drop(1).forEach { (x, y) -> lineTo(x * width, y * height) }
    lineTo(width, height)
    lineTo(0f, height)
    close()
}

@Composable
internal fun RidgeArt(modifier: Modifier) {
    Canvas(modifier) {
        val w = size.width
        val h = size.height
        drawRect(Brush.verticalGradient(listOf(Color(0xFF3A3453), Color(0xFFB76E68), Color(0xFFE6A580))))
        if (minOf(w, h) > 72.dp.toPx()) {
            listOf(.086f to .12f, .26f to .18f, .40f to .09f, .53f to .13f, .86f to .15f).forEach { (x, y) ->
                drawCircle(Color(0xFFD5B6C5), 1.dp.toPx(), Offset(w * x, h * y))
            }
        }
        drawCircle(Color(0xFFFFC999), minOf(w, h) * .18f, Offset(w * .76f, h * .33f))
        drawPath(silhouette(w, h, 0f to .63f, .16f to .46f, .37f to .67f, .57f to .41f, .84f to .65f, 1f to .45f), Color(0xFF8B5F70))
        drawPath(silhouette(w, h, 0f to .72f, .28f to .55f, .48f to .77f, .71f to .62f, 1f to .76f), Color(0xFF624E69))
        drawPath(silhouette(w, h, 0f to .84f, .26f to .76f, .47f to .89f, .77f to .72f, 1f to .82f), Color(0xFF38364E))
        drawPath(silhouette(w, h, 0f to .90f, .18f to .84f, .55f to .95f, .87f to .87f, 1f to .91f), Color(0xFF222837))
        val pines = listOf(.03f, .065f, .11f, .90f, .94f, .985f)
        pines.forEachIndexed { index, x ->
            val top = .70f + .045f * (index % 3)
            drawPath(silhouette(w, h, x - .036f to .97f, x to top, x + .032f to .97f), Color(0xFF202434))
        }
    }
}

@Composable
internal fun VoiceBars(modifier: Modifier = Modifier, color: Color = LocalPalette.current.live) {
    Canvas(modifier.size(18.dp)) {
        val bars = listOf(.26f, .57f, .89f, .48f, .33f)
        bars.forEachIndexed { index, ratio ->
            val x = size.width * (.12f + index * .19f)
            drawLine(
                color, Offset(x, size.height * (1 - ratio) / 2), Offset(x, size.height * (1 + ratio) / 2),
                strokeWidth = size.width * .09f, cap = StrokeCap.Round,
            )
        }
    }
}
