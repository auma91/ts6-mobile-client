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
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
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
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSession
import org.ts6mobile.feature.LiveChatTextAccess
import org.ts6mobile.feature.LiveChatTextDestination
import org.ts6mobile.feature.LiveChatTextSnapshot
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
    fun registeredChatPortUsesAdmittedChatAndOnlyStopsTheCurrentRenderOffline() {
        val application = ApplicationProvider.getApplicationContext<Application>()
        val port = TestPort()
        val channel = LiveChatChannel(1)
        val currentIssuer = AtomicReference<LiveChatSession?>()
        val chat = mutableStateOf<InteractiveChannelChat?>(null)
        val published = mutableStateOf(LiveChatTextSnapshot(null, null, null))
        var stops = 0
        val owner = TestChatOwner("Verified sample room") { stops++ }

        val chatPort = DebugChatPort(
            port = port,
            selectableChannel = { state -> state.channels.singleOrNull { it.members.any(LiveMember::self) }?.id },
            onChannelSelected = { selected ->
                assertEquals(channel.value, selected)
                val admitted = owner.admit(currentIssuer::get)
                chat.value = admitted
                if (published.value.conversation == null) published.value = admitted.readOnlySnapshot()
            },
            renderedChat = { chat.value },
            conversation = { published.value.conversation },
            currentSession = currentIssuer::get,
            currentText = { published.value },
            textDestination = { published.value.textDestination },
            onSend = { _, _ -> error("Unexpected send") },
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
            recoverFailedDraft = { _, _, _ -> null },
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
                compose.onNodeWithText(owner.channelName).assertIsDisplayed()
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
                compose.runOnIdle { published.value = checkNotNull(chat.value).readOnlySnapshot() }
                compose.onNodeWithText(owner.channelName).assertIsDisplayed()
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
            rendered.value = chat
            conversation.value = chat.conversation?.copy(
                messages = if (owner === first) listOf(LiveChatMessage.VerifiedRemote(priorMessage)) else emptyList(),
            )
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
            currentText = {
                val text = conversation.value
                LiveChatTextSnapshot(text?.scope, text, rendered.value?.readOnlyDestination())
            },
            textDestination = { it.readOnlyDestination() },
            onSend = { _, _ -> error("Unexpected send") },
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
            recoverFailedDraft = { _, _, _ -> error("Unexpected recovery") },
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
                    val stale = checkNotNull(rendered.value)
                    val dispatch = DebugChatDispatch(chatPort, stale, reconnect) { reconnect }
                    val request = LiveChatRequestId(1)
                    assertFalse(dispatch.send(first.session, LiveChannelChatEvent.Send(stale.scope, request, "old draft")))
                    assertNull(dispatch.recoverFailedDraft(first.session, stale.scope, request))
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

    @Test
    fun staleAttemptAndSameIssuerBridgeRejectSendAndDraftRecoveryOffline() {
        val owner = TestChatOwner("Sample room") {}
        val first = owner.admit { owner.session }
        val replacement = owner.admit { owner.session }
        var rendered = first
        val events = object : NativeSessionPort.Events {
            override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) = Unit
            override fun snapshot(snapshot: LiveSessionState) = Unit
            override fun failed() = Unit
        }
        var currentAttempt: NativeSessionPort.Events? = events
        var sends = 0
        var recoveries = 0
        val port = DebugChatPort(
            port = TestPort(),
            selectableChannel = { null },
            onChannelSelected = {},
            renderedChat = { rendered },
            conversation = { first.conversation },
            currentSession = { owner.session },
            currentText = { first.readOnlySnapshot() },
            textDestination = { first.readOnlyDestination() },
            onSend = { _, _ ->
                sends++
                true
            },
            onStop = { _, _, _ -> error("Unexpected stop") },
            recoverFailedDraft = { _, _, _ ->
                recoveries++
                "sample draft"
            },
            sessionForEvents = { expected -> owner.session.takeIf { events === expected } },
        )
        val original = DebugChatDispatch(port, first, events) { currentAttempt }
        val request = LiveChatRequestId(1)
        val event = LiveChannelChatEvent.Send(first.scope, request, "sample draft")
        assertTrue(original.send(owner.session, event))
        assertEquals(event.text, original.recoverFailedDraft(owner.session, first.scope, request))

        currentAttempt = null
        assertFalse(original.send(owner.session, event))
        assertNull(original.recoverFailedDraft(owner.session, first.scope, request))

        currentAttempt = events
        rendered = replacement
        assertFalse(original.send(owner.session, event))
        assertNull(original.recoverFailedDraft(owner.session, first.scope, request))
        val next = DebugChatDispatch(port, replacement, events) { currentAttempt }
        assertFalse(next.send(owner.session, event))
        assertNull(next.recoverFailedDraft(owner.session, first.scope, request))
        assertEquals(1, sends)
        assertEquals(1, recoveries)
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

    private fun InteractiveChannelChat.readOnlySnapshot() =
        LiveChatTextSnapshot(scope, conversation, readOnlyDestination())

    private class TestChatOwner(
        override val channelName: String,
        private val onStop: (LiveChatSession) -> Unit,
    ) : InteractiveChannelChat.VerifiedInteractiveOwner, NativeSessionPort.Owner {
        override val session = LiveChatSession()
        override val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(1))
        override val localName = "Sample listener"
        override val remoteName = "Sample peer"

        override fun textDestination(scope: LiveChatScope, target: LiveChatChannel): TextDestination? =
            TextDestination(target, target, TextAccess.Allowed, TextAccess.Denied)
                .takeIf { scope == this.scope && target == scope.channel }

        override fun takeChannel(scope: LiveChatScope, target: LiveChatChannel): String? = error("Unexpected read")

        override fun close(onClosed: (CloseResult) -> Unit) {
            onStop(session)
            onClosed(CloseResult.STOPPED)
        }

        fun admit(currentSession: () -> LiveChatSession?): InteractiveChannelChat {
            val noWork = Executor { error("Unexpected chat work") }
            return checkNotNull(InteractiveChannelChat.admit(
                this, currentSession, scope.channel, noWork, noWork, onConversationChanged = {},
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
