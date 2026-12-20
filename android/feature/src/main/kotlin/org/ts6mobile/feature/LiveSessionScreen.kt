package org.ts6mobile.feature

import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.text
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp

internal const val LiveSearchEditorTag = "live-search-editor"

/** One continuous grant to select [channel] in the current session. */
class LiveChannelSelection(val channel: Long)

/** Renders a session snapshot and forwards connection actions to the caller. */
@Composable
fun LiveSessionScreen(
    state: LiveSessionState,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
    modifier: Modifier = Modifier,
) = LiveSessionScreen(state, onConnect, onDisconnect, modifier, selectableChannel = { null }, onChannelSelected = {})

/**
 * [selectableChannel] reads current session authority during composition and again on activation.
 * Return null when selection is unavailable. Keep the same [LiveChannelSelection] instance while its
 * grant remains valid, and issue a fresh instance for each replacement session, retarget, or regrant,
 * even when the channel ID is unchanged. Use observable state to update the rendered rows.
 */
@Composable
fun LiveSessionScreen(
    state: LiveSessionState,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
    modifier: Modifier,
    selectableChannel: () -> LiveChannelSelection?,
    onChannelSelected: (Long) -> Unit,
) {
    ClientTheme(isSystemInDarkTheme()) {
        val palette = LocalPalette.current
        Surface(modifier, color = palette.canvas, contentColor = palette.ink) {
            Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
                // A stopping, failed, or unconfirmed session can still carry a previous snapshot.
                if (state.phase == LinkPhase.Connected && state.muted) {
                    var query by remember { mutableStateOf("") }
                    LiveSearchControls(query, { query = it }, onConnect, onDisconnect)
                    Rule()
                    BoxWithConstraints(Modifier.weight(1f).fillMaxWidth()) {
                        // With only the keyboard and controls visible, there is no scrollable page.
                        if (maxHeight >= 24.dp) {
                            LiveChannelTree(
                                state.channels, query.trim(), Modifier.fillMaxSize(), selectableChannel, onChannelSelected,
                            )
                        }
                    }
                } else {
                    LiveConnectionControls(state.phase, state.muted, onConnect, onDisconnect)
                }
            }
        }
    }
}

@Composable
private fun LiveSearchControls(
    query: String,
    onQueryChange: (String) -> Unit,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
) {
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val compact = maxHeight < 240.dp
        val wide = maxWidth >= 480.dp
        val beside = compact && (wide || maxHeight < 96.dp)
        Layout(content = {
            if (compact) {
                CompactMutedControls(onDisconnect, wide)
            } else {
                LiveConnectionControls(LinkPhase.Connected, true, onConnect, onDisconnect)
            }
            LiveChannelSearch(
                query, onQueryChange, Modifier.padding(horizontal = if (beside) 4.dp else 16.dp),
            )
        }) { (connection, search), limits ->
            // Keep the editor mounted when the keyboard changes the arrangement.
            val width = limits.maxWidth
            val height = limits.maxHeight
            // When two rows cannot fit, share the width. Leave 48 dp each for
            // editing and Clear plus padding where possible, without squeezing Stop.
            val connectionWidth = if (beside) {
                (width - 120.dp.roundToPx()).coerceAtLeast(width / 2).coerceAtMost(240.dp.roundToPx())
            } else width
            val searchWidth = if (beside) width - connectionWidth else width
            val stopHeight = if (compact) 48.dp.roundToPx() else 64.dp.roundToPx()
            val field = search.measure(
                limits.copy(
                    minWidth = 0, maxWidth = searchWidth, minHeight = 0,
                    maxHeight = if (beside) height else (height - stopHeight).coerceAtLeast(0),
                ),
            )
            val controls = connection.measure(
                limits.copy(
                    minWidth = 0, maxWidth = connectionWidth, minHeight = 0,
                    maxHeight = if (beside) height else height - field.height,
                ),
            )
            layout(width, if (beside) maxOf(controls.height, field.height) else controls.height + field.height) {
                controls.placeRelative(0, 0)
                if (beside) field.placeRelative(connectionWidth, 0) else field.placeRelative(0, controls.height)
            }
        }
    }
}

@Composable
private fun CompactMutedControls(onDisconnect: () -> Unit, wide: Boolean) {
    val palette = LocalPalette.current
    val style = MaterialTheme.typography.labelLarge.copy(lineHeight = TextUnit.Unspecified)
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            if (wide) "Mic muted" else "Muted",
            modifier = Modifier.weight(1f).semantics {
                contentDescription = "Microphone muted"
                liveRegion = LiveRegionMode.Polite
            },
            color = palette.ink,
            style = if (wide) style else MaterialTheme.typography.labelMedium.copy(lineHeight = TextUnit.Unspecified),
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        TextButton(
            onClick = onDisconnect,
            modifier = Modifier.defaultMinSize(minWidth = 48.dp, minHeight = 48.dp)
                .semantics { text = AnnotatedString("Stop connection") },
            shape = corners,
            contentPadding = PaddingValues(horizontal = 8.dp),
        ) {
            Text(
                "Stop", Modifier.clearAndSetSemantics {},
                color = palette.danger,
                style = style,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun LiveChannelSearch(query: String, onQueryChange: (String) -> Unit, modifier: Modifier) {
    val palette = LocalPalette.current
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    var focused by remember { mutableStateOf(false) }
    val style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink, lineHeight = TextUnit.Unspecified)

    BasicTextField(
        value = query,
        onValueChange = onQueryChange,
        modifier = modifier.fillMaxWidth()
            .onFocusChanged { focused = it.isFocused }
            .semantics { contentDescription = "Search channels and members" }
            .border(if (focused) 2.dp else 1.dp, if (focused) palette.accent else palette.secondary, corners),
        textStyle = style,
        cursorBrush = SolidColor(palette.accent),
        singleLine = true,
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
        keyboardActions = KeyboardActions(onDone = {
            focusManager.clearFocus()
            keyboard?.hide()
        }),
        decorationBox = { editor ->
            Row(
                Modifier.fillMaxWidth().defaultMinSize(minHeight = 48.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    Modifier.weight(1f)
                        .padding(start = 12.dp, end = if (query.isEmpty()) 12.dp else 4.dp)
                        .testTag(LiveSearchEditorTag),
                ) {
                    if (query.isEmpty()) {
                        Text(
                            "Search", Modifier.clearAndSetSemantics {},
                            color = palette.secondary,
                            style = style,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    editor()
                }
                if (query.isNotEmpty()) GlyphButton(Glyph.Close, "Clear search", { onQueryChange("") })
            }
        },
    )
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
private fun LiveChannelTree(
    channels: List<LiveChannel>,
    term: String,
    modifier: Modifier,
    selectableChannel: () -> LiveChannelSelection?,
    onChannelSelected: (Long) -> Unit,
) {
    val palette = LocalPalette.current
    val renderedSelection = selectableChannel()
    val byId = remember(channels) { channels.associateBy(LiveChannel::id) }
    val rows = remember(channels) { channelRows(channels) }
    val matches = remember(rows, term) { if (term.isEmpty()) null else searchTree(rows, term) }
    val current = remember(channels) {
        channels.firstOrNull { channel -> channel.members.any(LiveMember::self) }
    }
    val location = remember(channels) {
        generateSequence(current) { channel -> channel.parent?.let(byId::get) }.take(channels.size)
            .toList().asReversed().joinToString(" › ") { it.name }
    }

    val list = remember(term) { LazyListState() }

    LazyColumn(modifier.fillMaxWidth(), state = list, contentPadding = PaddingValues(vertical = 8.dp)) {
        if (current != null) {
            item(key = "location") {
                val locationModifier = if (renderedSelection == null) Modifier else Modifier.testTag("live-location")
                Column(locationModifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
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
        if (matches?.isEmpty() == true) {
            item(key = "no-matches") {
                SectionLabel(
                    "No matching channels or members",
                    Modifier.padding(horizontal = 16.dp, vertical = 8.dp)
                        .semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
        } else if (rows.isEmpty()) {
            item { SectionLabel("No channels available", Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
        }
        for (row in rows) {
            val channel = row.channel
            val members = if (matches == null) channel.members else matches[channel.id] ?: continue
            val depth = row.depth
            val parentName = channel.parent?.let(byId::get)?.name
            val indent = minOf(depth, MaxChannelIndent) * 12
            item(key = "channel:${channel.id}", contentType = "channel") {
                val selection = if (channel.id == renderedSelection?.channel) {
                    Modifier.testTag("live-selectable-channel").clickable {
                        val currentSelection = selectableChannel()
                        if (currentSelection === renderedSelection && currentSelection.channel == channel.id) {
                            onChannelSelected(channel.id)
                        }
                    }
                } else Modifier
                Column(
                    Modifier.fillMaxWidth()
                        .then(selection)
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
            if (matches == null && members.isEmpty()) {
                item(key = "empty:${channel.id}", contentType = "empty") {
                    Text(
                        "No visible members",
                        modifier = Modifier.padding(start = memberIndent, end = 16.dp, top = 4.dp, bottom = 4.dp),
                        color = palette.secondary,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
            items(members, key = { "member:${channel.id}:${it.id}" }, contentType = { "member" }) { member ->
                val marker = if (renderedSelection != null && member.self) Modifier.testTag("live-self") else Modifier
                LiveMemberRow(member, marker.padding(start = memberIndent, end = 16.dp, top = 4.dp, bottom = 4.dp))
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

private fun searchTree(rows: List<LiveChannelRow>, term: String): Map<Long, List<LiveMember>> = buildMap {
    // Visit descendants first so each matching row can retain its ancestor path.
    for (row in rows.asReversed()) {
        val channel = row.channel
        val members = channel.members.filter { it.name.contains(term, ignoreCase = true) }
        if (channel.id in this || members.isNotEmpty() || channel.name.contains(term, ignoreCase = true)) {
            put(channel.id, members)
            channel.parent?.let { parent -> put(parent, emptyList()) }
        }
    }
}
