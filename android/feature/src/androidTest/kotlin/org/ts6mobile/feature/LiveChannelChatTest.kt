package org.ts6mobile.feature

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class LiveChannelChatTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun disclosureRequiresAdmissionMuteOptInAndMatchingScope() {
        val live = ready().let { it.copy(conversation = it.conversation!!.copy(messages = exchange)) }
        val state = mutableStateOf(live)
        compose.setContent { LiveChannelChat(state.value, {}) }

        for (hidden in listOf(
            live.copy(admittedScope = null),
            live.copy(confirmedMuted = false),
            live.copy(isolatedPairEnabled = false),
            live.copy(admittedScope = scope.copy(epoch = LiveChatEpoch(2))),
            live.copy(admittedScope = scope.copy(channel = LiveChatChannel(9))),
        )) {
            compose.runOnIdle { state.value = hidden }
            for (text in listOf("Atrium", "Listener (you)", "Peer", "Check one", "Reading you", "Send")) {
                compose.onNodeWithText(text).assertDoesNotExist()
            }
            field().assertDoesNotExist()
        }

        compose.runOnIdle { state.value = live }
        compose.onNodeWithText("Atrium").assertIsDisplayed()
        compose.onNodeWithText("Mic muted").assertIsDisplayed()
        val outgoing = compose.onNodeWithText("Check one").assertIsDisplayed()
        val remote = compose.onNodeWithText("Reading you").assertIsDisplayed()
        assertTrue(outgoing.getBoundsInRoot().top < remote.getBoundsInRoot().top)
        for ((status, label) in listOf(
            LiveChatSendStatus.Pending to "Pending",
            LiveChatSendStatus.AcceptedLocally to "Accepted locally",
            LiveChatSendStatus.Failed to "Send failed",
            LiveChatSendStatus.Uncertain to "Send outcome uncertain",
        )) {
            compose.runOnIdle {
                state.value = live.copy(conversation = live.conversation!!.copy(
                    messages = listOf(LiveChatMessage.Outgoing("Check one", status), exchange.last()),
                ))
            }
            compose.onNodeWithText(label).assertIsDisplayed()
            compose.onNodeWithText("Send").assertDoesNotExist()
        }
    }

    @Test
    fun stopRemainsOperableAfterMuteConfirmationOrOptInIsRevoked() {
        val initial = ready()
        val live = initial.copy(conversation = initial.conversation!!.copy(messages = listOf(exchange.last())))
        val state = mutableStateOf(live)
        val events = mutableListOf<LiveChannelChatEvent>()
        compose.setContent { LiveChannelChat(state.value, { events.add(it) }) }

        val stop = compose.onNodeWithContentDescription("Stop connection")
        for (revoked in listOf(live.copy(confirmedMuted = false), live.copy(isolatedPairEnabled = false))) {
            compose.runOnIdle { state.value = live }
            field().assertDoesNotExist()
            compose.onNodeWithText("Reading you").assertIsDisplayed()
            compose.runOnIdle { state.value = revoked }
            for (text in listOf("Atrium", "Listener (you)", "Peer", "Reading you", "Send")) {
                compose.onNodeWithText(text).assertDoesNotExist()
            }
            field().assertDoesNotExist()
            if (!revoked.confirmedMuted) {
                compose.onNodeWithText("Mic muted").assertDoesNotExist()
                compose.onNodeWithContentDescription("Mic muted").assertDoesNotExist()
            }
            stop.assertIsDisplayed().assertIsEnabled().assertHeightIsAtLeast(48.dp)
                .performTouchInput { click() }
        }
        val expected = LiveChannelChatEvent.Stop(scope)
        assertEquals(listOf(expected, expected), compose.runOnIdle { events.toList() })

        compose.runOnIdle { state.value = live.copy(admittedScope = null) }
        stop.assertDoesNotExist()
    }

    private fun field() = compose.onNodeWithContentDescription("Channel message")

    private val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(3))
    private val request = LiveChatRequestId(7)
    private val exchange = listOf(
        LiveChatMessage.Outgoing("Check one", LiveChatSendStatus.Pending),
        LiveChatMessage.VerifiedRemote("Reading you"),
    )

    private fun ready(at: LiveChatScope = scope, grant: LiveChatRequestId = request) = LiveChannelChatState(
        admittedScope = at,
        confirmedMuted = true,
        isolatedPairEnabled = true,
        conversation = LiveChatConversation(at, "Atrium", "Listener", "Peer", grant),
    )
}
