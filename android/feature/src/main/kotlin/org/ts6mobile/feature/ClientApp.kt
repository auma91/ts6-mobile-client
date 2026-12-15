package org.ts6mobile.feature

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlin.time.TimeSource

internal enum class Page { Inbox, Tree, Chat, Stage, Profile, Settings }
internal enum class Appearance(val label: String) { System("System"), Light("Light"), Dark("Dark") }
internal enum class ProfileTab(val label: String) { Profile("Profile"), Identities("Identities") }

private sealed interface Overlay {
    data class Join(val room: Room) : Overlay
    data class Person(val member: Member) : Overlay
    data object Share : Overlay
    data object ShareConsent : Overlay
    data object RoomDetails : Overlay
    data object Microphone : Overlay
    data object Connection : Overlay
    data object Rename : Overlay
    data object About : Overlay
}

/** Entry point for the native, offline Android preview. */
@Composable
fun ClientApp() {
    ClientApp(DemoSessionAdapter)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ClientApp(adapter: SessionAdapter) {
    var session by remember(adapter) { mutableStateOf(adapter.initial()) }
    var navigation by remember { mutableStateOf(listOf(Page.Inbox)) }
    val page = navigation.last()
    var thread by remember { mutableStateOf(ThreadId.Campfire) }
    var overlay by remember { mutableStateOf<Overlay?>(null) }
    var shareOptions by remember { mutableStateOf(ShareOptions()) }
    var inboxQuery by remember { mutableStateOf("") }
    var treeQuery by remember { mutableStateOf("") }
    var settingsQuery by remember { mutableStateOf("") }
    var collapsed by remember { mutableStateOf(emptySet<String>()) }
    var selectedRoom by remember { mutableStateOf<RoomId?>(null) }
    var drafts by remember { mutableStateOf(emptyMap<ThreadId, String>()) }
    var name by remember { mutableStateOf("Kai") }
    var appearance by remember { mutableStateOf(Appearance.System) }
    var watchDemo by remember { mutableStateOf(false) }
    var profileTab by remember { mutableStateOf(ProfileTab.Profile) }
    var memberVolumes by remember { mutableStateOf(emptyMap<Portrait, Float>()) }
    var streamVolume by remember { mutableStateOf(.65f) }
    val inboxScroll = rememberScrollState()
    val treeScroll = rememberScrollState()
    val retainedContent = rememberSaveableStateHolder()

    fun submit(intent: Intent) {
        session = adapter.submit(session, intent)
    }

    fun dismiss() {
        if (overlay == Overlay.ShareConsent) submit(Intent.CancelConsent)
        else submit(Intent.ClearOutcome)
        overlay = null
    }

    fun showPage(target: Page) {
        navigation = navigation.filterNot { it == target } + target
    }

    fun openChat(id: ThreadId) {
        submit(Intent.Read(id))
        thread = id
        showPage(Page.Chat)
        overlay = null
    }

    fun openStage() {
        if (session.call != null) {
            showPage(Page.Stage)
            overlay = null
        }
    }

    fun goBack() {
        if (navigation.size > 1) navigation = navigation.dropLast(1)
    }

    fun openRoom(room: Room) {
        submit(Intent.ClearOutcome)
        selectedRoom = room.id
        overlay = Overlay.Join(room)
    }

    fun leave() {
        submit(Intent.Leave)
        watchDemo = false
        overlay = null
        navigation = navigation.filterNot { it == Page.Stage }.ifEmpty { listOf(Page.Inbox) }
    }

    fun toggleMic() {
        val call = session.call ?: return
        if (call.deafened) return
        submit(Intent.ToggleMic)
        if (session.outcome == Outcome.MicDenied) overlay = Overlay.Microphone
    }

    fun stopShare() {
        submit(Intent.StopShare)
    }

    BackHandler(enabled = page != Page.Inbox && overlay == null, onBack = ::goBack)
    val systemDark = isSystemInDarkTheme()
    val dark = when (appearance) {
        Appearance.System -> systemDark
        Appearance.Light -> false
        Appearance.Dark -> true
    }
    val call = session.call
    val activeRoom = adapter.rooms.firstOrNull { it.id == call?.room }
    var elapsedSeconds by remember(call?.room) { mutableStateOf(0L) }
    LaunchedEffect(call?.room) {
        if (call == null) return@LaunchedEffect
        val joined = TimeSource.Monotonic.markNow()
        while (true) {
            delay(1_000)
            elapsedSeconds = joined.elapsedNow().inWholeSeconds
        }
    }
    val elapsed = "${(elapsedSeconds / 60).toString().padStart(2, '0')}:" +
        (elapsedSeconds % 60).toString().padStart(2, '0')
    ClientTheme(dark) {
        val p = LocalPalette.current
        Surface(color = systemCanvas(systemDark), contentColor = p.ink) {
            BoxWithConstraints(
                Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing.union(WindowInsets.ime))
                    .background(p.canvas),
            ) {
                val split = maxWidth >= 760.dp && LocalDensity.current.fontScale < 1.6f
                val railVisible = page == Page.Inbox || page == Page.Tree || split
                Column(Modifier.fillMaxSize()) {
                    if (call != null && activeRoom != null && page != Page.Stage) {
                        CallStrip(
                            server = adapter.serverName, room = activeRoom, call = call, elapsed = elapsed,
                            expand = ::openStage, mic = ::toggleMic, stop = ::stopShare, leave = ::leave,
                        )
                    }
                    Row(Modifier.weight(1f)) {
                        if (railVisible) {
                            ServerRail(
                                page = page,
                                name = name,
                                online = session.online,
                                inVoice = call != null,
                                unread = adapter.threads.filter { it.id !in session.read }.sumOf { it.unread },
                                openInbox = { navigation = listOf(Page.Inbox) },
                                openServer = { navigation = listOf(Page.Inbox, Page.Tree) },
                                add = { overlay = Overlay.About },
                                openProfile = {
                                    profileTab = ProfileTab.Profile
                                    navigation = navigation.filterNot { it == Page.Settings }
                                    showPage(Page.Profile)
                                },
                            )
                        }
                        if (split && page in listOf(Page.Chat, Page.Stage) && Page.Tree in navigation) {
                            Box(Modifier.width(300.dp).fillMaxHeight()) {
                                ChannelTree(
                                    adapter, session, treeQuery, { treeQuery = it }, treeScroll, collapsed,
                                    { group -> collapsed = if (group in collapsed) collapsed - group else collapsed + group },
                                    selectedRoom, ::openRoom, { openChat(ThreadId.Server) },
                                    { overlay = Overlay.Connection }, { overlay = Overlay.Person(it) },
                                )
                            }
                            Box(Modifier.width(1.dp).fillMaxHeight().background(p.line))
                        }
                        Box(Modifier.weight(1f).fillMaxHeight()) {
                            when (page) {
                                Page.Inbox -> Inbox(
                                    adapter, session, inboxQuery, { inboxQuery = it }, inboxScroll,
                                    ::openChat, ::openStage,
                                )
                                Page.Tree -> ChannelTree(
                                    adapter, session, treeQuery, { treeQuery = it }, treeScroll, collapsed,
                                    { group -> collapsed = if (group in collapsed) collapsed - group else collapsed + group },
                                    selectedRoom, ::openRoom, { openChat(ThreadId.Server) },
                                    { overlay = Overlay.Connection }, { overlay = Overlay.Person(it) },
                                )
                                Page.Chat -> retainedContent.SaveableStateProvider(thread.name) {
                                    Chat(
                                        thread = adapter.threads.first { it.id == thread },
                                        messages = adapter.messages(session, thread),
                                        online = session.online, draft = drafts[thread].orEmpty(),
                                        roomAccess = adapter.rooms.none { it.thread == thread && it.id != session.call?.room },
                                        edit = { drafts = drafts + (thread to it) },
                                        send = {
                                            val draft = drafts[thread].orEmpty()
                                            if (draft.isNotBlank()) {
                                                submit(Intent.Send(thread, draft))
                                                if (session.outcome == null) drafts = drafts - thread
                                            }
                                        },
                                        back = ::goBack,
                                    )
                                }
                                Page.Stage -> if (call != null && activeRoom != null) {
                                    Stage(
                                        server = adapter.serverName, room = activeRoom, call = call, elapsed = elapsed,
                                        watching = watchDemo, volume = streamVolume, updateVolume = { streamVolume = it },
                                        minimize = ::goBack, route = { submit(Intent.ToggleRoute) },
                                        chat = activeRoom.thread?.let { id -> { openChat(id) } },
                                        mic = ::toggleMic, deafen = { submit(Intent.ToggleDeafen) },
                                        share = {
                                            shareOptions = ShareOptions()
                                            overlay = Overlay.Share
                                        },
                                        more = { overlay = Overlay.RoomDetails }, leave = ::leave, stop = ::stopShare,
                                        watch = { watchDemo = it }, member = { overlay = Overlay.Person(it) },
                                    )
                                }
                                Page.Profile -> Profile(
                                    name, adapter.serverName, call != null, profileTab,
                                    { profileTab = it }, ::goBack, { overlay = Overlay.Rename },
                                    {
                                        settingsQuery = ""
                                        showPage(Page.Settings)
                                    },
                                )
                                Page.Settings -> Settings(
                                    query = settingsQuery,
                                    search = { settingsQuery = it },
                                    appearance = appearance,
                                    chooseAppearance = { appearance = it },
                                    micAllowed = session.micAllowed,
                                    openMic = { overlay = Overlay.Microphone },
                                    openConnection = { overlay = Overlay.Connection },
                                    openIdentity = {
                                        profileTab = ProfileTab.Identities
                                        navigation = navigation.filterNot { it == Page.Settings }
                                        showPage(Page.Profile)
                                    },
                                    back = ::goBack,
                                )
                            }
                        }
                    }
                }
            }
        }

        val visibleOverlay = overlay
        if (visibleOverlay != null) {
            ModalBottomSheet(
                onDismissRequest = ::dismiss,
                sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
                containerColor = p.raised,
                contentColor = p.ink,
            ) {
                if (call != null && activeRoom != null) {
                    CallStrip(
                        server = adapter.serverName, room = activeRoom, call = call, elapsed = elapsed,
                        expand = ::openStage,
                        mic = ::toggleMic, stop = ::stopShare, leave = ::leave,
                    )
                }
                when (visibleOverlay) {
                    is Overlay.Join -> JoinSheet(
                        server = adapter.serverName,
                        room = visibleOverlay.room,
                        call = call,
                        online = session.online,
                        outcome = session.outcome,
                        close = ::dismiss,
                        chat = visibleOverlay.room.thread?.let { id -> { openChat(id) } },
                        join = {
                            val target = visibleOverlay.room.id
                            val previous = session.call?.room
                            submit(Intent.Join(target))
                            if (session.outcome == null && session.call?.room == target) {
                                if (previous != target) watchDemo = false
                                openStage()
                            }
                        },
                        retry = { submit(Intent.Reconnect) },
                    )
                    is Overlay.Person -> MemberSheet(
                        member = visibleOverlay.member, name = name,
                        volume = memberVolumes[visibleOverlay.member.portrait] ?: 1f,
                        updateVolume = { memberVolumes = memberVolumes + (visibleOverlay.member.portrait to it) },
                        close = ::dismiss,
                    )
                    Overlay.Share -> ShareSheet(
                        room = requireNotNull(activeRoom), options = shareOptions,
                        update = { shareOptions = it }, close = ::dismiss,
                        choose = {
                            submit(Intent.RequestShare(shareOptions))
                            if (session.consent != null) overlay = Overlay.ShareConsent
                        },
                    )
                    Overlay.ShareConsent -> session.consent?.let { consent ->
                        ConsentSheet(
                            consent, requireNotNull(activeRoom).title, ::dismiss,
                            confirm = {
                                submit(Intent.ConfirmShare(consent.id))
                                watchDemo = false
                                overlay = null
                            },
                        )
                    }
                    Overlay.RoomDetails -> RoomDetailsSheet(
                        room = requireNotNull(activeRoom), server = adapter.serverName,
                        call = requireNotNull(call), close = ::dismiss,
                        connection = { overlay = Overlay.Connection },
                    )
                    Overlay.Microphone -> MicrophoneSheet(
                        allowed = session.micAllowed,
                        denied = session.outcome == Outcome.MicDenied,
                        close = ::dismiss,
                        change = { submit(Intent.MicPermission(it)) },
                    )
                    Overlay.Connection -> ConnectionSheet(
                        online = session.online,
                        close = ::dismiss,
                        change = {
                            if (session.online) {
                                leave()
                                submit(Intent.GoOffline)
                                overlay = Overlay.Connection
                            } else submit(Intent.Reconnect)
                        },
                    )
                    Overlay.Rename -> RenameSheet(name, ::dismiss) {
                        name = it
                        overlay = null
                    }
                    Overlay.About -> DemoAboutSheet(::dismiss) {
                        overlay = null
                        navigation = listOf(Page.Inbox, Page.Tree)
                    }
                }
            }
        }
    }
}

@Preview(name = "Northstar · Phone", widthDp = 390, heightDp = 844, showBackground = true)
@Composable
private fun PhonePreview() {
    ClientApp()
}

@Preview(name = "Northstar · Tablet", widthDp = 880, heightDp = 900, showBackground = true)
@Composable
private fun TabletPreview() {
    ClientApp()
}
