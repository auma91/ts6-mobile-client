package org.ts6mobile.feature

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

@Composable
private fun SheetBody(title: String, close: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val p = LocalPalette.current
    Column(
        Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(start = 16.dp, end = 16.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(
            Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                title, style = MaterialTheme.typography.headlineSmall, color = p.ink,
                modifier = Modifier.weight(1f).semantics { heading() },
            )
            GlyphButton(Glyph.Close, "Close $title", close)
        }
        content()
    }
}

@Composable
private fun Note(text: String) {
    Text(text, color = LocalPalette.current.secondary, style = MaterialTheme.typography.bodyLarge)
}

@Composable
internal fun JoinSheet(
    server: String,
    room: Room,
    call: Call?,
    online: Boolean,
    outcome: Outcome?,
    close: () -> Unit,
    chat: (() -> Unit)?,
    join: () -> Unit,
    retry: () -> Unit,
) {
    val p = LocalPalette.current
    SheetBody(room.title, close) {
        SectionLabel("$server / ${room.group} / ${room.title} · Demo room")
        when {
            !online -> Note("The demo server is offline. This is its last channel list.")
            room.restricted -> Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Symbol(Glyph.Lock, tint = p.danger)
                Note("Restricted to organizers. Members are hidden.")
            }
            room.members.isEmpty() -> Note("This demo room is empty.")
            else -> Row(
                Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                room.members.take(2).forEach { member -> Avatar(member.portrait, Modifier.size(36.dp)) }
                val names = room.members.map { it.name }
                Text(
                    if (names.size == 2) "${names[0]} and ${names[1]} are here" else "${names.size} sample members",
                    modifier = Modifier.weight(1f),
                    color = p.ink, style = MaterialTheme.typography.bodyLarge,
                )
            }
        }
        if (outcome == Outcome.JoinDenied) {
            Text(
                outcome.message, style = MaterialTheme.typography.bodyLarge, color = p.danger,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
            )
        }
        if (!online) {
            MainButton("Reconnect demo server", retry, Modifier.fillMaxWidth())
        } else if (call?.room == room.id) {
            MainButton("Return to demo call", join, Modifier.fillMaxWidth())
        } else {
            Note(
                if (call?.share != null) "Moving rooms stops this demo share. Your microphone starts off."
                else "Your microphone will be off.",
            )
            MainButton("Join muted", join, Modifier.fillMaxWidth())
        }
        if (chat != null) TextButton(onClick = chat, modifier = Modifier.fillMaxWidth()) { Text("Open channel chat") }
    }
}

@Composable
internal fun ShareSheet(room: Room, options: ShareOptions, update: (ShareOptions) -> Unit, close: () -> Unit, choose: () -> Unit) {
    SheetBody("Share screen", close) {
        Text("People in ${room.title} are the sample audience.", style = MaterialTheme.typography.titleMedium)
        Note("Try the sharing flow with an illustration. Share only what you want your audience to see.")
        Rule()
        LabeledRow("Source", options.source.label, Glyph.Share) {
            update(options.copy(source = if (options.source == Source.App) Source.Display else Source.App))
        }
        Rule()
        LabeledRow("Quality", options.quality.label, Glyph.Settings) {
            update(options.copy(quality = if (options.quality == Quality.Auto) Quality.Standard else Quality.Auto))
        }
        Rule()
        SwitchRow("Device audio", if (options.audio) "On for this sample" else "Off", options.audio) {
            update(options.copy(audio = it))
        }
        Rule()
        Note("A real direct connection may expose your IP address to viewers. The mic control stays separate.")
        MainButton("Review demo consent", choose, Modifier.fillMaxWidth())
    }
}

@Composable
internal fun ConsentSheet(consent: Consent, room: String, close: () -> Unit, confirm: () -> Unit) {
    SheetBody("Confirm demo share", close) {
        Text("Audience · $room", style = MaterialTheme.typography.titleMedium)
        Note(
            "Source · ${consent.options.source.label}\nQuality · ${consent.options.quality.label}\n" +
                "Device audio · ${if (consent.options.audio) "On for this sample" else "Off"}",
        )
        Note("This preview uses sample art and captures no device screen or audio.")
        MainButton("Start demo share", confirm, Modifier.fillMaxWidth())
        TextButton(onClick = close, modifier = Modifier.fillMaxWidth()) { Text("Cancel") }
    }
}

@Composable
internal fun RoomDetailsSheet(room: Room, server: String, call: Call, close: () -> Unit, connection: () -> Unit) {
    SheetBody("Room details", close) {
        SectionLabel("$server / ${room.title} · Demo room")
        Text("Voice and chat", style = MaterialTheme.typography.titleMedium)
        Note("Sample room members and messages. Voice output is simulated.")
        Rule()
        Text(
            if (room.supportsShare) "Screen sharing demo" else "Screen sharing unavailable",
            style = MaterialTheme.typography.titleMedium,
        )
        Note(
            if (room.supportsShare) "Sample art shows what the sharing controls do."
            else "${room.title} has no screen sharing capability in this scenario.",
        )
        Rule()
        Note("Demo output · ${if (call.speakerRoute) "Speaker" else "Earpiece"}")
        LabeledRow("Demo connection", "Simulate going offline", Glyph.Room, connection)
        MainButton("Back to voice", close, Modifier.fillMaxWidth())
    }
}

@Composable
internal fun MemberSheet(
    member: Member,
    name: String,
    server: String,
    self: Boolean,
    volume: Float,
    updateVolume: (Float) -> Unit,
    close: () -> Unit,
) {
    SheetBody(if (self) name else member.name, close) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Avatar(member.portrait, Modifier.size(54.dp))
            Column {
                Text(if (self) "Your demo identity" else member.detail, style = MaterialTheme.typography.titleMedium)
                SectionLabel("${server.uppercase()} · SAMPLE PROFILE")
            }
        }
        if (!self) {
            Rule()
            Text("Local voice volume · ${(volume * 100).toInt()}%", style = MaterialTheme.typography.titleMedium)
            Slider(
                value = volume, onValueChange = updateVolume,
                modifier = Modifier.semantics { contentDescription = "Local voice volume for ${member.name}" },
            )
            Note("Applies only to this sample member’s voice.")
        }
    }
}

@Composable
internal fun MicrophoneSheet(allowed: Boolean, denied: Boolean, close: () -> Unit, change: (Boolean) -> Unit) {
    SheetBody("Demo microphone", close) {
        if (denied) Text(
            Outcome.MicDenied.message, color = LocalPalette.current.danger,
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        )
        Note("Simulate microphone permission. Join muted and listen with either setting.")
        SwitchRow("Allow demo microphone", "Controls whether demo calls can unmute", allowed, change)
        MainButton("Done", close, Modifier.fillMaxWidth())
    }
}

@Composable
internal fun ConnectionSheet(server: String, online: Boolean, close: () -> Unit, change: () -> Unit) {
    SheetBody("Demo connection", close) {
        Text(
            "$server demo is ${if (online) "online" else "offline"}",
            style = MaterialTheme.typography.titleMedium,
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        )
        Note("Going offline ends the demo call and any share. Reconnect returns to browsing with mic and sharing off.")
        MainButton(if (online) "Simulate connection loss" else "Reconnect demo server", change, Modifier.fillMaxWidth())
    }
}

@Composable
internal fun RenameSheet(initial: String, close: () -> Unit, save: (String) -> Unit) {
    var value by remember(initial) { mutableStateOf(initial) }
    SheetBody("Edit demo profile", close) {
        Note("Your nickname belongs to this local preview.")
        OutlinedTextField(
            value = value, onValueChange = { value = it.take(32) },
            label = { Text("Demo nickname") }, shape = corners, modifier = Modifier.fillMaxWidth(), singleLine = true,
        )
        MainButton("Save nickname", { save(value.trim()) }, Modifier.fillMaxWidth(), enabled = value.isNotBlank())
    }
}

@Composable
internal fun DemoAboutSheet(server: String, close: () -> Unit, openServer: () -> Unit) {
    SheetBody("Demo server", close) {
        Note("$server is a local sample server. This preview uses fictional channels, messages and members.")
        MainButton("Browse $server", openServer, Modifier.fillMaxWidth())
    }
}

@Composable
private fun SwitchRow(title: String, detail: String, checked: Boolean, change: (Boolean) -> Unit) {
    val p = LocalPalette.current
    Row(
        Modifier.fillMaxWidth().defaultMinSize(minHeight = 56.dp).clip(corners).background(p.field)
            .toggleable(value = checked, role = Role.Switch, onValueChange = change).padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.titleMedium, color = p.ink)
            Text(detail, style = MaterialTheme.typography.bodyMedium, color = p.secondary)
        }
        Switch(checked = checked, onCheckedChange = null)
    }
}
