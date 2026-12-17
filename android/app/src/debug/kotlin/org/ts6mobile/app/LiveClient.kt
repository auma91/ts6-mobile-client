package org.ts6mobile.app

import android.os.Handler
import android.os.Looper
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.NonSkippableComposable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.util.concurrent.Executor
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveSessionScreen
import org.ts6mobile.feature.LiveSessionState

/** Recheck port identity even when a replacement compares equal to the previous owner. */
@Composable
@NonSkippableComposable
internal fun LiveClient(port: NativeSessionPort, modifier: Modifier = Modifier) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val client = remember(lifecycle, PortIdentity(port)) { LiveClientSession(port, lifecycle) }

    DisposableEffect(client) {
        lifecycle.addObserver(client)
        onDispose {
            lifecycle.removeObserver(client)
            client.dispose()
        }
    }

    LiveSessionScreen(client.state, client::connect, client::disconnect, modifier)
}

// Equal configuration does not imply ownership of the same native resources.
private class PortIdentity(private val port: NativeSessionPort) {
    override fun equals(other: Any?): Boolean = other is PortIdentity && port === other.port
    override fun hashCode(): Int = System.identityHashCode(port)
}

private class LiveClientSession(
    private val port: NativeSessionPort,
    private val lifecycle: Lifecycle,
) : LifecycleEventObserver {
    private val main = Handler(Looper.getMainLooper())
    private val callbackQueue = Executor { main.post(it) }
    private var session: NativeSession? = null
    private var disposed = false

    var state by mutableStateOf(LiveSessionState(LinkPhase.Disconnected))
        private set

    fun connect() {
        if (disposed || lifecycle.currentState != Lifecycle.State.RESUMED) return
        val active = session ?: NativeSession(port, callbackQueue) { state = it }.also { session = it }
        active.connect()
    }

    fun disconnect() {
        session?.disconnect()
    }

    override fun onStateChanged(source: LifecycleOwner, event: Lifecycle.Event) {
        when (event) {
            Lifecycle.Event.ON_PAUSE -> if (state.phase == LinkPhase.Connecting) disconnect()
            Lifecycle.Event.ON_STOP -> disconnect()
            Lifecycle.Event.ON_DESTROY -> dispose()
            else -> Unit
        }
    }

    fun dispose() {
        disposed = true
        val active = session ?: return
        session = null
        active.close()
        state = active.state
    }
}
