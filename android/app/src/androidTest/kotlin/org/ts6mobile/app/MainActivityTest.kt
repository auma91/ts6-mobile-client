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
import org.junit.Assert.assertSame
import org.junit.Rule
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveChatCall
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage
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
        var stops = 0
        val owner = TestChatOwner("Verified sample room") { stops++ }
        fun destination(rendered: InteractiveChannelChat) = rendered.readOnlyDestination()
            .takeIf { chat.value === rendered && currentIssuer.get() === rendered.session }

        val chatPort = DebugChatPort(
            port = port,
            selectableChannel = { state -> state.channels.singleOrNull { it.members.any(LiveMember::self) }?.id },
            onChannelSelected = { selected ->
                assertEquals(channel.value, selected)
                chat.value = owner.admit(currentIssuer::get)
            },
            renderedChat = { chat.value },
            conversation = { chat.value?.conversation },
            currentSession = currentIssuer::get,
            currentText = {
                val rendered = chat.value
                val conversation = rendered?.conversation
                LiveChatTextSnapshot(conversation?.scope, conversation, rendered?.let(::destination))
            },
            textDestination = ::destination,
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
    fun registeredChatPortKeepsOnlyCurrentIssuerCallEvidenceAcrossReconnectOffline() {
        val application = ApplicationProvider.getApplicationContext<Application>()
        val port = TestPort()
        val stopped = mutableListOf<LiveChatSession>()
        val first = TestChatOwner("First verified room") { stopped += it }
        val second = TestChatOwner("Second verified room") { stopped += it }
        val currentOwner = AtomicReference(first)
        val currentSession = { currentOwner.get().session }
        val rendered = mutableStateOf<InteractiveChannelChat?>(null)
        val conversation = mutableStateOf<LiveChatConversation?>(null)
        val call = LiveChatCall(LiveChatChannel(2), confirmedMuted = true)
        val currentCall = mutableStateOf(DebugChatCallEvidence(first.session, call))
        val priorMessage = "Previous sample transcript"
        val chatPort = DebugChatPort(
            port = port,
            selectableChannel = { state -> state.channels.singleOrNull { it.members.any(LiveMember::self) }?.id },
            onChannelSelected = { selected ->
                val owner = currentOwner.get()
                assertEquals(owner.scope.channel.value, selected)
                rendered.value?.close()
                val chat = owner.admit(currentSession)
                rendered.value = chat
                conversation.value = chat.conversation?.copy(
                    messages = if (owner === first) listOf(LiveChatMessage.VerifiedRemote(priorMessage)) else emptyList(),
                )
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
                assertSame(currentSession(), issuer)
                assertSame(rendered.value, chat)
                try {
                    chat.close()
                } finally {
                    disconnect()
                }
            },
            recoverFailedDraft = { _, _, _ -> null },
            currentCall = { currentCall.value },
        )
        val registration = compose.runOnUiThread { MainActivity.installNativeSessionPort(application, chatPort) }
        try {
            ActivityScenario.launch(MainActivity::class.java).use {
                val mutedCall = compose.onNode(hasText("Mic muted") or hasContentDescription("Mic muted"))
                val stop = compose.onNodeWithContentDescription("Stop connection")
                val row = compose.onNodeWithTag("live-selectable-channel")
                connect(port, 1).connected(first, snapshot("First room", "First listener"))
                row.performClick()
                compose.onNodeWithText(priorMessage).assertIsDisplayed()
                mutedCall.assertIsDisplayed()
                stop.performClick()
                compose.onNodeWithText("Disconnected").assertIsDisplayed()

                val reconnect = connect(port, 2)
                // Leave the old render and call evidence published as the issuer changes.
                currentOwner.set(second)
                reconnect.connected(second, snapshot("Second room", "Second listener"))
                assertRosterDisplayed("Second room", "Second listener", first.channelName, priorMessage)
                compose.onNodeWithText("Stop connection").assertIsEnabled()

                row.performClick()
                compose.onNodeWithText(second.channelName).assertIsDisplayed()
                compose.onNodeWithText(priorMessage).assertDoesNotExist()
                mutedCall.assertDoesNotExist()
                compose.runOnIdle { currentCall.value = DebugChatCallEvidence(second.session, call) }
                mutedCall.assertIsDisplayed()
                stop.performClick()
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
