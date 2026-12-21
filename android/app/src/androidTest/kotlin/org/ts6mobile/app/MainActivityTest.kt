package org.ts6mobile.app

import android.app.Application
import android.os.Looper
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Rule
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveChannelChatEvent
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSession
import org.ts6mobile.feature.LiveChatTextAccess
import org.ts6mobile.feature.LiveChatTextDestination
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class MainActivityTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test
    fun unconfiguredActivityOpensThePreview() {
        ActivityScenario.launch(MainActivity::class.java).use {
            compose.onNodeWithText("Local demo").assertIsDisplayed()
            compose.onNodeWithText("Connect muted").assertDoesNotExist()
        }
    }

    @Test
    fun configuredActivityKeepsItsPortAcrossRecreationAndReconnectsWithoutStaleData() {
        val port = TestPort()
        val application = ApplicationProvider.getApplicationContext<Application>()
        val registration = compose.runOnUiThread { MainActivity.installNativeSessionPort(application, port) }
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                compose.onNodeWithText("Disconnected").assertIsDisplayed()

                val first = connect(port, 1)
                compose.assertRosterHidden("First room", "First listener")
                lateinit var acknowledgeStop: (CloseResult) -> Unit
                first.connected(
                    NativeSessionPort.Owner { acknowledgeStop = it },
                    snapshot("First room", "First listener"),
                )
                assertRosterDisplayed("First room", "First listener")

                compose.onNodeWithText("Stop connection").performClick()
                compose.onNodeWithText("Disconnecting").assertIsDisplayed()
                compose.assertRosterHidden("First room", "First listener")
                compose.onNodeWithText("Connect muted").assertDoesNotExist()
                compose.runOnIdle { acknowledgeStop(CloseResult.STOPPED) }
                compose.onNodeWithText("Disconnected").assertIsDisplayed()

                val second = connect(port, 2)
                compose.assertRosterHidden("First room", "First listener")
                var secondCloses = 0
                second.connected(
                    NativeSessionPort.Owner { onClosed ->
                        secondCloses++
                        onClosed(CloseResult.STOPPED)
                    },
                    snapshot("Fresh room", "Fresh listener"),
                )
                first.snapshot(snapshot("Stale room", "Stale listener"))
                assertRosterDisplayed(
                    "Fresh room", "Fresh listener",
                    "First room", "First listener", "Stale room", "Stale listener",
                )

                scenario.recreate()
                compose.onNodeWithText("Disconnected").assertIsDisplayed()
                assertEquals(1, compose.runOnIdle { secondCloses })
                compose.assertRosterHidden("Fresh room", "Fresh listener")
                connect(port, 3)
            }
        } finally {
            compose.runOnUiThread { registration.close() }
        }
    }

    @Test
    fun stopDuringRosterEligibilityKeepsDisconnectingPublicationOffline() {
        val port = TestPort()
        val issuer = LiveChatSession()
        lateinit var stop: () -> Boolean
        lateinit var acknowledge: (CloseResult) -> Unit
        val chatPort = DebugChatPort(
            port = port,
            selectableChannel = { roster ->
                if (roster.channels.single().members.single().name == "Updated listener") {
                    assertSame(Looper.getMainLooper(), Looper.myLooper())
                    stop()
                }
                1L
            },
            onChannelSelected = {},
            renderedChat = { null }, conversation = { null }, currentSession = { issuer },
            textDestination = { null }, onStop = { _, _, _ -> error("Expected browser Stop") },
            sessionForEvents = { events -> issuer.takeIf { port.requests.singleOrNull() === events } },
        )
        withRegisteredActivity(chatPort) {
            val events = connect(port, 1)
            events.connected(NativeSessionPort.Owner { acknowledge = it }, snapshot("Sample room", "Initial listener"))
            assertRosterDisplayed("Sample room", "Initial listener")
            compose.onNodeWithTag("live-selectable-channel").assertIsDisplayed()
            stop = checkNotNull(compose.onNodeWithText("Stop connection").fetchSemanticsNode()
                .config[SemanticsActions.OnClick].action)
            events.snapshot(snapshot("Sample room", "Updated listener"))
            compose.onNodeWithText("Disconnecting").assertIsDisplayed()
            compose.assertRosterHidden("Sample room", "Initial listener", "Updated listener")
            compose.onNodeWithText("Stop connection").assertDoesNotExist()
            compose.runOnIdle { acknowledge(CloseResult.STOPPED) }
            compose.onNodeWithText("Disconnected").assertIsDisplayed()
        }
    }

    @Test
    fun registeredChatPortUsesAdmittedChatAndOnlyStopsTheCurrentRenderOffline() {
        val port = TestPort()
        val currentIssuer = AtomicReference<LiveChatSession?>()
        val chat = mutableStateOf<InteractiveChannelChat?>(null)
        val published = mutableStateOf<LiveChatConversation?>(null)
        lateinit var workerTask: Runnable
        val worker = Executor { workerTask = it }
        val ui = Executor {
            if (Looper.myLooper() != Looper.getMainLooper()) throw RejectedExecutionException()
            it.run()
        }
        var stops = 0
        val acceptedStops = mutableListOf<InteractiveChannelChat>()
        var readsUntilSwap = 0
        var swapRender: () -> Unit = {}
        val owner = TestChatOwner("Verified sample room") { stops++ }
        val failedDraft = "Sample failed draft"
        fun offeredText(admitted: InteractiveChannelChat, text: String = failedDraft): LiveChatConversation? {
            val request = checkNotNull(admitted.conversation?.requestId)
            check(admitted.onEvent(LiveChannelChatEvent.Send(admitted.scope, request, text)))
            workerTask.run()
            return admitted.conversation
        }
        fun assertReadOnlyChat(text: String = failedDraft) {
            compose.onNodeWithText(owner.channelName).assertIsDisplayed()
            compose.onNodeWithText(text).assertIsDisplayed()
            compose.onAllNodesWithText("Send failed")[0].assertIsDisplayed()
            compose.onNodeWithText("Send").assertDoesNotExist()
            compose.onNodeWithContentDescription("Channel message").assertDoesNotExist()
        }

        val chatPort = DebugChatPort(
            port = port,
            selectableChannel = { state -> state.channels.singleOrNull { it.members.any(LiveMember::self) }?.id },
            onChannelSelected = { selected ->
                assertEquals(owner.scope.channel.value, selected)
                val admitted = owner.admit(currentIssuer::get, sendEnabled = true, worker = worker, ui = ui)
                chat.value = admitted
                if (published.value == null) published.value = offeredText(admitted)
            },
            renderedChat = {
                if (readsUntilSwap > 0 && --readsUntilSwap == 0) swapRender()
                chat.value
            },
            conversation = { published.value },
            currentSession = currentIssuer::get,
            textDestination = { it.readOnlyDestination().copy(sendAccess = LiveChatTextAccess.Allowed) },
            onStop = { issuer, rendered, disconnect ->
                assertSame(owner.session, issuer)
                assertSame(chat.value, rendered)
                currentIssuer.set(null)
                try {
                    rendered.close()
                    chat.value = null
                } finally {
                    disconnect()
                }
                acceptedStops += rendered
                true
            },
            sessionForEvents = { events -> currentIssuer.get().takeIf { port.requests.singleOrNull() === events } },
        )
        withRegisteredActivity(chatPort) {
            val events = connect(port, 1)
            currentIssuer.set(owner.session)
            events.connected(owner, snapshot("Sample room", "Sample listener"))
            assertRosterDisplayed("Sample room", "Sample listener")
            compose.onNodeWithText(owner.channelName).assertDoesNotExist()

            compose.onNodeWithTag("live-selectable-channel").performClick()
            assertReadOnlyChat()
            val nextDraft = "Second failed draft"
            compose.runOnIdle { published.value = offeredText(checkNotNull(chat.value), nextDraft) }
            assertReadOnlyChat(nextDraft)
            val admitted = checkNotNull(chat.value)
            val cached = checkNotNull(published.value)
            compose.runOnIdle { check(admitted.poll(admitted.scope)) }
            workerTask.run()
            assertNull(admitted.conversation)
            assertSame(cached, published.value)
            compose.onNodeWithText(failedDraft).assertDoesNotExist()
            compose.onNodeWithText(nextDraft).assertDoesNotExist()
            val stop = compose.onNodeWithContentDescription("Stop connection")
            val staleStop = checkNotNull(stop.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
            compose.runOnIdle {
                val rendered = checkNotNull(chat.value)
                chat.value = null
                staleStop()
                assertEquals(0, stops)
                rendered.close()
            }

            compose.onNodeWithTag("live-selectable-channel").performClick()
            compose.onNodeWithText(owner.channelName).assertDoesNotExist()
            stop.assertIsEnabled()
            compose.runOnIdle { published.value = offeredText(checkNotNull(chat.value)) }
            assertReadOnlyChat()
            val dispatchStop = checkNotNull(stop.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
            val replacement = compose.runOnIdle {
                val previous = checkNotNull(chat.value)
                val next = owner.admit(currentIssuer::get)
                assertNotSame(previous, next)
                assertSame(previous.session, next.session)
                swapRender = {
                    chat.value = next
                    published.value = next.conversation
                    previous.close()
                }
                // Two owner reads on each side of keyboard dismissal, then the dispatch read.
                readsUntilSwap = 5
                dispatchStop()
                assertSame(next, chat.value)
                assertEquals(emptyList<InteractiveChannelChat>(), acceptedStops)
                assertEquals(0, stops)
                next
            }
            compose.onNodeWithText(owner.channelName).assertIsDisplayed()
            compose.onNodeWithText(failedDraft).assertDoesNotExist()
            stop.assertIsDisplayed().assertIsEnabled().performClick()
            assertEquals("Accepted Stop owners", listOf(replacement), compose.runOnIdle { acceptedStops.toList() })
            assertEquals("Native owner close count", 1, compose.runOnIdle { stops })
            compose.onNodeWithText("Disconnected").assertIsDisplayed()
        }
    }

    private fun withRegisteredActivity(port: NativeSessionPort, run: () -> Unit) {
        val registration = compose.runOnUiThread {
            MainActivity.installNativeSessionPort(ApplicationProvider.getApplicationContext<Application>(), port)
        }
        AutoCloseable { compose.runOnUiThread { registration.close() } }.use {
            ActivityScenario.launch(MainActivity::class.java).use { run() }
        }
    }

    private fun connect(port: TestPort, requestCount: Int): NativeSessionPort.Events {
        compose.onNodeWithText("Connect muted").performClick()
        compose.onNodeWithText("Cancel connection").assertIsDisplayed()
        return compose.runOnIdle {
            assertEquals(requestCount, port.requests.size)
            port.requests.last()
        }
    }

    private fun snapshot(channel: String, member: String) = LiveSessionState(
        phase = LinkPhase.Connected,
        channels = listOf(LiveChannel(1, null, channel, listOf(LiveMember(1, member, self = true)))),
        muted = true,
    )

    private fun assertRosterDisplayed(channel: String, member: String, vararg staleLabels: String) {
        compose.assertRosterRowsDisplayed(channel, member, *staleLabels)
        compose.onNode(
            hasText("Microphone muted", substring = true) or hasContentDescription("Microphone muted"),
        ).assertIsDisplayed()
    }

    private fun InteractiveChannelChat.readOnlyDestination() = LiveChatTextDestination(
        session = session,
        selectedChannel = scope.channel,
        actualSettledChannel = scope.channel,
        readAccess = LiveChatTextAccess.Allowed,
        sendAccess = LiveChatTextAccess.Denied,
        authorizedScope = scope,
    )

    private class TestChatOwner(
        override val channelName: String,
        private val onStop: (LiveChatSession) -> Unit,
    ) : InteractiveChannelChat.VerifiedInteractiveSender, NativeSessionPort.Owner {
        override val session = LiveChatSession()
        override val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(1))
        override val localName = "Sample listener"
        override val remoteName = "Sample peer"
        var incoming: String? = null

        override fun textDestination(scope: LiveChatScope, target: LiveChatChannel): TextDestination? =
            TextDestination(target, target, TextAccess.Allowed, TextAccess.Allowed)
                .takeIf { scope == this.scope && target == scope.channel }

        override fun takeChannel(scope: LiveChatScope, target: LiveChatChannel): String? = incoming.also { incoming = null }

        override fun sendChannel(scope: LiveChatScope, target: LiveChatChannel, text: String): Boolean = false

        override fun close(onClosed: (CloseResult) -> Unit) {
            onStop(session)
            onClosed(CloseResult.STOPPED)
        }

        fun admit(
            currentSession: () -> LiveChatSession?, sendEnabled: Boolean = false,
            worker: Executor = Executor(Runnable::run), ui: Executor = Executor(Runnable::run),
        ): InteractiveChannelChat = checkNotNull(InteractiveChannelChat.admit(
            this, currentSession, scope.channel, worker, ui, sendEnabled = sendEnabled, onConversationChanged = {},
        ))
    }

    private class TestPort : NativeSessionPort {
        val requests = mutableListOf<NativeSessionPort.Events>()

        override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            requests.add(events)
            return object : NativeSessionPort.Admission {
                override fun cancel() = Unit

                override fun close(onClosed: (CloseResult) -> Unit) = onClosed(CloseResult.STOPPED)
            }
        }
    }
}
