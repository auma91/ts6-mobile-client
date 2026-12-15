package org.ts6mobile.feature

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp

@Composable
internal fun CallStrip(
    server: String,
    room: Room,
    call: Call,
    elapsed: String,
    expand: () -> Unit,
    mic: () -> Unit,
    stop: () -> Unit,
    leave: () -> Unit,
    compact: Boolean = false,
    tight: Boolean = false,
) {
    val p = LocalPalette.current
    val sidePadding = if (compact && tight && call.share != null) 0.dp else 8.dp
    Column(Modifier.background(p.rail).fillMaxWidth().padding(horizontal = sidePadding)) {
        if (compact) {
            CompactCallControls(room, call, expand, mic, stop, leave, tight)
        } else {
            if (call.share != null) ShareStatus(call.share, stop, thumbnail = true)
            Row(
                Modifier.fillMaxWidth().defaultMinSize(minHeight = 56.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    Modifier.weight(1f).defaultMinSize(minHeight = 48.dp)
                        .clip(corners).clickable(role = Role.Button, onClickLabel = "Expand demo call", onClick = expand)
                        .padding(horizontal = 6.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    VoiceBars()
                    Column(Modifier.weight(1f)) {
                        Text(room.title, color = p.ink, style = MaterialTheme.typography.titleMedium)
                        Text(
                            "$server · $elapsed · Mic ${if (call.mic == Mic.Off) "off" else "on"}",
                            color = p.secondary, style = MaterialTheme.typography.bodyMedium,
                        )
                    }
                }
                MicButton(call, mic)
                GlyphButton(Glyph.Leave, "Leave demo voice", leave, tint = p.danger)
            }
        }
    }
    Rule()
}

@Composable
private fun CompactCallControls(
    room: Room,
    call: Call,
    expand: () -> Unit,
    mic: () -> Unit,
    stop: () -> Unit,
    leave: () -> Unit,
    tight: Boolean,
) {
    val p = LocalPalette.current
    val share = call.share
    // At 200% type a third status line would displace the Send target in a tiny chat.
    val compactShare = tight && share != null
    val label = if (compactShare) MaterialTheme.typography.labelSmall else MaterialTheme.typography.labelMedium
    val statusStyle = label.copy(lineHeight = TextUnit.Unspecified)
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Column(
            Modifier.weight(1f).defaultMinSize(minHeight = 48.dp)
                .clip(corners).clickable(role = Role.Button, onClickLabel = "Expand demo call", onClick = expand)
                .padding(start = 6.dp, end = if (compactShare) 0.dp else 6.dp, top = 2.dp, bottom = 2.dp).semantics {
                    if (share != null) {
                        liveRegion = LiveRegionMode.Polite
                        stateDescription = "Demo sharing. Device audio ${if (share.audio) "on" else "off"}"
                    }
                },
            verticalArrangement = Arrangement.Center,
        ) {
            if (share == null) {
                Text(
                    room.title, color = p.ink, style = MaterialTheme.typography.bodyMedium,
                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
            } else {
                Text(share.source.label, color = p.live, style = statusStyle)
            }
            if (!tight || share != null) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        when {
                            share == null -> "Demo voice"
                            share.audio -> "Audio on"
                            else -> "Audio off"
                        },
                        color = p.secondary, style = statusStyle,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (share == null) Symbol(Glyph.Expand, Modifier.padding(start = 4.dp).size(16.dp), tint = p.secondary)
                }
            }
        }
        MicButton(call, mic, showState = !tight)
        if (share != null) StopShareButton(stop, compact = true)
        GlyphButton(Glyph.Leave, "Leave demo voice", leave, tint = p.danger)
    }
}

@Composable
private fun MicButton(call: Call, action: () -> Unit, showState: Boolean = false) {
    val p = LocalPalette.current
    val isOff = call.mic == Mic.Off
    val label = when {
        call.deafened -> "Mic off. Undeafen before unmuting"
        isOff -> "Mic off. Unmute demo microphone"
        else -> "Mic on. Mute demo microphone"
    }
    val status = if (isOff) "Mic off" else "Mic on"
    val tint = when {
        call.deafened -> p.secondary
        isOff -> p.danger
        else -> p.live
    }
    Column(
        Modifier.defaultMinSize(48.dp, 48.dp).clip(corners)
            .clickable(enabled = !call.deafened, role = Role.Button, onClick = action)
            .semantics { contentDescription = label; stateDescription = status }.padding(horizontal = 4.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Symbol(if (isOff) Glyph.MicOff else Glyph.Mic, tint = tint)
        if (showState) Text(status, color = tint, style = MaterialTheme.typography.labelMedium)
    }
}

@Composable
private fun ShareStatus(share: ShareOptions, stop: () -> Unit, thumbnail: Boolean = false) {
    val p = LocalPalette.current
    Row(
        Modifier.fillMaxWidth().defaultMinSize(minHeight = 56.dp).padding(horizontal = 8.dp, vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (thumbnail && share.source == Source.App && LocalDensity.current.fontScale < 1.6f) {
            RidgeArt(Modifier.size(46.dp, 30.dp).clip(corners))
        } else Symbol(Glyph.Share, tint = p.live)
        Column(Modifier.weight(1f).semantics { liveRegion = LiveRegionMode.Polite }) {
            Text("Demo sharing", color = p.live, style = MaterialTheme.typography.titleMedium)
            Text(
                "${share.source.label} · Device audio ${if (share.audio) "on" else "off"}",
                color = p.secondary, style = MaterialTheme.typography.bodyMedium,
            )
        }
        StopShareButton(stop)
    }
}

@Composable
private fun StopShareButton(stop: () -> Unit, compact: Boolean = false) {
    TextButton(
        onClick = stop,
        modifier = Modifier.defaultMinSize(minWidth = 48.dp, minHeight = 48.dp)
            .semantics { contentDescription = "Stop sharing" },
        contentPadding = PaddingValues(horizontal = 8.dp),
    ) {
        Text(
            "Stop", color = LocalPalette.current.danger,
            style = if (compact) MaterialTheme.typography.labelLarge else MaterialTheme.typography.titleMedium,
            maxLines = 1,
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun Stage(
    server: String,
    room: Room,
    call: Call,
    elapsed: String,
    identity: Member,
    watching: Boolean,
    volume: Float,
    updateVolume: (Float) -> Unit,
    minimize: () -> Unit,
    route: () -> Unit,
    chat: (() -> Unit)?,
    mic: () -> Unit,
    deafen: () -> Unit,
    share: () -> Unit,
    more: () -> Unit,
    leave: () -> Unit,
    stop: () -> Unit,
    watch: (Boolean) -> Unit,
    member: (Member) -> Unit,
    self: () -> Unit,
) {
    val p = LocalPalette.current
    val speaker = room.members.firstOrNull { it.portrait == room.demoSpeaker }?.takeUnless { call.deafened }
    val minimizeAction by rememberUpdatedState(minimize)
    val dragThreshold = with(LocalDensity.current) { 64.dp.toPx() }
    Column(Modifier.fillMaxSize()) {
        Column(
            Modifier.pointerInput(dragThreshold) {
                var distance = 0f
                detectVerticalDragGestures(
                    onDragStart = { distance = 0f },
                    onDragEnd = { if (distance > dragThreshold) minimizeAction() },
                ) { change, delta ->
                    change.consume()
                    distance += delta
                }
            },
        ) {
            PageTitle(
                room.title, "$server · Demo voice · $elapsed",
                leading = { GlyphButton(Glyph.Down, "Minimize demo call", minimize) },
                trailing = {
                    GlyphButton(
                        if (call.speakerRoute) Glyph.Speaker else Glyph.Headphones,
                        if (call.speakerRoute) "Demo output speaker. Switch output" else "Demo output earpiece. Switch output",
                        route,
                    )
                    if (chat != null) GlyphButton(Glyph.Messages, "Open channel chat", chat)
                },
            )
        }
        if (call.share != null) {
            Box(Modifier.background(p.rail)) { ShareStatus(call.share, stop) }
        }
        Rule()
        BoxWithConstraints(Modifier.weight(1f).fillMaxWidth()) {
            val avatarSize = when {
                maxWidth > 480.dp -> 84.dp
                LocalDensity.current.fontScale >= 1.6f -> 52.dp
                else -> 64.dp
            }
            Column(
                Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(16.dp),
            ) {
                when {
                    call.share?.source == Source.Display -> EmptyState(
                        "Entire screen selected",
                        "The demo preview hides the outgoing tile for this source.",
                    )
                    call.share != null -> StagePicture("Your sample screen", "Simulated sharing")
                    watching && room.demoStreamName != null -> {
                        StagePicture(room.demoStreamName, "Simulated stream")
                        TextButton(onClick = { watch(false) }) { Text("Stop watching") }
                        Text("Sample stream volume · ${(volume * 100).toInt()}%", style = MaterialTheme.typography.titleMedium)
                        Slider(
                            value = volume, onValueChange = updateVolume,
                            modifier = Modifier.semantics { contentDescription = "Sample stream volume" },
                        )
                        Text("Voice volume stays the same.", color = p.secondary, style = MaterialTheme.typography.bodyMedium)
                    }
                    room.demoStreamName != null -> {
                        Column(
                            Modifier.fillMaxWidth().clip(corners).background(p.field)
                                .clickable(role = Role.Button) { watch(true) }
                                .semantics { contentDescription = "Watch ${room.demoStreamName}" },
                        ) {
                            StagePicture(room.demoStreamName, "Sample stream · Tap to watch")
                        }
                    }
                }
                FlowRow(
                    Modifier.fillMaxWidth().padding(vertical = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterHorizontally),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    room.members.forEach { person ->
                        StagePerson(person, avatarSize, person == speaker) { member(person) }
                    }
                    StagePerson(identity.copy(name = "You"), avatarSize, false, self)
                }
                if (room.members.isEmpty()) {
                    EmptyState("You’re alone in this demo room", "Open channel chat or browse other rooms while listening.")
                }
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                ) {
                    if (speaker != null) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            VoiceBars()
                            Text("${speaker.name} is speaking · Demo", color = p.live, style = MaterialTheme.typography.titleMedium)
                        }
                    }
                }
            }
        }
        Text(
            when {
                call.deafened -> "Deafened · Mic off"
                call.mic == Mic.Off -> "Your mic is off"
                else -> "Demo mic is on"
            },
            color = if (call.mic == Mic.Off) p.secondary else p.live,
            style = MaterialTheme.typography.bodyMedium,
            modifier = Modifier.align(Alignment.CenterHorizontally)
                .semantics { liveRegion = LiveRegionMode.Polite },
        )
        Rule()
        FlowRow(
            Modifier.fillMaxWidth().background(p.rail).padding(horizontal = 8.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterHorizontally),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            val muted = call.mic == Mic.Off
            StageAction(
                if (muted) Glyph.MicOff else Glyph.Mic, if (muted) "Unmute" else "Mute",
                mic, tint = if (muted) p.danger else p.live, enabled = !call.deafened,
            )
            StageAction(
                Glyph.Headphones, if (call.deafened) "Undeafen" else "Deafen",
                deafen, tint = if (call.deafened) p.danger else p.ink,
            )
            if (room.supportsShare && call.share == null) StageAction(Glyph.Share, "Share", share)
            StageAction(Glyph.More, "Details", more)
            StageAction(Glyph.Leave, "Leave", leave, tint = Color.White, iconFill = Color(0xFFBD3647))
        }
    }
}

@Composable
private fun StagePicture(title: String, description: String) {
    val p = LocalPalette.current
    Column(Modifier.fillMaxWidth().clip(corners).background(p.field)) {
        RidgeArt(Modifier.fillMaxWidth().heightIn(max = 240.dp).aspectRatio(1.9f))
        Column(Modifier.padding(horizontal = 14.dp, vertical = 8.dp)) {
            Text(title, color = p.ink, style = MaterialTheme.typography.titleMedium)
            Text(description, color = p.secondary, style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
private fun StagePerson(member: Member, avatarSize: androidx.compose.ui.unit.Dp, speaking: Boolean, open: () -> Unit) {
    val p = LocalPalette.current
    Column(
        Modifier.defaultMinSize(minWidth = avatarSize).clip(corners)
            .clickable(role = Role.Button, onClickLabel = "Participant details", onClick = open)
            .semantics { if (speaking) stateDescription = "Speaking in demo" }.padding(4.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Avatar(member.portrait, Modifier.size(avatarSize), speaking = speaking)
        Text(member.name, style = MaterialTheme.typography.titleMedium, color = if (speaking) p.live else p.ink)
    }
}

@Composable
private fun StageAction(
    glyph: Glyph,
    title: String,
    action: () -> Unit,
    tint: Color = LocalPalette.current.ink,
    iconFill: Color = LocalPalette.current.raised,
    enabled: Boolean = true,
) {
    Column(
        Modifier.defaultMinSize(minWidth = 52.dp, minHeight = 48.dp).clip(corners)
            .clickable(role = Role.Button, enabled = enabled, onClick = action)
            .padding(horizontal = 4.dp, vertical = 3.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        Box(
            Modifier.size(42.dp).clip(corners).background(iconFill),
            contentAlignment = Alignment.Center,
        ) { Symbol(glyph, tint = tint) }
        Text(
            title, color = if (enabled) LocalPalette.current.ink else LocalPalette.current.secondary,
            style = MaterialTheme.typography.labelMedium, textAlign = TextAlign.Center,
        )
    }
}
