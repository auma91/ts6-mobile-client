package org.ts6mobile.feature

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent as AndroidIntent
import android.content.IntentFilter
import android.os.PowerManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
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
import androidx.compose.foundation.ScrollState
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.retain.retain
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import kotlinx.coroutines.delay
import kotlin.time.TimeSource

internal sealed interface Page {
    data object Inbox : Page
    data object Tree : Page
    class Chat(val thread: ThreadId) : Page {
        var firstUnreadMessageId by mutableStateOf<String?>(null)
    }
    data object Stage : Page
    data object Profile : Page
    data object Settings : Page
}

internal enum class Appearance(val label: String) { System("System"), Light("Light"), Dark("Dark") }
internal enum class ProfileTab(val label: String) { Profile("Profile"), Identities("Identities") }

private sealed interface Overlay {
    data class Join(val room: Room) : Overlay
    data class Person(val member: Member, val isSelf: Boolean = false) : Overlay
    data object Share : Overlay
    data object ShareConsent : Overlay
    data object RoomDetails : Overlay
    data object Microphone : Overlay
    data object Connection : Overlay
    data object Rename : Overlay
    data object About : Overlay
}

private class PreviewState(val adapter: SessionAdapter) {
    var session by mutableStateOf(adapter.initial())
        private set
    var navigation by mutableStateOf<List<Page>>(listOf(Page.Inbox))
    var inboxQuery by mutableStateOf("")
    var treeQuery by mutableStateOf("")
    var settingsQuery by mutableStateOf("")
    var collapsed by mutableStateOf(emptySet<String>())
    var selectedRoom by mutableStateOf<RoomId?>(null)
    var drafts by mutableStateOf(emptyMap<ThreadId, String>())
    var name by mutableStateOf(adapter.identity.name)
    var appearance by mutableStateOf(Appearance.System)
    var watchDemo by mutableStateOf(false)
    var profileTab by mutableStateOf(ProfileTab.Profile)
    var memberVolumes by mutableStateOf(emptyMap<Portrait, Float>())
    var streamVolume by mutableStateOf(.65f)
    var joinedAt by mutableStateOf(session.call?.let { TimeSource.Monotonic.markNow() })
        private set
    val inboxScroll = ScrollState(0)
    val treeScroll = ScrollState(0)
    val conversations = adapter.threads.associate { it.id to ChatViewState() }

    fun submit(intent: Intent) {
        val next = adapter.submit(session, intent)
        if (session.call?.room != next.call?.room) {
            joinedAt = next.call?.let { TimeSource.Monotonic.markNow() }
        }
        session = next
    }

    fun cancelConsent() {
        if (session.consent != null) submit(Intent.CancelConsent)
    }
}

/** Entry point for the native, offline Android preview. */
@Composable
fun ClientApp() {
    ClientApp(DemoSessionAdapter)
}

@Composable
internal fun ClientApp(adapter: SessionAdapter) {
    val state = retain(adapter) { PreviewState(adapter) }
    state.Content()
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PreviewState.Content() {
    val page = navigation.last()
    var overlay by remember(this) { mutableStateOf<Overlay?>(null) }
    var shareOptions by remember(this) { mutableStateOf(ShareOptions()) }
    val focus = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current

    fun endTextInput() {
        focus.clearFocus()
        keyboard?.hide()
    }

    fun showOverlay(target: Overlay?) {
        if (target != Overlay.ShareConsent) cancelConsent()
        overlay = target
    }

    fun dismiss() {
        showOverlay(null)
        if (session.outcome != null) submit(Intent.ClearOutcome)
    }

    fun interruptTransmission() {
        val call = session.call
        if (call?.mic == Mic.On || call?.share != null || session.consent != null) {
            submit(Intent.InterruptTransmission)
        }
        if (overlay == Overlay.Share || overlay == Overlay.ShareConsent) showOverlay(null)
        endTextInput()
    }

    val activity = LocalActivity.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(this, activity, lifecycle) {
        // Screen-off can arrive before the activity stops, including during a quick lock and wake.
        val screenOff = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: AndroidIntent) {
                if (intent.action == AndroidIntent.ACTION_SCREEN_OFF) interruptTransmission()
            }
        }
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_PAUSE || event == Lifecycle.Event.ON_STOP) interruptTransmission()
        }
        if (activity != null) {
            ContextCompat.registerReceiver(
                activity, screenOff, IntentFilter(AndroidIntent.ACTION_SCREEN_OFF), ContextCompat.RECEIVER_NOT_EXPORTED,
            )
            if (activity.getSystemService(PowerManager::class.java)?.isInteractive == false) interruptTransmission()
        }
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            activity?.unregisterReceiver(screenOff)
            cancelConsent()
        }
    }

    fun navigateTo(target: List<Page>) {
        if (navigation != target) endTextInput()
        showOverlay(null)
        navigation = target
    }

    fun showPage(target: Page) {
        navigateTo(if (navigation.last() == target) navigation else navigation + target)
    }

    fun openChat(id: ThreadId) {
        val current = navigation.last()
        if (current is Page.Chat && current.thread == id) {
            showOverlay(null)
            return
        }
        showPage(Page.Chat(id))
    }

    fun openStage() {
        if (session.call != null) showPage(Page.Stage)
    }

    fun goBack() {
        navigateTo(if (navigation.size > 1) navigation.dropLast(1) else navigation)
    }

    fun openRoom(room: Room) {
        submit(Intent.ClearOutcome)
        selectedRoom = room.id
        showOverlay(Overlay.Join(room))
    }

    fun leave() {
        submit(Intent.Leave)
        watchDemo = false
        navigateTo(navigation.filterNot { it == Page.Stage })
    }

    fun toggleMic() {
        val call = session.call ?: return
        if (call.deafened) return
        submit(Intent.ToggleMic)
        if (session.outcome == Outcome.MicDenied) showOverlay(Overlay.Microphone)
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
    val joined = joinedAt
    var elapsedSeconds by remember(joined) { mutableStateOf(joined?.elapsedNow()?.inWholeSeconds ?: 0L) }
    LaunchedEffect(joined) {
        if (joined == null) return@LaunchedEffect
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
                val largeType = LocalDensity.current.fontScale >= 1.6f
                val short = maxHeight < 360.dp
                val compactCall = short || (page is Page.Chat && maxWidth < 440.dp && largeType)
                val split = maxWidth >= 760.dp && !largeType
                val railVisible = page == Page.Inbox || page == Page.Tree || split
                val tightCall = maxHeight < 200.dp && (page is Page.Chat || page == Page.Settings || railVisible)
                Column(Modifier.fillMaxSize()) {
                    if (call != null && activeRoom != null && page != Page.Stage) {
                        CallStrip(
                            server = adapter.serverName, room = activeRoom, call = call, elapsed = elapsed,
                            expand = ::openStage, mic = ::toggleMic, stop = ::stopShare, leave = ::leave, compact = compactCall,
                            tight = tightCall,
                        )
                    }
                    Row(Modifier.weight(1f)) {
                        if (railVisible) {
                            ServerRail(
                                page = page,
                                server = adapter.serverName,
                                name = name,
                                portrait = adapter.identity.portrait,
                                online = session.online,
                                inVoice = call != null,
                                unread = adapter.threads.sumOf { it.unreadCount(session) },
                                openInbox = { navigateTo(listOf(Page.Inbox)) },
                                openServer = { navigateTo(listOf(Page.Inbox, Page.Tree)) },
                                add = { showOverlay(Overlay.About) },
                                openProfile = {
                                    profileTab = ProfileTab.Profile
                                    navigateTo(navigation.filterNot { it == Page.Settings || it == Page.Profile } + Page.Profile)
                                },
                            )
                        }
                        if (split && (page is Page.Chat || page == Page.Stage) && Page.Tree in navigation) {
                            Box(Modifier.width(300.dp).fillMaxHeight()) {
                                ChannelTree(
                                    adapter, session, treeQuery, { treeQuery = it }, treeScroll, collapsed,
                                    { group -> collapsed = if (group in collapsed) collapsed - group else collapsed + group },
                                    selectedRoom, ::openRoom, ::openChat,
                                    { showOverlay(Overlay.Connection) }, { showOverlay(Overlay.Person(it)) },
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
                                    selectedRoom, ::openRoom, ::openChat,
                                    { showOverlay(Overlay.Connection) }, { showOverlay(Overlay.Person(it)) },
                                )
                                is Page.Chat -> BoxWithConstraints(Modifier.fillMaxSize()) {
                                    val thread = page.thread
                                    val conversation = adapter.threads.first { it.id == thread }
                                    val chatSession = session
                                    val messages = adapter.messages(chatSession, thread)
                                    val unreadCount = conversation.unreadCount(chatSession)
                                    val availableUnread = if (unreadCount > 0) {
                                        messages.filter { it.isUnreadIncoming }
                                    } else {
                                        emptyList()
                                    }
                                    val availableUnreadId = availableUnread.firstOrNull()?.id
                                    if (availableUnreadId != null) {
                                        SideEffect {
                                            if (navigation.last() === page && session === chatSession) {
                                                if (page.firstUnreadMessageId == null) {
                                                    page.firstUnreadMessageId = availableUnreadId
                                                }
                                                // Keep the badge until the loaded history accounts for every unread message.
                                                if (availableUnread.size == unreadCount) submit(Intent.Read(thread))
                                            }
                                        }
                                    }
                                    Chat(
                                        thread = conversation,
                                        viewState = conversations.getValue(thread),
                                        messages = messages,
                                        firstUnreadMessageId = page.firstUnreadMessageId ?: availableUnreadId,
                                        online = session.online, draft = drafts[thread].orEmpty(),
                                        viewportHeight = maxHeight,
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
                                        identity = adapter.identity,
                                        watching = watchDemo, volume = streamVolume, updateVolume = { streamVolume = it },
                                        minimize = ::goBack, route = { submit(Intent.ToggleRoute) },
                                        chat = activeRoom.thread?.let { id -> { openChat(id) } },
                                        mic = ::toggleMic, deafen = { submit(Intent.ToggleDeafen) },
                                        share = {
                                            shareOptions = ShareOptions()
                                            showOverlay(Overlay.Share)
                                        },
                                        more = { showOverlay(Overlay.RoomDetails) }, leave = ::leave, stop = ::stopShare,
                                        watch = { watchDemo = it }, member = { showOverlay(Overlay.Person(it)) },
                                        self = { showOverlay(Overlay.Person(adapter.identity, isSelf = true)) },
                                    )
                                }
                                Page.Profile -> Profile(
                                    name, adapter.identity, adapter.serverName, call != null, profileTab,
                                    { profileTab = it }, ::goBack, { showOverlay(Overlay.Rename) },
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
                                    openMic = { showOverlay(Overlay.Microphone) },
                                    openConnection = { showOverlay(Overlay.Connection) },
                                    openIdentity = {
                                        profileTab = ProfileTab.Identities
                                        navigateTo(navigation.filterNot { it == Page.Settings })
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
                    BoxWithConstraints {
                        val largeType = LocalDensity.current.fontScale >= 1.6f
                        CallStrip(
                            server = adapter.serverName, room = activeRoom, call = call, elapsed = elapsed,
                            expand = ::openStage, mic = ::toggleMic, stop = ::stopShare, leave = ::leave,
                            compact = maxHeight < 360.dp || (maxWidth < 440.dp && largeType),
                        )
                    }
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
                        member = visibleOverlay.member, name = name, server = adapter.serverName,
                        self = visibleOverlay.isSelf,
                        volume = memberVolumes[visibleOverlay.member.portrait] ?: 1f,
                        updateVolume = { memberVolumes = memberVolumes + (visibleOverlay.member.portrait to it) },
                        close = ::dismiss,
                    )
                    Overlay.Share -> ShareSheet(
                        room = requireNotNull(activeRoom), options = shareOptions,
                        update = { shareOptions = it }, close = ::dismiss,
                        choose = {
                            if (overlay == Overlay.Share) {
                                submit(Intent.RequestShare(shareOptions))
                                if (session.consent != null) showOverlay(Overlay.ShareConsent)
                            }
                        },
                    )
                    Overlay.ShareConsent -> session.consent?.let { consent ->
                        ConsentSheet(
                            consent, requireNotNull(activeRoom).title, ::dismiss,
                            confirm = {
                                if (session.consent?.id == consent.id) {
                                    submit(Intent.ConfirmShare(consent.id))
                                    watchDemo = false
                                    showOverlay(null)
                                }
                            },
                        )
                    }
                    Overlay.RoomDetails -> RoomDetailsSheet(
                        room = requireNotNull(activeRoom), server = adapter.serverName,
                        call = requireNotNull(call), close = ::dismiss,
                        connection = { showOverlay(Overlay.Connection) },
                    )
                    Overlay.Microphone -> MicrophoneSheet(
                        allowed = session.micAllowed,
                        denied = session.outcome == Outcome.MicDenied,
                        close = ::dismiss,
                        change = { submit(Intent.MicPermission(it)) },
                    )
                    Overlay.Connection -> ConnectionSheet(
                        server = adapter.serverName,
                        online = session.online,
                        close = ::dismiss,
                        change = {
                            if (session.online) {
                                leave()
                                submit(Intent.GoOffline)
                                showOverlay(Overlay.Connection)
                            } else submit(Intent.Reconnect)
                        },
                    )
                    Overlay.Rename -> RenameSheet(name, ::dismiss) {
                        name = it
                        showOverlay(null)
                    }
                    Overlay.About -> DemoAboutSheet(adapter.serverName, ::dismiss) { navigateTo(listOf(Page.Inbox, Page.Tree)) }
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
