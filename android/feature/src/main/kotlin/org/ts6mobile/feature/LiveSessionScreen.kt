package org.ts6mobile.feature

import androidx.compose.foundation.background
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
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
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
                    LiveChannelBrowser(state.channels, onDisconnect, selectableChannel, onChannelSelected)
                } else {
                    LiveConnectionControls(state.phase, state.muted, onConnect, onDisconnect)
                }
            }
        }
    }
}

@Composable
private fun LiveChannelBrowser(
    channels: List<LiveChannel>,
    onDisconnect: () -> Unit,
    selectableChannel: () -> LiveChannelSelection?,
    onChannelSelected: (Long) -> Unit,
) {
    var query by remember { mutableStateOf("") }
    val term = query.trim()
    val browseListState = remember { LazyListState() }
    val listState = if (term.isEmpty()) browseListState else remember(term) { LazyListState() }
    val current = remember(channels) {
        channels.firstOrNull { channel -> channel.members.any(LiveMember::self) }
    }
    val byId = remember(channels) { channels.associateBy(LiveChannel::id) }
    val rows = remember(channels) { channelRows(channels) }
    val location = remember(channels, current) {
        generateSequence(current) { channel -> channel.parent?.let(byId::get) }.take(channels.size)
            .toList().asReversed().joinToString(" › ") { it.name }
    }
    val channelPosition = remember(rows, current) {
        val channel = current ?: return@remember null
        val name = channel.name
        // Reserve the position prefix even for unique names that start with it.
        val hasPositionPrefix = name.length > 1 && name[0] == '#' && name[1] in '0'..'9'
        val index = rows.indexOfFirst { it.channel.id == channel.id }
        (index + 1).takeIf { index >= 0 && (hasPositionPrefix || rows.count { it.channel.name == name } > 1) }
    }
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val compact = maxHeight < 240.dp
        val wide = maxWidth >= 480.dp
        val beside = compact && (wide || maxHeight < 96.dp)
        val showRail = !compact && maxWidth >= 300.dp
        Row(Modifier.fillMaxSize()) {
            if (showRail) CurrentServerRail()
            Layout(
                modifier = Modifier.weight(1f).fillMaxHeight(),
                content = {
                    Box {
                        if (!compact) {
                            Text(
                                "Server",
                                Modifier.padding(
                                    horizontal = DesignTokens.spaceMargin, vertical = DesignTokens.spaceCompact,
                                ).semantics { heading() },
                                style = MaterialTheme.typography.headlineSmall,
                            )
                        }
                    }
                    LiveChannelSearch(query, { query = it }, beside)
                    BoxWithConstraints(Modifier.fillMaxWidth()) {
                        if (maxHeight >= DesignTokens.spaceSection) {
                            LiveChannelTree(
                                rows, byId, current, location, term, listState, selectableChannel, onChannelSelected,
                            )
                        }
                    }
                    LiveMutedBar(current?.name, location, channelPosition, onDisconnect, compact, wide)
                },
            ) { measurables, limits ->
                val (heading, search, roster, connection) = measurables
                // Keep the editor mounted through IME resize, and reserve Stop before the roster.
                val width = limits.maxWidth
                val height = limits.maxHeight
                val connectionWidth = if (beside) {
                    (width - 120.dp.roundToPx()).coerceAtLeast(width / 2).coerceAtMost(240.dp.roundToPx())
                } else width
                val loose = limits.copy(minWidth = 0, minHeight = 0)
                val controls = connection.measure(loose.copy(maxWidth = connectionWidth))
                val field = search.measure(
                    loose.copy(
                        maxWidth = if (beside) width - connectionWidth else width,
                        maxHeight = if (beside) height else height - controls.height,
                    ),
                )
                val sharedHeight = maxOf(controls.height, field.height)
                val remaining = height - if (beside) sharedHeight else controls.height + field.height
                val title = heading.measure(loose.copy(maxHeight = remaining))
                val rosterHeight = remaining - title.height
                val tree = roster.measure(loose.copy(minHeight = rosterHeight, maxHeight = rosterHeight))
                layout(width, height) {
                    if (compact) {
                        // Keep the controls at the top of the visible pane while the IME resizes it.
                        controls.placeRelative(0, 0)
                        if (beside) field.placeRelative(connectionWidth, 0) else field.placeRelative(0, controls.height)
                        tree.placeRelative(0, height - rosterHeight)
                    } else {
                        title.placeRelative(0, 0)
                        field.placeRelative(0, title.height)
                        tree.placeRelative(0, title.height + field.height)
                        controls.placeRelative(0, height - controls.height)
                    }
                }
            }
        }
    }
}

@Composable
private fun CurrentServerRail() {
    val palette = LocalPalette.current
    Box(
        Modifier.width(DesignTokens.sizeRail).fillMaxHeight().background(palette.rail)
            .padding(top = DesignTokens.spaceCompact),
        contentAlignment = Alignment.TopCenter,
    ) {
        RidgeArt(
            Modifier.size(DesignTokens.targetAndroid).clip(corners)
                .border(DesignTokens.sizeStroke, palette.accent, corners)
                .semantics { contentDescription = "Current server" },
        )
    }
}

@Composable
private fun LiveMutedBar(
    room: String?,
    location: String,
    channelPosition: Int?,
    onDisconnect: () -> Unit,
    compact: Boolean,
    wide: Boolean,
) {
    val palette = LocalPalette.current
    val style = MaterialTheme.typography.labelLarge.copy(lineHeight = TextUnit.Unspecified)
    val inset = if (compact) Modifier else Modifier.padding(
        start = DesignTokens.spaceRelated, end = DesignTokens.spaceRelated, bottom = DesignTokens.spaceCompact,
    )
    Row(
        Modifier.fillMaxWidth().then(inset).background(palette.raised, corners)
            .padding(horizontal = DesignTokens.spaceCompact),
        horizontalArrangement = Arrangement.spacedBy(DesignTokens.spaceUnit),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (!compact) Symbol(Glyph.MicOff, tint = palette.danger)
        Column(Modifier.weight(1f).padding(vertical = if (compact) 0.dp else DesignTokens.spaceUnit)) {
            if (!compact && room != null) {
                val placement = if (channelPosition == null) room else "#$channelPosition $location"
                Box(Modifier.clearAndSetSemantics { contentDescription = "Current channel: $placement" }) {
                    Text(
                        placement,
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = if (channelPosition == null) 1 else 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            Text(
                if (wide) "Mic muted" else "Muted",
                modifier = Modifier.semantics {
                    contentDescription = "Microphone muted"
                    liveRegion = LiveRegionMode.Polite
                },
                color = palette.secondary,
                style = if (wide) style else MaterialTheme.typography.labelMedium.copy(lineHeight = TextUnit.Unspecified),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        TextButton(
            onClick = onDisconnect,
            modifier = Modifier.defaultMinSize(DesignTokens.targetAndroid, DesignTokens.targetAndroid)
                .semantics { text = AnnotatedString("Stop connection") },
            shape = corners,
            contentPadding = PaddingValues(horizontal = DesignTokens.spaceCompact),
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
private fun LiveChannelSearch(query: String, onQueryChange: (String) -> Unit, beside: Boolean) {
    val palette = LocalPalette.current
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    var focused by remember { mutableStateOf(false) }
    val style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink, lineHeight = TextUnit.Unspecified)

    BasicTextField(
        value = query,
        onValueChange = onQueryChange,
        modifier = Modifier.fillMaxWidth()
            .padding(horizontal = if (beside) DesignTokens.spaceUnit else DesignTokens.spaceRelated)
            .onFocusChanged { focused = it.isFocused }
            .semantics { contentDescription = "Search channels and members" }
            .background(palette.raised, corners)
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
                Modifier.fillMaxWidth().defaultMinSize(minHeight = DesignTokens.targetAndroid),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (!beside) {
                    Symbol(Glyph.Search, Modifier.padding(start = DesignTokens.spaceRelated))
                }
                Box(
                    Modifier.weight(1f)
                        .padding(start = 12.dp, end = if (query.isEmpty()) 12.dp else 4.dp)
                        .testTag(LiveSearchEditorTag),
                ) {
                    if (query.isEmpty()) {
                        Text(
                            if (beside) "Search" else "Find a person or channel",
                            Modifier.clearAndSetSemantics {},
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
    rows: List<LiveChannelRow>,
    byId: Map<Long, LiveChannel>,
    current: LiveChannel?,
    location: String,
    term: String,
    listState: LazyListState,
    selectableChannel: () -> LiveChannelSelection?,
    onChannelSelected: (Long) -> Unit,
) {
    val palette = LocalPalette.current
    val renderedSelection = selectableChannel()
    val matches = remember(rows, term) { if (term.isEmpty()) null else searchTree(rows, term) }

    LazyColumn(
        Modifier.fillMaxSize(),
        state = listState,
        contentPadding = PaddingValues(horizontal = DesignTokens.spaceRelated, vertical = DesignTokens.spaceCompact),
    ) {
        if (current != null) {
            item(key = "location") {
                val locationModifier = if (renderedSelection == null) Modifier else Modifier.testTag("live-location")
                Column(locationModifier.fillMaxWidth().padding(DesignTokens.spaceCompact)) {
                    SectionLabel("Your location")
                    Text(location, style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
        item(key = "channels") {
            SectionLabel(
                "Channels",
                Modifier.padding(DesignTokens.spaceCompact).semantics { heading() },
            )
        }
        if (matches?.isEmpty() == true) {
            item(key = "no-matches") {
                SectionLabel(
                    "No matching channels or members",
                    Modifier.padding(DesignTokens.spaceCompact)
                        .semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
        } else if (rows.isEmpty()) {
            item { SectionLabel("No channels available", Modifier.padding(DesignTokens.spaceCompact)) }
        }
        for (row in rows) {
            val channel = row.channel
            val members = if (matches == null) channel.members else matches[channel.id] ?: continue
            val depth = row.depth
            val parentName = channel.parent?.let(byId::get)?.name
            val indent = DesignTokens.spaceRelated * minOf(depth, MaxChannelIndent)
            val here = channel.id == current?.id
            item(key = "channel:${channel.id}", contentType = "channel") {
                val selection = if (channel.id == renderedSelection?.channel) {
                    Modifier.testTag("live-selectable-channel")
                        .clickable(role = Role.Button, onClickLabel = "Open channel chat") {
                            val currentSelection = selectableChannel()
                            if (currentSelection === renderedSelection && currentSelection.channel == channel.id) {
                                onChannelSelected(channel.id)
                            }
                        }
                } else Modifier
                val highlight = if (here) Modifier.background(palette.live.copy(alpha = 0.12f)) else Modifier
                Row(
                    Modifier.fillMaxWidth()
                        .padding(start = indent)
                        .clip(corners)
                        .then(highlight)
                        .then(selection)
                        .defaultMinSize(minHeight = DesignTokens.sizeRoomRow)
                        .padding(DesignTokens.spaceCompact)
                        .semantics(mergeDescendants = true) {
                            heading()
                            if (parentName != null && depth <= MaxChannelIndent) {
                                stateDescription = "Inside $parentName"
                            }
                        },
                    horizontalArrangement = Arrangement.spacedBy(DesignTokens.spaceRelated),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Symbol(Glyph.Headphones, tint = if (here) palette.live else palette.secondary)
                    Column(Modifier.weight(1f)) {
                        Text(
                            channel.name,
                            style = MaterialTheme.typography.bodyLarge,
                            color = if (here) palette.live else palette.ink,
                        )
                        if (here) {
                            Text("Current channel", color = palette.live, style = MaterialTheme.typography.labelMedium)
                        }
                        if (depth > MaxChannelIndent && parentName != null) {
                            Text("Inside $parentName", color = palette.secondary, style = MaterialTheme.typography.bodyMedium)
                        }
                    }
                }
            }
            val memberIndent = DesignTokens.spaceSection + indent
            if (matches == null && members.isEmpty()) {
                item(key = "empty:${channel.id}", contentType = "empty") {
                    Text(
                        "No visible members",
                        modifier = Modifier.padding(
                            start = memberIndent, end = DesignTokens.spaceCompact, bottom = DesignTokens.spaceUnit,
                        ),
                        color = palette.secondary,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
            items(members, key = { "member:${channel.id}:${it.id}" }, contentType = { "member" }) { member ->
                val marker = if (renderedSelection != null && member.self) Modifier.testTag("live-self") else Modifier
                LiveMemberRow(member, marker.padding(start = memberIndent, end = DesignTokens.spaceCompact))
            }
        }
    }
}

@Composable
private fun LiveMemberRow(member: LiveMember, modifier: Modifier) {
    val palette = LocalPalette.current
    val portrait = Portrait.entries[(member.id % Portrait.entries.size).toInt()]
    Row(
        modifier.fillMaxWidth().padding(vertical = DesignTokens.spaceUnit).semantics(mergeDescendants = true) {
            if (member.self) stateDescription = "Microphone muted"
        },
        horizontalArrangement = Arrangement.spacedBy(DesignTokens.spaceRelated),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Avatar(portrait, Modifier.size(DesignTokens.radiusSheet))
        Column(Modifier.weight(1f)) {
            Text(member.name, style = MaterialTheme.typography.bodyLarge)
            if (member.self) {
                Text("You", color = palette.live, style = MaterialTheme.typography.labelMedium)
            }
        }
        if (member.self) Symbol(Glyph.MicOff, tint = palette.danger)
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
