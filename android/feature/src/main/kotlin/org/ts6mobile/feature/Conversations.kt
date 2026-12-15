package org.ts6mobile.feature

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.BoxWithConstraintsScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusDirection
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isAltPressed
import androidx.compose.ui.input.key.isCtrlPressed
import androidx.compose.ui.input.key.isMetaPressed
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

internal const val InboxSearchTag = "inbox-search"
internal const val ChatSearchTag = "chat-search"
internal const val ComposerTag = "message-composer"

@Composable
internal fun ServerRail(
    page: Page,
    server: String,
    name: String,
    portrait: Portrait,
    online: Boolean,
    inVoice: Boolean,
    unread: Int,
    openInbox: () -> Unit,
    openServer: () -> Unit,
    add: () -> Unit,
    openProfile: () -> Unit,
) {
    val p = LocalPalette.current
    Column(
        Modifier.width(64.dp).fillMaxHeight().background(p.rail).padding(vertical = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Column(
            Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            RailButton("Messages", page == Page.Inbox, openInbox) {
                Symbol(Glyph.Messages, tint = if (page == Page.Inbox) p.accent else p.ink)
                if (unread > 0 && LocalDensity.current.fontScale < 1.4f) {
                    Box(
                        Modifier.align(Alignment.BottomEnd).background(p.accent, CircleShape).padding(horizontal = 5.dp),
                    ) {
                        Text(unread.toString(), color = p.onAccent, style = MaterialTheme.typography.labelMedium)
                    }
                }
            }
            Rule(Modifier.width(26.dp))
            RailButton(
                label = "$server server, ${if (online) "demo online" else "demo offline"}",
                current = page == Page.Tree || page == Page.Stage,
                action = openServer,
            ) {
                Box(Modifier.fillMaxSize().clip(corners)) {
                    RidgeArt(Modifier.fillMaxSize())
                    if (inVoice) Box(
                        Modifier.align(Alignment.BottomEnd).padding(4.dp).size(9.dp)
                            .background(p.live, CircleShape).border(1.dp, p.rail, CircleShape),
                    )
                }
            }
            RailButton("Add server", false, add) { Symbol(Glyph.Plus, tint = p.live) }
        }
        Spacer(Modifier.weight(1f))
        Rule(Modifier.width(26.dp).padding(vertical = 8.dp))
        RailButton("Profile, $name", page == Page.Profile || page == Page.Settings, openProfile) {
            Avatar(portrait, Modifier.size(40.dp))
        }
    }
}

@Composable
private fun RailButton(
    label: String,
    current: Boolean,
    action: () -> Unit,
    content: @Composable androidx.compose.foundation.layout.BoxScope.() -> Unit,
) {
    val p = LocalPalette.current
    val background by animateColorAsState(
        if (current) p.raised else p.field,
        animationSpec = tween(durationMillis = 120), label = "Rail selection",
    )
    Box(Modifier.width(64.dp), contentAlignment = Alignment.Center) {
        if (current) Box(
            Modifier.align(Alignment.CenterStart).width(3.dp).height(26.dp)
                .background(p.accent, RoundedRailIndicator),
        )
        Box(
            Modifier.size(48.dp).clip(corners).background(background)
                .clickable(role = Role.Button, onClick = action)
                .semantics { contentDescription = label; selected = current },
            contentAlignment = Alignment.Center,
            content = content,
        )
    }
}

private val RoundedRailIndicator = androidx.compose.foundation.shape.RoundedCornerShape(3.dp)

@Composable
internal fun PageTitle(
    title: String,
    detail: String,
    leading: @Composable (() -> Unit)? = null,
    trailing: @Composable (() -> Unit)? = null,
) {
    val p = LocalPalette.current
    val largeText = LocalDensity.current.fontScale >= 1.6f
    Column(Modifier.fillMaxWidth()) {
        Row(
            Modifier.fillMaxWidth().defaultMinSize(minHeight = 64.dp).padding(start = 8.dp, end = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            leading?.invoke()
            Column(Modifier.weight(1f).padding(horizontal = 8.dp, vertical = 6.dp)) {
                Text(title, style = MaterialTheme.typography.headlineSmall, color = p.ink, modifier = Modifier.semantics { heading() })
                Text(detail, color = p.secondary, style = MaterialTheme.typography.bodyMedium)
            }
            if (!largeText) trailing?.invoke()
        }
        if (largeText && trailing != null) {
            Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), horizontalArrangement = Arrangement.End) {
                trailing()
            }
        }
    }
}

@Composable
internal fun Finder(
    query: String,
    update: (String) -> Unit,
    label: String,
    modifier: Modifier = Modifier,
    short: Boolean = false,
    showSearchIcon: Boolean = true,
) {
    val p = LocalPalette.current
    val fieldStyle = if (short) MaterialTheme.typography.bodyMedium.copy(lineHeight = TextUnit.Unspecified)
    else MaterialTheme.typography.bodyLarge
    OutlinedTextField(
        value = query,
        onValueChange = update,
        label = if (short) null else { { Text(label) } },
        placeholder = if (short) { { Text(label, style = fieldStyle, maxLines = 1, overflow = TextOverflow.Ellipsis) } } else null,
        modifier = modifier.fillMaxWidth().semantics { if (short) contentDescription = label },
        shape = corners,
        singleLine = true,
        leadingIcon = if (showSearchIcon) { { Symbol(Glyph.Search, tint = p.secondary) } } else null,
        trailingIcon = if (query.isEmpty()) null else {
            { GlyphButton(Glyph.Close, "Clear search", { update("") }) }
        },
        textStyle = fieldStyle,
    )
}

// Keep both focus targets mounted while the keyboard changes the available height.
@Composable
private fun SearchLayout(
    modifier: Modifier,
    searching: Boolean = true,
    minControlWidth: Dp = 152.dp,
    controls: @Composable () -> Unit,
    results: @Composable BoxWithConstraintsScope.() -> Unit,
) {
    Layout(
        modifier = modifier,
        content = {
            Column { controls() }
            BoxWithConstraints(content = results)
        },
    ) { children, limits ->
        val width = limits.maxWidth
        val height = limits.maxHeight
        // A call can leave less than one field of height in each split pane.
        val landscape = height < 144.dp.roundToPx() && width >= 480.dp.roundToPx()
        val singleRow = height < 104.dp.roundToPx() && width >= (minControlWidth + 96.dp).roundToPx()
        val beside = searching && (landscape || singleRow)
        val fieldWidth = if (beside) maxOf(width / 2, minControlWidth.roundToPx()) else width
        val field = children[0].measure(Constraints(minWidth = fieldWidth, maxWidth = fieldWidth, maxHeight = height))
        val x = if (beside) fieldWidth else 0
        val y = if (beside) 0 else field.height
        val list = children[1].measure(Constraints.fixed(width - x, height - y))
        layout(width, height) {
            field.placeRelative(0, 0)
            list.placeRelative(x, y)
        }
    }
}

@Composable
internal fun SearchPane(
    minControlWidth: Dp = 152.dp,
    controls: @Composable (short: Boolean) -> Unit,
    results: @Composable BoxWithConstraintsScope.(Modifier, short: Boolean) -> Unit,
) = BoxWithConstraints(Modifier.fillMaxSize()) {
    val short = maxHeight < 240.dp
    SearchLayout(Modifier.fillMaxSize(), minControlWidth = minControlWidth, controls = { controls(short) }) {
        results(Modifier.fillMaxSize(), short)
    }
}

@Composable
internal fun Inbox(
    adapter: SessionAdapter,
    state: SessionState,
    query: String,
    search: (String) -> Unit,
    scroll: ScrollState,
    openChat: (ThreadId) -> Unit,
    openStage: () -> Unit,
) {
    val p = LocalPalette.current
    val candidates = adapter.findInboxThreads(state, query)
    val title: @Composable () -> Unit = {
        PageTitle("Messages", if (state.online) "Local demo" else "Local demo · Offline")
    }
    SearchPane(controls = { short ->
        if (!short) title()
        val label = if (short || LocalDensity.current.fontScale >= 1.6f) "Search messages" else "Search on this device"
        Finder(
            query, search, label, Modifier.padding(horizontal = 16.dp).testTag(InboxSearchTag),
            short = short, showSearchIcon = !short,
        )
    }) { modifier, short ->
        val narrow = maxWidth < 200.dp
        Column(modifier.verticalScroll(scroll).padding(vertical = 12.dp)) {
            if (short && query.isBlank()) title()
            val connected = adapter.rooms.firstOrNull { it.id == state.call?.room }
            if (connected != null && query.isBlank()) {
                Row(
                    Modifier.padding(horizontal = 12.dp, vertical = 4.dp).fillMaxWidth().clip(corners)
                        .background(p.raised).clickable(role = Role.Button, onClick = openStage).padding(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    VoiceBars()
                    Column(Modifier.weight(1f)) {
                        Text(connected.title, color = p.ink, style = MaterialTheme.typography.titleMedium)
                        Text(
                            if (state.call?.mic == Mic.On) "Demo voice · Mic on" else "Demo voice · Mic off",
                            color = p.live, style = MaterialTheme.typography.bodyMedium,
                        )
                    }
                    Symbol(Glyph.Expand, tint = p.live)
                }
            }
            if (candidates.isEmpty()) {
                EmptyState("No matching conversations", "Try a person’s name or a word from a message.")
            } else {
                candidates.forEach { thread ->
                    val last = adapter.messages(state, thread.id).lastOrNull()
                    val unread = thread.unreadCount(state)
                    Row(
                        Modifier.fillMaxWidth().defaultMinSize(minHeight = 64.dp)
                            .clickable(role = Role.Button) { openChat(thread.id) }
                            .semantics { if (unread > 0) stateDescription = "$unread unread" }
                            .padding(horizontal = if (narrow) 4.dp else 16.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(if (narrow) 4.dp else 12.dp),
                    ) {
                        if (!narrow) {
                            if (thread.portrait != null) Avatar(thread.portrait, Modifier.size(40.dp))
                            else Symbol(Glyph.Hash, Modifier.size(40.dp).padding(9.dp))
                        }
                        Column(Modifier.weight(1f)) {
                            Text(thread.title, color = p.ink, style = MaterialTheme.typography.titleMedium)
                            val prefix = if (last?.fromSelf == true) "You: " else ""
                            Text(
                                prefix + (last?.body ?: "No messages"), color = p.secondary,
                                style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis,
                            )
                        }
                        Column(horizontalAlignment = Alignment.End) {
                            Text(if (last?.local == true) "Now" else thread.recency, color = p.secondary, style = MaterialTheme.typography.labelMedium)
                            if (unread > 0) {
                                Text(
                                    unread.toString(), color = p.onAccent, style = MaterialTheme.typography.labelMedium,
                                    modifier = Modifier.background(p.accent, CircleShape).padding(horizontal = 6.dp),
                                )
                            }
                        }
                    }
                    Rule(Modifier.padding(start = if (narrow) 4.dp else 68.dp, end = 16.dp))
                }
            }
        }
    }
}

@Composable
internal fun ChannelTree(
    adapter: SessionAdapter,
    state: SessionState,
    query: String,
    search: (String) -> Unit,
    scroll: ScrollState,
    collapsed: Set<String>,
    toggleGroup: (String) -> Unit,
    selectedRoom: RoomId?,
    openRoom: (Room) -> Unit,
    chat: (ThreadId) -> Unit,
    connection: () -> Unit,
    member: (Member) -> Unit,
) {
    val p = LocalPalette.current
    val term = query.trim()
    val serverThread = adapter.threads.firstOrNull { it.id == adapter.serverThread }
    val groups = adapter.rooms.filter { room ->
        room.title.contains(term, ignoreCase = true) || room.members.any { it.name.contains(term, ignoreCase = true) }
    }.groupBy { it.group }
    val sections = if (term.isEmpty() && serverThread != null && adapter.serverChatGroup !in groups) {
        mapOf(adapter.serverChatGroup to emptyList<Room>()) + groups
    } else groups
    val fontScale = LocalDensity.current.fontScale
    val title: @Composable () -> Unit = {
        PageTitle(
            adapter.serverName, if (state.online) "Demo server" else "Demo server · Offline",
            trailing = { GlyphButton(Glyph.More, "Demo connection", connection) },
        )
    }
    SearchPane(controls = { short ->
        if (!short) title()
        val label = if (short || fontScale >= 1.6f) "Search server" else "Find a channel or person"
        Finder(query, search, label, Modifier.padding(horizontal = 16.dp), short = short, showSearchIcon = !short)
    }) { modifier, short ->
        Column(modifier.verticalScroll(scroll).padding(vertical = 12.dp)) {
            if (short) title()
            if (!state.online) {
                TextButton(onClick = connection, modifier = Modifier.padding(horizontal = 8.dp)) { Text("Restore demo connection") }
            }
            if (sections.isEmpty()) EmptyState("No channels or people found", "Try another search.")
            sections.forEach { (group, rooms) ->
                val expanded = group !in collapsed || term.isNotEmpty()
                Row(
                    Modifier.fillMaxWidth().defaultMinSize(minHeight = 48.dp)
                        .clickable(enabled = term.isEmpty(), role = Role.Button) { toggleGroup(group) }
                        .semantics { stateDescription = if (expanded) "Expanded" else "Collapsed" }
                        .padding(horizontal = 16.dp),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Symbol(if (expanded) Glyph.Down else Glyph.Chevron, Modifier.size(13.dp))
                    SectionLabel(group.uppercase(), Modifier.semantics { heading() })
                }
                if (expanded && group == adapter.serverChatGroup && term.isEmpty()) {
                    serverThread?.let { thread ->
                        LabeledRow(thread.title, glyph = Glyph.Hash, onClick = { chat(thread.id) })
                    }
                }
                if (expanded) rooms.forEach { room ->
                    val connected = state.call?.room == room.id
                    RoomRow(room, selectedRoom == room.id, connected, openRoom)
                    val visibleMembers = when {
                        !state.online -> emptyList()
                        connected || selectedRoom == room.id || room.previewMembers -> room.members
                        term.isNotBlank() -> room.members.filter { it.name.contains(term, ignoreCase = true) }
                        else -> emptyList()
                    }
                    visibleMembers.forEach { person ->
                        Row(
                            Modifier.fillMaxWidth().defaultMinSize(minHeight = 48.dp)
                                .clickable(role = Role.Button) { member(person) }
                                .padding(start = if (fontScale >= 1.6f) 20.dp else 52.dp, end = 12.dp, top = 4.dp, bottom = 4.dp),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Avatar(person.portrait, Modifier.size(26.dp))
                            Text(person.name, Modifier.weight(1f), color = p.secondary, style = MaterialTheme.typography.bodyMedium)
                            if (connected && person.portrait == room.demoSpeaker && !state.call.deafened) {
                                VoiceBars(Modifier.size(16.dp).semantics { contentDescription = "Demo speaking" })
                            }
                        }
                    }
                }
                Rule(Modifier.padding(horizontal = 16.dp))
            }
        }
    }
}

@Composable
private fun RoomRow(room: Room, selectedRoom: Boolean, connected: Boolean, openRoom: (Room) -> Unit) {
    val p = LocalPalette.current
    val selectedTint = if (selectedRoom) p.accent else p.ink
    val background by animateColorAsState(
        if (selectedRoom) p.raised else Color.Transparent, animationSpec = tween(120), label = "Channel selection",
    )
    Row(
        Modifier.padding(horizontal = 8.dp).fillMaxWidth().defaultMinSize(minHeight = 48.dp).clip(corners)
            .background(background).clickable(role = Role.Button) { openRoom(room) }
            .semantics {
                selected = selectedRoom
                stateDescription = when {
                    connected -> "Current demo voice room"
                    room.restricted -> "Restricted room"
                    else -> "${room.members.size} sample members"
                }
            }.padding(start = 12.dp, end = 10.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Box(
            Modifier.width(3.dp).height(22.dp)
                .background(if (selectedRoom) p.accent else Color.Transparent, RoundedRailIndicator),
        )
        Symbol(if (room.restricted) Glyph.Lock else Glyph.Room, Modifier.size(19.dp), selectedTint)
        Column(Modifier.weight(1f)) {
            Text(room.title, color = selectedTint, style = MaterialTheme.typography.titleMedium)
            if (connected) Text("In demo voice", color = p.live, style = MaterialTheme.typography.bodyMedium)
        }
        Text(room.members.size.toString(), color = p.secondary, style = MaterialTheme.typography.labelMedium)
    }
}

internal class ChatViewState {
    var searchOpen by mutableStateOf(false)
    var query by mutableStateOf("")
    var firstVisibleItemIndex = 0
    var firstVisibleItemScrollOffset = 0
}

@Composable
internal fun Chat(
    thread: Thread,
    viewState: ChatViewState,
    messages: List<Message>,
    firstUnreadMessageId: String?,
    online: Boolean,
    draft: String,
    viewportHeight: Dp,
    roomAccess: Boolean,
    edit: (String) -> Unit,
    send: () -> Unit,
    back: () -> Unit,
) {
    val p = LocalPalette.current
    val short = viewportHeight < 360.dp
    // Keep navigation and the active field on one row when the IME leaves little height.
    val searchOpen = viewState.searchOpen
    val inlineEditor = viewportHeight < 128.dp
    val query = viewState.query
    var followSend by remember(viewState) { mutableStateOf(false) }
    var focusSearch by remember(viewState) { mutableStateOf(false) }
    val searchFocus = remember(viewState) { FocusRequester() }
    val draftFocus = remember(viewState) { FocusRequester() }
    var restoreDraftFocus by remember(viewState) { mutableStateOf(false) }
    val list = remember(viewState) {
        LazyListState(viewState.firstVisibleItemIndex, viewState.firstVisibleItemScrollOffset)
    }
    DisposableEffect(viewState, list) {
        onDispose {
            viewState.firstVisibleItemIndex = list.firstVisibleItemIndex
            viewState.firstVisibleItemScrollOffset = list.firstVisibleItemScrollOffset
        }
    }
    val scope = rememberCoroutineScope()
    val matching = messages.filter {
        it.body.contains(query.trim(), ignoreCase = true) || it.sender.name.contains(query.trim(), ignoreCase = true)
    }
    val focus = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    val largeType = LocalDensity.current.fontScale >= 1.6f
    val canSend = online && roomAccess && draft.isNotBlank()
    val accessNotice = when {
        !online -> "Offline · Your draft stays here"
        !roomAccess -> Outcome.RoomRequired.message
        else -> null
    }
    val inlineAccessNotice = if (short) accessNotice else null
    val latestMessageId = matching.lastOrNull()?.id
    val canJumpToLatest = latestMessageId != null && query.isBlank() && list.canScrollBackward
    val jumpToLatest: () -> Unit = { scope.launch { list.scrollToItem(0) } }
    val toggleSearch: () -> Unit = {
        if (searchOpen) viewState.query = ""
        focusSearch = !searchOpen
        viewState.searchOpen = !searchOpen
    }
    val searchGlyph = if (searchOpen) Glyph.Close else Glyph.Search
    val searchLabel = if (searchOpen) "Close chat search" else "Search this conversation"
    LaunchedEffect(focusSearch) {
        if (focusSearch) {
            searchFocus.requestFocus()
            focusSearch = false
        }
    }
    // On short screens the draft is absent during search. Wait for it to return.
    LaunchedEffect(searchOpen, restoreDraftFocus) {
        if (restoreDraftFocus && !searchOpen) {
            draftFocus.requestFocus()
            restoreDraftFocus = false
        }
    }
    LaunchedEffect(viewState, messages.size) {
        if (followSend && matching.isNotEmpty()) {
            followSend = false
            list.scrollToItem(0)
        }
    }
    Column(
        Modifier.fillMaxSize().onPreviewKeyEvent { event ->
            if (event.type != KeyEventType.KeyDown || event.isAltPressed || event.isMetaPressed) {
                return@onPreviewKeyEvent false
            }
            when {
                event.key == Key.F && event.isCtrlPressed && !event.isShiftPressed -> {
                    if (searchOpen) searchFocus.requestFocus() else toggleSearch()
                    true
                }
                event.key == Key.Escape && searchOpen -> {
                    restoreDraftFocus = true
                    toggleSearch()
                    true
                }
                else -> false
            }
        },
    ) {
        if (short && !inlineEditor) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                GlyphButton(Glyph.Back, "Back", back)
                Column(Modifier.weight(1f)) {
                    Text(
                        thread.title, modifier = Modifier.semantics { heading() },
                        color = p.ink, style = MaterialTheme.typography.titleMedium,
                        maxLines = 1, overflow = TextOverflow.Ellipsis,
                    )
                    if (!largeType) Text("${thread.scope} · Demo", color = p.secondary, style = MaterialTheme.typography.labelMedium)
                }
                if (canJumpToLatest) GlyphButton(Glyph.Down, "Jump to latest", jumpToLatest)
                GlyphButton(searchGlyph, searchLabel, toggleSearch)
            }
        } else if (!short) PageTitle(
            thread.title, "${thread.scope} · Demo",
            leading = { GlyphButton(Glyph.Back, "Back", back) },
            trailing = { GlyphButton(searchGlyph, searchLabel, toggleSearch) },
        )
        val searchWidth = if (inlineEditor) 224.dp else 168.dp
        SearchLayout(Modifier.weight(1f).fillMaxWidth(), searching = searchOpen, minControlWidth = searchWidth, controls = {
            if (searchOpen) {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = if (inlineEditor) 0.dp else 16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (inlineEditor) {
                        Column(
                            Modifier.widthIn(max = 88.dp).defaultMinSize(48.dp, 48.dp).clip(corners)
                                .clickable(role = Role.Button, onClick = back).semantics { contentDescription = "Back" },
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.Center,
                        ) {
                            Symbol(Glyph.Back, Modifier.size(18.dp), p.ink)
                            Text(
                                thread.title, modifier = Modifier.semantics { heading() },
                                color = p.ink, style = MaterialTheme.typography.labelSmall.copy(lineHeight = TextUnit.Unspecified),
                                maxLines = 1, overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                    Finder(
                        query, { viewState.query = it }, "Search messages",
                        Modifier.weight(1f).focusRequester(searchFocus).testTag(ChatSearchTag),
                        short = short, showSearchIcon = !inlineEditor,
                    )
                    if (inlineEditor) GlyphButton(searchGlyph, searchLabel, toggleSearch)
                }
            }
            if (!short && accessNotice != null) ChatAccessNotice(accessNotice, online)
            if (!inlineEditor) Rule()
        }) {
            // Keep filtered history scrollable even when only part of a row fits.
            if (maxHeight >= 48.dp || (searchOpen && maxHeight > 0.dp)) {
                // Keep message widths steady as the inline jump button appears and disappears.
                val inlineJumpSpace = if (inlineEditor && query.isBlank()) 48.dp else 0.dp
                val compactMatch = searchOpen && maxWidth < 240.dp
                LazyColumn(
                    Modifier.fillMaxSize().padding(end = inlineJumpSpace), state = list, reverseLayout = true,
                    verticalArrangement = Arrangement.Top,
                ) {
                    if (latestMessageId == null) {
                        item {
                            Column {
                                EmptyState(
                                    if (query.isBlank()) "No messages yet" else "No messages found",
                                    if (query.isBlank()) "Try the composer with a sample message." else "Try a different search.",
                                )
                                if (inlineAccessNotice != null) ChatAccessNotice(inlineAccessNotice, online)
                            }
                        }
                    } else {
                        items(matching.asReversed(), key = { it.id }) { message ->
                            Column {
                                // Keep the newest message at the bottom of index 0 as access changes.
                                if (inlineAccessNotice != null && message.id == latestMessageId) {
                                    ChatAccessNotice(inlineAccessNotice, online)
                                }
                                if (query.isBlank() && message.id == firstUnreadMessageId) UnreadDivider()
                                MessageRow(message, compactMatch)
                            }
                        }
                        item {
                            SectionLabel("TODAY", Modifier.padding(horizontal = 16.dp, vertical = 14.dp).semantics { heading() })
                        }
                    }
                }
                if (inlineEditor && canJumpToLatest) {
                    GlyphButton(Glyph.Down, "Jump to latest", jumpToLatest, Modifier.align(Alignment.BottomEnd))
                }
            }
        }
        if (!short && canJumpToLatest) {
            TextButton(
                onClick = jumpToLatest,
                modifier = Modifier.align(Alignment.CenterHorizontally),
            ) { Text("Jump to latest") }
        }
        // A short viewport has room for one editable field above the keyboard.
        if (!short || !searchOpen) {
            if (!inlineEditor) Rule()
            val fieldStyle = if (short) MaterialTheme.typography.bodyMedium.copy(lineHeight = TextUnit.Unspecified)
            else MaterialTheme.typography.bodyLarge
            val composerPadding = if (inlineEditor) Modifier else {
                Modifier.padding(horizontal = 12.dp, vertical = if (short) 2.dp else 8.dp)
            }
            Row(
                Modifier.fillMaxWidth().background(p.canvas).then(composerPadding),
                horizontalArrangement = Arrangement.spacedBy(if (inlineEditor) 4.dp else 8.dp),
                verticalAlignment = if (inlineEditor) Alignment.CenterVertically else Alignment.Bottom,
            ) {
                if (inlineEditor) GlyphButton(Glyph.Back, "Back", back)
                // Recreate only the editor on access change. Drop the old IME session
                // while the conversation owner retains the unsent draft.
                key(roomAccess) {
                    OutlinedTextField(
                        value = draft, onValueChange = edit, shape = corners,
                        modifier = Modifier.weight(1f).focusRequester(draftFocus).testTag(ComposerTag).onPreviewKeyEvent { event ->
                            // Multiline text fields otherwise insert a tab into the draft.
                            if (event.type == KeyEventType.KeyDown && event.key == Key.Tab &&
                                !event.isAltPressed && !event.isCtrlPressed && !event.isMetaPressed
                            ) {
                                focus.moveFocus(if (event.isShiftPressed) FocusDirection.Previous else FocusDirection.Next)
                                true
                            } else false
                        }.semantics {
                            if (inlineEditor) {
                                contentDescription = "Message ${thread.title}"
                                if (accessNotice != null) stateDescription = accessNotice
                            } else if (short) contentDescription = "Message"
                        },
                        label = if (short) null else { { Text(if (largeType) "Message" else "Message ${thread.title}") } },
                        placeholder = if (short) {
                            { Text("Message", style = fieldStyle, maxLines = 1, overflow = TextOverflow.Ellipsis) }
                        } else null,
                        // Keep the IME input type stable while its own insets resize the chat.
                        maxLines = if (short) 1 else 4,
                        textStyle = fieldStyle,
                    )
                }
                val sendMessage: () -> Unit = {
                    followSend = query.isBlank() && !list.canScrollBackward
                    send()
                    // Free enough height to read the receipt and message together.
                    if (largeType || short) keyboard?.hide()
                }
                ChatSendButton(thread.title, inlineEditor, canSend && viewportHeight >= 48.dp, sendMessage)
                if (inlineEditor) GlyphButton(searchGlyph, searchLabel, toggleSearch)
            }
        }
    }
}

@Composable
private fun ChatSendButton(destination: String, inline: Boolean, canSend: Boolean, send: () -> Unit) {
    val p = LocalPalette.current
    val style = MaterialTheme.typography.labelMedium.copy(lineHeight = TextUnit.Unspecified)
    val measurer = rememberTextMeasurer()
    // Keep one focus target across IME resizes. Check the label before enabling an
    // inline send because this layout has no other visible recipient.
    BoxWithConstraints(Modifier.widthIn(max = 136.dp).padding(bottom = if (inline) 0.dp else 2.dp)) {
        val labelSpace = with(LocalDensity.current) {
            Constraints(
                maxWidth = (constraints.maxWidth - 2 * 4.dp.roundToPx()).coerceAtLeast(0),
                maxHeight = (constraints.maxHeight - 20.dp.roundToPx() - 3 * 2.dp.roundToPx()).coerceAtLeast(0),
            )
        }
        val enabled = canSend && destination.isNotBlank() && (!inline ||
            !measurer.measure(destination, style, maxLines = 1, constraints = labelSpace).hasVisualOverflow)
        val tint = if (enabled) p.onAccent else p.secondary
        Column(
            Modifier.defaultMinSize(48.dp, 48.dp).clip(corners).background(if (enabled) p.accent else p.field)
                .clickable(enabled = enabled, role = Role.Button, onClickLabel = "Send to $destination", onClick = send)
                .semantics { contentDescription = "Send demo message" }
                .padding(horizontal = 4.dp, vertical = 2.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterVertically),
        ) {
            Symbol(Glyph.Send, Modifier.size(if (inline) 20.dp else 24.dp), tint)
            if (inline) Text(
                destination, color = tint, style = style,
                textAlign = TextAlign.Center, maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun ChatAccessNotice(message: String, online: Boolean) {
    val p = LocalPalette.current
    Text(
        message,
        color = if (online) p.secondary else p.danger,
        style = MaterialTheme.typography.bodyMedium,
        modifier = Modifier.padding(horizontal = 16.dp, vertical = 6.dp).semantics { liveRegion = LiveRegionMode.Polite },
    )
}

@Composable
private fun UnreadDivider() {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Rule(Modifier.weight(1f))
        Text(
            "Unread messages",
            color = LocalPalette.current.accent,
            style = MaterialTheme.typography.labelLarge,
            modifier = Modifier.semantics { heading() },
        )
        Rule(Modifier.weight(1f))
    }
}

@Composable
private fun MessageRow(message: Message, compact: Boolean) {
    val p = LocalPalette.current
    Row(
        Modifier.fillMaxWidth().padding(horizontal = if (compact) 6.dp else 16.dp, vertical = if (compact) 2.dp else 10.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (!compact) Avatar(message.sender.portrait, Modifier.size(34.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(message.sender.name, color = p.ink, style = MaterialTheme.typography.titleMedium)
            Text(
                if (message.local) "Saved in demo · ${message.time}" else message.time,
                color = p.secondary, style = MaterialTheme.typography.labelMedium,
            )
            Text(message.body, color = p.ink, style = MaterialTheme.typography.bodyLarge)
        }
    }
}

@Composable
internal fun EmptyState(title: String, detail: String, modifier: Modifier = Modifier) {
    val p = LocalPalette.current
    Column(modifier.fillMaxWidth().padding(20.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(title, color = p.ink, style = MaterialTheme.typography.titleMedium)
        Text(detail, color = p.secondary, style = MaterialTheme.typography.bodyMedium)
    }
}
