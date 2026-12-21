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
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Rule
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveChannelChatEvent
import org.ts6mobile.feature.LiveChatCall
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
        val application = ApplicationProvider.getApplicationContext<Application>()
        val port = TestPort()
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
        val application = ApplicationProvider.getApplicationContext<Application>()
        val port = TestPort()
        val issuer = LiveChatSession()
        lateinit var stop: () -> Boolean
        lateinit var acknowledge: (CloseResult) -> Unit
        val chatPort = DebugChatPort(
            port = port,
            selectableChannel = { roster ->
                if (roster.channels.single().members.single().name == "Updated listener") stop()
                1L
            },
            onChannelSelected = {},
            renderedChat = { null }, conversation = { null }, currentSession = { issuer },
            textDestination = { null }, onStop = { _, _, _ -> error("Expected browser Stop") },
            sessionForEvents = { events -> issuer.takeIf { port.requests.singleOrNull() === events } },
        )
        val registration = compose.runOnUiThread { MainActivity.installNativeSessionPort(application, chatPort) }
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
                val events = connect(port, 1)
                events.connected(NativeSessionPort.Owner { acknowledge = it }, snapshot("Initial listener"))
                compose.onNodeWithTag("live-selectable-channel").assertIsDisplayed()
                stop = checkNotNull(compose.onNodeWithText("Stop connection").fetchSemanticsNode()
                    .config[SemanticsActions.OnClick].action)
                events.snapshot(snapshot("Updated listener"))
                compose.onNodeWithText("Disconnecting").assertIsDisplayed()
                compose.assertRosterHidden("Initial listener", "Updated listener")
                compose.onNodeWithText("Stop connection").assertDoesNotExist()
                compose.runOnIdle { acknowledge(CloseResult.STOPPED) }
                compose.onNodeWithText("Disconnected").assertIsDisplayed()
            }
        } finally {
            compose.runOnUiThread { registration.close() }
        }
    }

    @Test
    fun registeredChatPortUsesAdmittedChatAndOnlyStopsTheCurrentRenderOffline() {
        val application = ApplicationProvider.getApplicationContext<Application>()
        val port = TestPort()
        val currentIssuer = AtomicReference<LiveChatSession?>()
        val chat = mutableStateOf<InteractiveChannelChat?>(null)
        val published = mutableStateOf<LiveChatConversation?>(null)
        val sendAccess = mutableStateOf(LiveChatTextAccess.Allowed)
        var stops = 0
        val owner = TestChatOwner("Verified sample room") { stops++ }
        val failedDraft = "Sample failed draft"
        fun offeredText(admitted: InteractiveChannelChat, text: String = failedDraft): LiveChatConversation? {
            val request = checkNotNull(admitted.conversation?.requestId)
            check(admitted.onEvent(LiveChannelChatEvent.Send(admitted.scope, request, text)))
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
                val admitted = owner.admit(currentIssuer::get, sendEnabled = true)
                chat.value = admitted
                if (published.value == null) published.value = offeredText(admitted)
            },
            renderedChat = { chat.value },
            conversation = { published.value },
            currentSession = currentIssuer::get,
            textDestination = { it.readOnlyDestination().copy(sendAccess = sendAccess.value) },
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
            },
            sessionForEvents = { events -> currentIssuer.get().takeIf { port.requests.singleOrNull() === events } },
        )
        val registration = compose.runOnUiThread { MainActivity.installNativeSessionPort(application, chatPort) }
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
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
                compose.runOnIdle {
                    val admitted = checkNotNull(chat.value)
                    admitted.updateScope(admitted.scope, rosterChanged = true)
                    sendAccess.value = LiveChatTextAccess.Denied
                }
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
                compose.runOnIdle {
                    sendAccess.value = LiveChatTextAccess.Allowed
                    published.value = offeredText(checkNotNull(chat.value))
                }
                assertReadOnlyChat()
                stop.performClick()
                compose.onNodeWithText("Disconnected").assertIsDisplayed()
                assertEquals(1, compose.runOnIdle { stops })
            }
        } finally {
            compose.runOnUiThread { registration.close() }
        }
    }

    @Test
    fun registeredChatPortKeepsOnlyCurrentIssuerCallEvidenceAcrossReconnectOffline() =
        checkChatReconnect(latePriorIssuer = false)

    @Test
    fun unrecordedPriorIssuerCannotClaimReplacementAdmissionOffline() =
        checkChatReconnect(latePriorIssuer = true)

    private fun checkChatReconnect(latePriorIssuer: Boolean) {
        val application = ApplicationProvider.getApplicationContext<Application>()
        val port = TestPort()
        val stopped = mutableListOf<LiveChatSession>()
        val first = TestChatOwner("First verified room") { stopped += it }
        val second = TestChatOwner("Second verified room") { stopped += it }
        val currentOwner = mutableStateOf<TestChatOwner?>(null)
        val currentSession = { currentOwner.value?.session }
        var eligibilityCalls = 0
        var selectionCalls = 0
        var replaceIssuerDuringEligibility = false
        val rendered = mutableStateOf<InteractiveChannelChat?>(null)
        val conversation = mutableStateOf<LiveChatConversation?>(null)
        val call = LiveChatCall(LiveChatChannel(2), confirmedMuted = true)
        val currentCall = mutableStateOf<DebugChatCallEvidence?>(null)
        val priorMessage = "Previous sample transcript"
        fun publishChat(owner: TestChatOwner) {
            rendered.value?.close()
            val chat = owner.admit(currentSession)
            owner.incoming = priorMessage.takeIf { owner === first }
            if (owner.incoming != null) check(chat.poll(chat.scope))
            rendered.value = chat
            conversation.value = chat.conversation
        }
        val chatPort = DebugChatPort(
            port = port,
            selectableChannel = { state ->
                eligibilityCalls++
                if (replaceIssuerDuringEligibility) currentOwner.value = first
                state.channels.singleOrNull { it.members.any(LiveMember::self) }?.id
            },
            onChannelSelected = { selected ->
                selectionCalls++
                val owner = checkNotNull(currentOwner.value)
                assertEquals(owner.scope.channel.value, selected)
                publishChat(owner)
            },
            renderedChat = { rendered.value },
            conversation = { conversation.value },
            currentSession = currentSession,
            textDestination = { it.readOnlyDestination() },
            onStop = { issuer, chat, disconnect ->
                check(!latePriorIssuer) { "Expected browser Stop" }
                assertSame(currentSession(), issuer)
                assertSame(rendered.value, chat)
                try {
                    chat.close()
                } finally {
                    disconnect()
                }
            },
            currentCall = { currentCall.value },
            sessionForEvents = { events ->
                val owner = currentOwner.value
                val index = if (owner === first) 0 else 1
                owner?.session?.takeIf { events === port.requests.getOrNull(index) }
            },
        )
        val registration = compose.runOnUiThread { MainActivity.installNativeSessionPort(application, chatPort) }
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
                val mutedCall = compose.onNode(hasText("Mic muted") or hasContentDescription("Mic muted"))
                val stop = compose.onNodeWithContentDescription("Stop connection")
                val browserStop = compose.onNodeWithText("Stop connection")
                val row = compose.onNodeWithTag("live-selectable-channel")
                val initial = connect(port, 1)
                if (!latePriorIssuer) {
                    currentOwner.value = first
                    currentCall.value = DebugChatCallEvidence(first.session, call)
                }
                initial.connected(first, snapshot("First room", "First listener"))
                if (latePriorIssuer) {
                    browserStop.performClick()
                } else {
                    val priorClick = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
                    compose.runOnIdle {
                        val before = eligibilityCalls to selectionCalls
                        currentOwner.value = second
                        priorClick()
                        assertEquals(before, eligibilityCalls to selectionCalls)
                        currentOwner.value = first
                    }
                    row.performClick()
                    compose.onNodeWithText(priorMessage).assertIsDisplayed()
                    mutedCall.assertIsDisplayed()
                    stop.performClick()
                }
                compose.onNodeWithText("Disconnected").assertIsDisplayed()
                val beforeReconnect = compose.runOnIdle { eligibilityCalls to selectionCalls }

                val reconnect = connect(port, 2)
                reconnect.connected(second, snapshot("Second room", "Second listener"))
                if (latePriorIssuer) compose.runOnIdle {
                    currentOwner.value = first
                    currentCall.value = DebugChatCallEvidence(first.session, call)
                    publishChat(first)
                }
                assertRosterDisplayed("Second room", "Second listener", first.channelName, priorMessage)
                browserStop.assertIsEnabled()
                row.assertDoesNotExist()
                compose.runOnIdle {
                    assertEquals(beforeReconnect, eligibilityCalls to selectionCalls)
                    currentOwner.value = second
                }

                val replacementClick = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
                compose.runOnIdle {
                    val checks = eligibilityCalls
                    val selections = selectionCalls
                    currentOwner.value = first
                    replacementClick()
                    assertEquals(checks, eligibilityCalls)
                    currentOwner.value = second
                    replaceIssuerDuringEligibility = true
                    replacementClick()
                    assertEquals(checks + 1, eligibilityCalls)
                    assertEquals(selections, selectionCalls)
                    replaceIssuerDuringEligibility = false
                    currentOwner.value = second
                }
                row.performClick()
                compose.onNodeWithText(second.channelName).assertIsDisplayed()
                compose.onNodeWithText(priorMessage).assertDoesNotExist()
                mutedCall.assertDoesNotExist()
                compose.runOnIdle { currentCall.value = DebugChatCallEvidence(second.session, call) }
                mutedCall.assertIsDisplayed()
                if (latePriorIssuer) {
                    compose.runOnIdle {
                        currentOwner.value = first
                        publishChat(first)
                    }
                    browserStop.performClick()
                } else {
                    stop.performClick()
                }
                compose.onNodeWithText("Disconnected").assertIsDisplayed()
                assertEquals(listOf(first.session, second.session), compose.runOnIdle { stopped.toList() })
            }
        } finally {
            compose.runOnUiThread { registration.close() }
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

        fun admit(currentSession: () -> LiveChatSession?, sendEnabled: Boolean = false): InteractiveChannelChat {
            val immediate = Executor { it.run() }
            return checkNotNull(InteractiveChannelChat.admit(
                this, currentSession, scope.channel, immediate, immediate, sendEnabled = sendEnabled, onConversationChanged = {},
            ))
        }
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
