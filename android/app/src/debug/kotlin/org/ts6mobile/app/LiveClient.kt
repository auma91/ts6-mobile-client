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
) {
    LiveClient(port, selectableChannel, onChannelSelected, connectedContent, rememberLiveClientCallbackQueue(), modifier)
}

@Composable
private fun rememberLiveClientCallbackQueue(): Executor = remember {
    val main = Handler(Looper.getMainLooper())
    Executor { if (!main.post(it)) throw RejectedExecutionException() }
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
) {
    LiveClientWithAttempt(
        port, selectableChannel, onChannelSelected, callbackQueue, modifier,
        connectedContent = if (connectedContent == null) null else { disconnect, _ ->
            connectedContent(disconnect)
            true
        },
    )
}

/** Return false from connected content to render this attempt's muted browser. */
@Composable
@NonSkippableComposable
internal fun LiveClientWithAttempt(
    port: NativeSessionPort,
    selectableChannel: (LiveSessionState) -> Long?,
    onChannelSelected: (Long) -> Unit,
    callbackQueue: Executor = rememberLiveClientCallbackQueue(),
    modifier: Modifier = Modifier,
    onAttemptStarted: (() -> Unit) -> Unit = {},
    connectedContent: (@Composable (disconnect: () -> Unit, isCurrent: () -> Boolean) -> Boolean)?,
) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val selectChannel by rememberUpdatedState(selectableChannel)
    val dispatchSelection by rememberUpdatedState(onChannelSelected)
    val attemptStarted by rememberUpdatedState(onAttemptStarted)
    val client = remember(lifecycle, PortIdentity(port), callbackQueue) {
        LiveClientSession(port, lifecycle, callbackQueue, { attemptStarted(it) }) { state -> selectChannel(state) }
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
    val showingConnectedContent = state.isConnectedMuted && disconnect != null &&
        connectedContent?.invoke(disconnect) { client.disconnectAction() === disconnect } == true
    if (!showingConnectedContent) {
        LiveSessionScreen(
            state, client::connect, disconnect ?: {}, modifier,
            selectableChannel = client::currentSelection,
            onChannelSelected = { channel ->
                if (client.currentSelection()?.channel == channel) dispatchSelection(channel)
            },
        )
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
    private val onAttemptStarted: (() -> Unit) -> Unit,
    private val selectableChannel: (LiveSessionState) -> Long?,
) : LifecycleEventObserver {
    private var session: NativeSession? = null
    private var disposed = false
    // Main-thread grant identity. Resolving it during rendering does not invalidate composition.
    private var selection: LiveChannelSelection? = null
    private var publishedFence by mutableStateOf<Any?>(null)

    // Each delivery can restore selection even when its roster equals the previous one.
    var state by mutableStateOf(LiveSessionState(LinkPhase.Disconnected), referentialEqualityPolicy())
        private set

    fun disconnectAction(): (() -> Unit)? = session?.disconnectAction()

    fun currentSelection(): LiveChannelSelection? {
        val channel = eligibleChannel(state)
        val fence = publishedFence
        if (fence == null || session?.selectionFence() !== fence) return null
        val current = selection
        if (current?.channel == channel) return current
        return channel?.let(::LiveChannelSelection).also { selection = it }
    }

    private fun eligibleChannel(snapshot: LiveSessionState): Long? =
        if (!disposed && snapshot.isConnectedMuted) selectableChannel(snapshot) else null

    private fun publish(snapshot: LiveSessionState) {
        if (snapshot.phase == LinkPhase.Connecting) disconnectAction()?.let(onAttemptStarted)
        val fence = session?.deliveredSelectionFence()
        val current = selection
        if (fence !== publishedFence || (current != null && eligibleChannel(snapshot) != current.channel)) {
            selection = null
        }
        // A coalesced return to an identical roster can still require a new rendered selection.
        publishedFence = fence
        state = snapshot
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
        publishedFence = null
        val active = session ?: return
        session = null
        active.close()
        state = active.state
    }
}
