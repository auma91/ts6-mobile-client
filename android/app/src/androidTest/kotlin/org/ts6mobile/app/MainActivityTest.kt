package org.ts6mobile.app

import android.app.Application
import android.os.Looper
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.AnnotatedString
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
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
            currentText = { LiveChatTextSnapshot(null, null, null) }, textDestination = { null },
            onSend = { _, _ -> error("Unexpected send") }, onStop = { _, _, _ -> error("Expected browser Stop") },
            recoverFailedDraft = { _, _, _ -> error("Unexpected recovery") },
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
        val call = mutableStateOf<DebugChatCallEvidence?>(null)
        var readAccess = LiveChatTextAccess.Allowed
        var revokeOnOwnerLookup = false
        lateinit var workerTask: Runnable
        val worker = Executor { workerTask = it }
        val ui = Executor {
            if (Looper.myLooper() != Looper.getMainLooper()) throw RejectedExecutionException()
            it.run()
        }
        var stops = 0
        var stoppedRender: InteractiveChannelChat? = null
        var readsUntilSwap = 0
        var swapRender: () -> Unit = {}
        val owner = TestChatOwner("Verified sample room") { stops++ }
        val failedDraft = "Sample failed draft"
        fun offeredText(admitted: InteractiveChannelChat): LiveChatConversation? {
            val request = checkNotNull(admitted.conversation?.requestId)
            check(admitted.onEvent(LiveChannelChatEvent.Send(admitted.scope, request, failedDraft)))
            workerTask.run()
            return admitted.conversation
        }
        fun destination(admitted: InteractiveChannelChat) =
            admitted.readOnlyDestination().copy(readAccess = readAccess, sendAccess = LiveChatTextAccess.Allowed)
        val editor = compose.onNodeWithContentDescription("Channel message")
        val send = compose.onNodeWithText("Send")
        fun assertFailedChat(text: String = failedDraft) {
            compose.onNodeWithText(owner.channelName).assertIsDisplayed()
            compose.onNode(hasText(text) and !hasContentDescription("Channel message")).assertIsDisplayed()
            compose.onAllNodesWithText("Send failed")[0].assertIsDisplayed()
            send.assertIsDisplayed()
            editor.assertIsDisplayed()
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
                if (revokeOnOwnerLookup) {
                    revokeOnOwnerLookup = false
                    readAccess = LiveChatTextAccess.Denied
                }
                if (readsUntilSwap > 0 && --readsUntilSwap == 0) swapRender()
                chat.value
            },
            conversation = { published.value },
            currentSession = currentIssuer::get,
            currentText = {
                val admitted = chat.value
                LiveChatTextSnapshot(admitted?.scope, published.value, admitted?.let(::destination))
            },
            textDestination = ::destination,
            onSend = { issuer, event ->
                assertSame(owner.session, issuer)
                val admitted = checkNotNull(chat.value)
                admitted.onEvent(event).also { queued ->
                    if (queued) workerTask.run()
                    published.value = admitted.conversation
                }
            },
            onStop = { issuer, rendered, disconnect ->
                assertSame(owner.session, issuer)
                assertSame(chat.value, rendered)
                stoppedRender = rendered
                currentIssuer.set(null)
                try {
                    rendered.close()
                    chat.value = null
                } finally {
                    disconnect()
                }
                true
            },
            recoverFailedDraft = { issuer, scope, request ->
                assertSame(owner.session, issuer)
                chat.value?.recoverFailedDraft(scope, request)
            },
            currentCall = {
                call.value.also { revokeOnOwnerLookup = it != null && readAccess == LiveChatTextAccess.Allowed }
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
            assertFailedChat()
            val nextDraft = "Second failed draft"
            // Keep Send stationary by editing through the field without opening the IME.
            editor.performSemanticsAction(SemanticsActions.SetText) { setText ->
                assertTrue(setText(AnnotatedString(nextDraft)))
            }
            send.assertIsEnabled().performClick()
            assertFailedChat(nextDraft)
            editor.assertTextContains(nextDraft)
            val admitted = checkNotNull(chat.value)
            val cached = checkNotNull(published.value)
            val stop = compose.onNodeWithContentDescription("Stop connection")
            val mutedCall = compose.onNode(hasText("Mic muted") or hasContentDescription("Mic muted"))
            // Rebuilding the call display lets the final owner lookup revoke Read without invalidating Compose again.
            compose.runOnIdle { call.value = DebugChatCallEvidence(owner.session, LiveChatCall(LiveChatChannel(2), true)) }
            mutedCall.assertIsDisplayed()
            compose.runOnIdle {
                assertEquals(LiveChatTextAccess.Denied, readAccess)
                assertSame(admitted, chat.value)
                assertSame(cached, published.value)
                assertSame(cached, admitted.conversation)
            }
            compose.onNodeWithText(owner.channelName).assertDoesNotExist()
            compose.onNodeWithText(failedDraft).assertDoesNotExist()
            compose.onNodeWithText(nextDraft).assertDoesNotExist()
            compose.onNodeWithText("Send failed").assertDoesNotExist()
            editor.assertDoesNotExist()
            send.assertDoesNotExist()
            stop.assertIsEnabled()
            compose.runOnIdle {
                readAccess = LiveChatTextAccess.Allowed
                call.value = null
            }
            assertFailedChat(nextDraft)
            editor.assertTextContains(nextDraft)

            compose.runOnIdle { check(admitted.poll(admitted.scope)) }
            workerTask.run()
            assertNull(admitted.conversation)
            assertSame(cached, published.value)
            compose.onNodeWithText(failedDraft).assertDoesNotExist()
            compose.onNodeWithText(nextDraft).assertDoesNotExist()
            send.assertDoesNotExist()
            editor.assertDoesNotExist()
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
            assertFailedChat()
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
                assertNull(stoppedRender)
                assertEquals(0, stops)
                next
            }
            compose.onNodeWithText(owner.channelName).assertIsDisplayed()
            compose.onNodeWithText(failedDraft).assertDoesNotExist()
            stop.assertIsEnabled()
            stop.performClick()
            compose.onNodeWithText("Disconnected").assertIsDisplayed()
            assertEquals(1, compose.runOnIdle { stops })
            assertSame(replacement, compose.runOnIdle { stoppedRender })
        }
    }

    @Test
    fun registeredChatPortKeepsOnlyCurrentIssuerCallEvidenceAcrossReconnectOffline() =
        checkChatReconnect(latePriorIssuer = false)

    @Test
    fun unrecordedPriorIssuerCannotClaimReplacementAdmissionOffline() =
        checkChatReconnect(latePriorIssuer = true)

    private fun checkChatReconnect(latePriorIssuer: Boolean) {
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
            currentText = {
                LiveChatTextSnapshot(rendered.value?.scope, conversation.value, rendered.value?.readOnlyDestination())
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
                true
            },
            recoverFailedDraft = { _, _, _ -> error("Unexpected recovery") },
            currentCall = { currentCall.value },
            sessionForEvents = { events ->
                val owner = currentOwner.value
                val index = if (owner === first) 0 else 1
                owner?.session?.takeIf { events === port.requests.getOrNull(index) }
            },
        )
        withRegisteredActivity(chatPort) {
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
    }

    @Test
    fun staleAttemptAndSameIssuerBridgeRejectSendAndDraftRecoveryOffline() = compose.runOnUiThread {
        val owner = TestChatOwner("Sample room") {}
        val first = owner.admit({ owner.session }, sendEnabled = true)
        val replacement = owner.admit({ owner.session }, sendEnabled = true)
        var rendered = first
        val projection = checkNotNull(first.conversation)
        var cached = projection
        val firstDestination = first.readOnlyDestination().copy(sendAccess = LiveChatTextAccess.Allowed)
        var destination = firstDestination
        var text = LiveChatTextSnapshot(first.scope, projection, destination)
        val events = object : NativeSessionPort.Events {
            override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) = Unit
            override fun snapshot(snapshot: LiveSessionState) = Unit
            override fun failed() = Unit
        }
        var currentAttempt: NativeSessionPort.Events? = events
        var sends = 0
        var recoveries = 0
        var withdrawDuringRecovery = false
        var ownerChecksUntilDenial = 0
        val port = DebugChatPort(
            port = TestPort(),
            selectableChannel = { null },
            onChannelSelected = {},
            renderedChat = {
                if (ownerChecksUntilDenial > 0 && --ownerChecksUntilDenial == 0) {
                    destination = firstDestination.copy(sendAccess = LiveChatTextAccess.Denied)
                    text = LiveChatTextSnapshot(first.scope, projection, destination)
                }
                rendered
            },
            conversation = { cached },
            currentSession = { owner.session },
            currentText = { text },
            textDestination = { destination },
            onSend = { _, _ ->
                sends++
                true
            },
            onStop = { _, _, _ -> error("Unexpected stop") },
            recoverFailedDraft = { _, _, _ ->
                recoveries++
                if (withdrawDuringRecovery) first.updateScope(first.scope, rosterChanged = true)
                "sample draft"
            },
            sessionForEvents = { expected -> owner.session.takeIf { events === expected } },
        )
        val original = DebugChatDispatch(port, first, events) { currentAttempt }
        val request = checkNotNull(projection.requestId)
        val event = LiveChannelChatEvent.Send(first.scope, request, "sample draft")
        fun assertDispatchBlocked(dispatch: DebugChatDispatch, scope: LiveChatScope = first.scope) {
            assertFalse(dispatch.send(owner.session, event.copy(scope = scope)))
            assertNull(dispatch.recoverFailedDraft(owner.session, scope, request))
        }
        assertTrue(original.send(owner.session, event))
        assertEquals(event.text, original.recoverFailedDraft(owner.session, first.scope, request))
        assertFalse(original.send(owner.session, event.copy(requestId = LiveChatRequestId(request.value + 1))))

        // Revoke on the last owner lookup without changing the bridge, issuer or transcript.
        ownerChecksUntilDenial = 2
        assertFalse(original.send(owner.session, event))
        assertEquals(0, ownerChecksUntilDenial)
        assertEquals(1, sends)
        assertSame(projection, first.conversation)
        assertEquals(event.text, original.recoverFailedDraft(owner.session, first.scope, request))

        destination = firstDestination.copy(sendAccess = LiveChatTextAccess.Denied)
        text = LiveChatTextSnapshot(first.scope, projection, destination)
        assertFalse(original.send(owner.session, event))
        destination = firstDestination.copy(readAccess = LiveChatTextAccess.Denied)
        text = LiveChatTextSnapshot(first.scope, projection, destination)
        assertDispatchBlocked(original)
        destination = firstDestination
        cached = projection.copy()
        text = LiveChatTextSnapshot(first.scope, cached, destination)
        assertDispatchBlocked(original)
        cached = projection
        text = LiveChatTextSnapshot(first.scope, projection, destination)
        currentAttempt = null
        assertDispatchBlocked(original)

        currentAttempt = events
        rendered = replacement
        assertDispatchBlocked(original)
        val next = DebugChatDispatch(port, replacement, events) { currentAttempt }
        assertSame(owner.session, next.currentSession())
        destination = replacement.readOnlyDestination().copy(sendAccess = LiveChatTextAccess.Allowed)
        text = LiveChatTextSnapshot(replacement.scope, projection, destination)
        assertDispatchBlocked(next, replacement.scope)

        rendered = first
        destination = firstDestination
        text = LiveChatTextSnapshot(first.scope, projection, destination)
        withdrawDuringRecovery = true
        assertNull(original.recoverFailedDraft(owner.session, first.scope, request))
        assertSame(owner.session, original.currentSession())
        assertNull(first.conversation)
        assertDispatchBlocked(original)
        assertEquals(1, sends)
        assertEquals(3, recoveries)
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
