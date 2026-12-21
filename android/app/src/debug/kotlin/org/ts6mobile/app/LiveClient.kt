package org.ts6mobile.app

import android.os.Handler
import android.os.Looper
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.NonSkippableComposable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.referentialEqualityPolicy
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannelSelection
import org.ts6mobile.feature.LiveChatSession
import org.ts6mobile.feature.LiveSessionScreen
import org.ts6mobile.feature.LiveSessionState

/** Recheck port identity even when a replacement compares equal to the previous owner. */
@Composable
@NonSkippableComposable
internal fun LiveClient(port: NativeSessionPort, modifier: Modifier = Modifier) {
    LiveClient(port, { null }, {}, null, modifier)
}

@Composable
@NonSkippableComposable
internal fun LiveClient(
    port: NativeSessionPort,
    selectableChannel: (LiveSessionState) -> Long?,
    onChannelSelected: (Long) -> Unit,
    connectedContent: (@Composable (disconnect: () -> Unit) -> Unit)?,
    modifier: Modifier = Modifier,
    selectionIssuer: ((NativeSessionPort.Events) -> LiveChatSession?)? = null,
    attemptContent: (@Composable (disconnect: () -> Unit, currentEvents: () -> NativeSessionPort.Events?) -> Boolean)? = null,
) {
    val callbackQueue = remember {
        val main = Handler(Looper.getMainLooper())
        Executor { if (!main.post(it)) throw RejectedExecutionException() }
    }
    LiveClient(port, selectableChannel, onChannelSelected, connectedContent, callbackQueue, modifier, selectionIssuer, attemptContent)
}

@Composable
@NonSkippableComposable
internal fun LiveClient(
    port: NativeSessionPort,
    selectableChannel: (LiveSessionState) -> Long?,
    onChannelSelected: (Long) -> Unit,
    connectedContent: (@Composable (disconnect: () -> Unit) -> Unit)?,
    callbackQueue: Executor,
    modifier: Modifier = Modifier,
    selectionIssuer: ((NativeSessionPort.Events) -> LiveChatSession?)? = null,
    attemptContent: (@Composable (disconnect: () -> Unit, currentEvents: () -> NativeSessionPort.Events?) -> Boolean)? = null,
) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val selectChannel by rememberUpdatedState(selectableChannel)
    val dispatchSelection by rememberUpdatedState(onChannelSelected)
    val resolveIssuer by rememberUpdatedState(selectionIssuer)
    val client = remember(lifecycle, PortIdentity(port), callbackQueue, selectionIssuer != null) {
        val authorize = if (selectionIssuer == null) null else { events: NativeSessionPort.Events -> resolveIssuer?.invoke(events) }
        LiveClientSession(port, lifecycle, callbackQueue, authorize) { state -> selectChannel(state) }
    }

    DisposableEffect(client) {
        lifecycle.addObserver(client)
        onDispose {
            lifecycle.removeObserver(client)
            client.dispose()
        }
    }

    val state = client.state
    val disconnect = client.disconnectAction()
    if (state.isConnectedMuted && disconnect != null) {
        if (attemptContent?.invoke(disconnect) { client.connectedEvents(disconnect) } == true) return
        if (connectedContent != null) {
            connectedContent(disconnect)
            return
        }
    }
    val authority = client.selectionAuthority()
    var browserAction by remember(client, disconnect) { mutableStateOf(BrowserSelectionAction()) }
    val action = browserAction
    DisposableEffect(action) { onDispose { action.retire() } }
    LiveSessionScreen(
        state, client::connect, disconnect ?: {}, modifier,
        selectableChannel = { action.selection { client.currentSelection(authority) } },
        onChannelSelected = { channel ->
            if (action.selection { client.currentSelection(authority) }?.channel == channel) {
                action.retire()
                try {
                    dispatchSelection(channel)
                } finally {
                    browserAction = BrowserSelectionAction()
                }
            }
        },
    )
}

/** A browser render can dispatch once, even if its owner leaves the browser visible. */
private class BrowserSelectionAction {
    private var retired = false
    private var checking = false

    fun retire() { retired = true }

    fun selection(read: () -> LiveChannelSelection?): LiveChannelSelection? {
        if (retired || checking) return null
        checking = true
        return try {
            read().takeUnless { retired }
        } finally {
            checking = false
        }
    }
}

private val LiveSessionState.isConnectedMuted: Boolean
    get() = phase == LinkPhase.Connected && muted

// Equal configuration does not imply ownership of the same native resources.
private class PortIdentity(private val port: NativeSessionPort) {
    override fun equals(other: Any?): Boolean = other is PortIdentity && port === other.port
    override fun hashCode(): Int = System.identityHashCode(port)
}

private class LiveClientSession(
    private val port: NativeSessionPort,
    private val lifecycle: Lifecycle,
    private val callbackQueue: Executor,
    private val selectionIssuer: ((NativeSessionPort.Events) -> LiveChatSession?)?,
    private val selectableChannel: (LiveSessionState) -> Long?,
) : LifecycleEventObserver {
    private var session: NativeSession? = null
    private var disposed = false
    // Main-thread grant identity. Resolving it during rendering does not invalidate composition.
    private var selection: Pair<LiveChannelSelection, SelectionAuthority?>? = null
    private class Publication(val state: LiveSessionState, val fence: Any? = null)
    private var publication by mutableStateOf(Publication(LiveSessionState(LinkPhase.Disconnected)), referentialEqualityPolicy())
    val state: LiveSessionState get() = publication.state

    fun disconnectAction(): (() -> Unit)? = session?.disconnectAction()

    fun connectedEvents(disconnect: () -> Unit): NativeSessionPort.Events? = session?.connectedEvents(disconnect)

    data class SelectionAuthority(val events: NativeSessionPort.Events, val issuer: LiveChatSession)

    fun selectionAuthority(expectedEvents: NativeSessionPort.Events? = null): SelectionAuthority? {
        val resolve = selectionIssuer ?: return null
        val disconnect = disconnectAction() ?: return null
        val events = connectedEvents(disconnect) ?: return null
        if (expectedEvents != null && events !== expectedEvents) return null
        val issuer = resolve(events) ?: return null
        return SelectionAuthority(events, issuer).takeIf { connectedEvents(disconnect) === events }
    }

    fun currentSelection(authority: SelectionAuthority?): LiveChannelSelection? {
        val before = publication.fence
        if (selectionIssuer != null && (before == null || session?.selectionFence() !== before)) return null
        val channel = eligibleChannel(state, authority)
        val fence = publication.fence
        if (fence == null || session?.selectionFence() !== fence || (selectionIssuer != null && fence !== before)) return null
        val current = selection
        if (current != null && current.first.channel == channel && current.second == authority) return current.first
        return channel?.let(::LiveChannelSelection).also { selection = it?.let { it to authority } }
    }

    private fun selectionAllowed(authority: SelectionAuthority?): Boolean {
        if (selectionIssuer == null) return true
        return authority != null && selectionAuthority(authority.events)?.issuer === authority.issuer &&
            lifecycle.currentState == Lifecycle.State.RESUMED
    }

    private fun eligibleChannel(snapshot: LiveSessionState, authority: SelectionAuthority?): Long? {
        if (disposed || !snapshot.isConnectedMuted || !selectionAllowed(authority)) return null
        return selectableChannel(snapshot)?.takeIf { selectionAllowed(authority) }
    }

    private fun publish(snapshot: LiveSessionState) {
        val active = session ?: return
        val previous = publication
        val fence = active.deliveredSelectionFence()
        val current = selection
        val clearSelection = fence !== previous.fence || (current != null && eligibleChannel(snapshot, current.second) != current.first.channel)
        // Eligibility can synchronously publish a disconnect.
        if (disposed || session !== active || active.state !== snapshot || publication !== previous) return
        if (clearSelection) selection = null
        publication = Publication(snapshot, fence)
    }

    fun connect() {
        if (disposed || lifecycle.currentState != Lifecycle.State.RESUMED) return
        val active = session ?: NativeSession(port, callbackQueue, ::publish).also { session = it }
        active.connect()
    }

    private fun disconnect() {
        selection = null
        session?.disconnect()
    }

    override fun onStateChanged(source: LifecycleOwner, event: Lifecycle.Event) {
        when (event) {
            Lifecycle.Event.ON_START, Lifecycle.Event.ON_RESUME -> session?.reconcileClose()
            Lifecycle.Event.ON_PAUSE -> if (state.phase == LinkPhase.Connecting) disconnect()
            Lifecycle.Event.ON_STOP -> disconnect()
            Lifecycle.Event.ON_DESTROY -> dispose()
            else -> Unit
        }
    }

    fun dispose() {
        disposed = true
        selection = null
        val active = session ?: return
        session = null
        active.close()
        publication = Publication(active.state)
    }
}
