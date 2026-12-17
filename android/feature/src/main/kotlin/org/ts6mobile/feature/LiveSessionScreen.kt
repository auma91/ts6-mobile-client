package org.ts6mobile.feature

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp

/** Renders a session snapshot and forwards connection actions to the caller. */
@Composable
fun LiveSessionScreen(
    state: LiveSessionState,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
    modifier: Modifier = Modifier,
) {
    ClientTheme(isSystemInDarkTheme()) {
        val palette = LocalPalette.current
        Surface(modifier, color = palette.canvas, contentColor = palette.ink) {
            Column(Modifier.fillMaxSize().safeDrawingPadding()) {
                LiveConnectionControls(state.phase, state.muted, onConnect, onDisconnect)
                // A stopping, failed, or unconfirmed session can still carry a previous snapshot.
                if (state.phase == LinkPhase.Connected && state.muted) {
                    Rule()
                    LiveChannelTree(state.channels, Modifier.weight(1f))
                }
            }
        }
    }
}

@Composable
private fun LiveConnectionControls(
    phase: LinkPhase,
    muted: Boolean,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
) {
    val palette = LocalPalette.current
    val status = when (phase) {
        LinkPhase.Disconnected -> "Disconnected"
        LinkPhase.Connecting -> if (muted) "Connecting · Microphone muted" else "Connecting"
        LinkPhase.Connected -> if (muted) "Connected · Microphone muted" else "Muted connection could not be verified"
        LinkPhase.Disconnecting -> "Disconnecting"
        LinkPhase.Failed -> "Connection failed"
    }
    val needsAttention = phase == LinkPhase.Failed || (phase == LinkPhase.Connected && !muted)
    Column(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            status,
            // Measure the action first. A wrapping status must never push Stop offscreen.
            modifier = Modifier.weight(1f, fill = false).semantics { liveRegion = LiveRegionMode.Polite },
            color = if (needsAttention) palette.danger else palette.ink,
            style = MaterialTheme.typography.titleMedium,
        )
        when (phase) {
            LinkPhase.Disconnected -> MainButton("Connect muted", onConnect, Modifier.fillMaxWidth())
            LinkPhase.Failed -> MainButton("Try again", onConnect, Modifier.fillMaxWidth())
            LinkPhase.Connecting, LinkPhase.Connected -> TextButton(
                onClick = onDisconnect,
                modifier = Modifier.fillMaxWidth().defaultMinSize(minHeight = 48.dp),
                shape = corners,
            ) {
                Text(
                    if (phase == LinkPhase.Connecting) "Cancel connection" else "Stop connection",
                    color = palette.danger,
                    style = MaterialTheme.typography.titleMedium,
                )
            }
            LinkPhase.Disconnecting -> Unit
        }
    }
}

@Composable
private fun LiveChannelTree(channels: List<LiveChannel>, modifier: Modifier) {
    val palette = LocalPalette.current
    val byId = remember(channels) { channels.associateBy(LiveChannel::id) }
    val rows = remember(channels) { channelRows(channels) }
    val current = remember(channels) {
        channels.firstOrNull { channel -> channel.members.any(LiveMember::self) }
    }
    val location = remember(channels) {
        generateSequence(current) { channel -> channel.parent?.let(byId::get) }.take(channels.size)
            .toList().asReversed().joinToString(" › ") { it.name }
    }

    LazyColumn(modifier.fillMaxWidth(), contentPadding = PaddingValues(vertical = 8.dp)) {
        if (current != null) {
            item(key = "location") {
                Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
                    Text("Your location", color = palette.secondary, style = MaterialTheme.typography.labelLarge)
                    Text(location, style = MaterialTheme.typography.bodyLarge)
                }
            }
        }
        item(key = "channels") {
            Text(
                "Channels",
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp).semantics { heading() },
                style = MaterialTheme.typography.headlineSmall,
            )
        }
        if (rows.isEmpty()) {
            item { SectionLabel("No channels available", Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
        }
        for (row in rows) {
            val channel = row.channel
            val depth = row.depth
            val parentName = channel.parent?.let(byId::get)?.name
            val indent = minOf(depth, MaxChannelIndent) * 12
            item(key = "channel:${channel.id}", contentType = "channel") {
                Column(
                    Modifier.fillMaxWidth()
                        .padding(start = (16 + indent).dp, end = 16.dp, top = 8.dp, bottom = 4.dp)
                        .semantics(mergeDescendants = true) {
                            heading()
                            if (parentName != null && depth <= MaxChannelIndent) {
                                stateDescription = "Inside $parentName"
                            }
                        },
                ) {
                    Text(channel.name, style = MaterialTheme.typography.titleMedium)
                    if (channel.id == current?.id) {
                        Text("Current channel", color = palette.live, style = MaterialTheme.typography.labelLarge)
                    }
                    if (depth > MaxChannelIndent && parentName != null) {
                        Text("Inside $parentName", color = palette.secondary, style = MaterialTheme.typography.bodyMedium)
                    }
                }
            }
            val memberIndent = (32 + indent).dp
            if (channel.members.isEmpty()) {
                item(key = "empty:${channel.id}", contentType = "empty") {
                    Text(
                        "No visible members",
                        modifier = Modifier.padding(start = memberIndent, end = 16.dp, top = 4.dp, bottom = 4.dp),
                        color = palette.secondary,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
            items(channel.members, key = { "member:${channel.id}:${it.id}" }, contentType = { "member" }) { member ->
                LiveMemberRow(member, Modifier.padding(start = memberIndent, end = 16.dp, top = 4.dp, bottom = 4.dp))
            }
        }
    }
}

@Composable
private fun LiveMemberRow(member: LiveMember, modifier: Modifier) {
    Column(modifier.fillMaxWidth().semantics(mergeDescendants = true) {}) {
        Text(member.name, style = MaterialTheme.typography.bodyLarge)
        if (member.self) {
            Text("You", color = LocalPalette.current.live, style = MaterialTheme.typography.labelLarge)
        }
    }
}

private const val MaxChannelIndent = 3

private class LiveChannelRow(val channel: LiveChannel, val depth: Int)

private fun channelRows(channels: List<LiveChannel>): List<LiveChannelRow> = buildList {
    val childrenByParent = channels.groupBy(LiveChannel::parent)
    val pending = ArrayDeque<LiveChannelRow>()
    for (root in childrenByParent[null].orEmpty().asReversed()) {
        pending.addLast(LiveChannelRow(root, 0))
    }
    // Parent-first snapshots can interleave separate branches. Keep sibling order when grouping them.
    while (pending.isNotEmpty() && size < channels.size) {
        val row = pending.removeLast()
        add(row)
        for (child in childrenByParent[row.channel.id].orEmpty().asReversed()) {
            pending.addLast(LiveChannelRow(child, row.depth + 1))
        }
    }
}
