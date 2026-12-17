package org.ts6mobile.app

import android.os.Looper
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.referentialEqualityPolicy
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteractionsProvider
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToNode
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class LiveClientTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun userCancelReachesNativeAdmissionAndOnlyFreshNativeSnapshotsRender() {
        val port = TestPort()
        compose.setContent { LiveClient(port) }
        val first = connect(port)
        compose.onNodeWithText("Cancel connection").performClick()
        assertEquals(1, compose.runOnIdle { first.cancels })
        val late = TestOwner()
        first.events.connected(late, snapshot("Cancelled listener"))
        assertEquals(1, late.closes.get())
        compose.assertRosterHidden("Cancelled listener")

        val second = connect(port)
        val owner = TestOwner()
        second.events.connected(owner, snapshot("Initial listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Initial listener")
        second.events.snapshot(snapshot("Updated listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Updated listener", "Initial listener")
        compose.onNodeWithText("Stop connection").performClick()
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, owner.closes.get())
    }

    @Test
    fun pauseStopPortReplacementAndDisposalRetireTheOwnedSession() {
        val first = TestPort()
        val replacement = TestPort()
        val port = mutableStateOf<NativeSessionPort?>(first, referentialEqualityPolicy())
        val host = compose.runOnUiThread {
            TestLifecycleOwner().apply { lifecycle.currentState = Lifecycle.State.RESUMED }
        }
        compose.setContent {
            CompositionLocalProvider(LocalLifecycleOwner provides host) {
                port.value?.let { LiveClient(it) }
            }
        }

        val interrupted = connect(first)
        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.STARTED }
        assertEquals(1, compose.runOnIdle { interrupted.cancels })
        // A stale click during pause cannot start a new admission.
        compose.onNodeWithText("Connect muted").performClick()
        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.RESUMED }
        assertEquals(1, compose.runOnIdle { first.requests.size })

        val beforeStop = connect(first)
        lateinit var acknowledgeClose: (CloseResult) -> Unit
        val oldOwner = TestOwner { acknowledgeClose = it }
        beforeStop.events.connected(oldOwner, snapshot("Before stop"))
        compose.assertRosterRowsDisplayed("Sample room", "Before stop")
        compose.runOnIdle {
            beforeStop.events.snapshot(snapshot("Queued before stop"))
            host.lifecycle.currentState = Lifecycle.State.CREATED
        }
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()
        compose.assertRosterHidden("Before stop")
        assertEquals(1, oldOwner.closes.get())
        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.RESUMED }
        compose.onNodeWithText("Connect muted").assertDoesNotExist()
        assertEquals(2, compose.runOnIdle { first.requests.size })
        compose.assertRosterHidden("Queued before stop")
        acknowledgeClose(CloseResult.STOPPED)
        compose.onNodeWithText("Disconnected").assertIsDisplayed()

        val replaced = connect(first)
        compose.runOnIdle { port.value = replacement }
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, compose.runOnIdle { replaced.cancels })
        assertEquals(0, compose.runOnIdle { replacement.requests.size })

        val current = connect(replacement)
        val newOwner = TestOwner()
        current.events.connected(newOwner, snapshot("Replacement listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Replacement listener")
        val stale = TestOwner()
        replaced.events.connected(stale, snapshot("Replaced listener"))
        assertEquals(1, stale.closes.get())
        compose.assertRosterRowsDisplayed("Sample room", "Replacement listener", "Replaced listener")

        compose.runOnIdle { port.value = null }
        compose.waitForIdle()
        assertEquals(1, newOwner.closes.get())
        current.events.snapshot(snapshot("Disposed listener"))
        compose.runOnIdle { port.value = replacement }
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        compose.assertRosterHidden("Disposed listener")
        assertEquals(1, compose.runOnIdle { replacement.requests.size })
    }

    private fun connect(port: TestPort): Request {
        compose.onNodeWithText("Connect muted").performClick()
        compose.onNodeWithText("Cancel connection").assertIsDisplayed()
        return compose.runOnIdle { port.requests.last() }
    }

    private fun snapshot(listener: String) = LiveSessionState(
        phase = LinkPhase.Connected,
        channels = listOf(LiveChannel(1, null, "Sample room", listOf(LiveMember(1, listener, true)))),
        muted = true,
    )

    private class TestLifecycleOwner : LifecycleOwner {
        override val lifecycle = LifecycleRegistry(this)
    }

    // Different owners can use equal configuration.
    private data class TestPort(val configuration: Int = 1) : NativeSessionPort {
        val requests = mutableListOf<Request>()

        override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            return Request(events).also { requests.add(it) }
        }
    }

    private class Request(val events: NativeSessionPort.Events) : NativeSessionPort.Admission {
        var cancels = 0
            private set

        override fun cancel() {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            cancels++
        }

        override fun close(onClosed: (CloseResult) -> Unit) {
            cancel()
            onClosed(CloseResult.STOPPED)
        }
    }

    private class TestOwner(
        val acknowledge: ((CloseResult) -> Unit) -> Unit = { it(CloseResult.STOPPED) },
    ) : NativeSessionPort.Owner {
        val closes = AtomicInteger()

        override fun close(onClosed: (CloseResult) -> Unit) {
            closes.incrementAndGet()
            acknowledge(onClosed)
        }
    }
}

private val liveRosterList = SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex)

internal fun SemanticsNodeInteractionsProvider.assertRosterRowsDisplayed(
    channel: String,
    member: String,
    vararg staleLabels: String,
) {
    val roster = onNode(liveRosterList)
    if (staleLabels.isNotEmpty()) {
        // Check the location at the top, then the channel and member rows that reuse the old keys.
        roster.performScrollToIndex(0)
        staleLabels.forEach { onNodeWithText(it).assertDoesNotExist() }
    }
    for (row in listOf(hasText(channel) and hasText("Current channel"), hasText(member))) {
        roster.performScrollToNode(row)
        onNode(row).assertIsDisplayed()
        staleLabels.forEach { onNodeWithText(it).assertDoesNotExist() }
    }
}

internal fun SemanticsNodeInteractionsProvider.assertRosterHidden(vararg labels: String) {
    onNode(liveRosterList).assertDoesNotExist()
    labels.forEach { onNodeWithText(it).assertDoesNotExist() }
}
