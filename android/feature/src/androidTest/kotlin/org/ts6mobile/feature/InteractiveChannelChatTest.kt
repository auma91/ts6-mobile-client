package org.ts6mobile.feature

import androidx.compose.runtime.MutableState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class InteractiveChannelChatTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun textWorksWithoutMicOrCallAndSelectionLeavesCallUnchanged() {
        val reply = LiveChatMessage.VerifiedRemote("Text without microphone access")
        val initial = projection(messages = listOf(reply)).copy(activeCall = null)
        val state = mutableStateOf(initial)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        show(state, sends)

        transcriptText(reply.text)
        compose.onNodeWithText("Mic muted").assertDoesNotExist()
        field().performTextInput("Text only")
        send().performSemanticsAction(SemanticsActions.OnClick)
        val sent = LiveChannelChatEvent.Send(scope, firstRequest, "Text only")

        val call = LiveChatCall(LiveChatChannel(10), confirmedMuted = true)
        val otherRoom = LiveChatScope(LiveChatEpoch(2), LiveChatChannel(8))
        val blocked = projection(at = otherRoom, messages = listOf(reply))
            .withAccess(LiveChatTextAccess.MembershipRequired)
            .copy(activeCall = call, admittedScope = null)
        update(state, blocked)
        compose.onNodeWithText("To send here, you need to choose to switch to this room on the server.").assertIsDisplayed()
        compose.onNodeWithText("Mic muted").assertIsDisplayed()
        compose.onNodeWithText("Atrium").assertDoesNotExist()
        compose.onNodeWithText("Join muted").assertDoesNotExist()
        transcript().assertDoesNotExist()
        field().assertDoesNotExist()
        assertEquals(listOf(session to sent), compose.runOnIdle { sends.toList() })

        val allowed = projection(at = otherRoom, messages = listOf(reply)).copy(activeCall = call)
        val receiveOnly = allowed.copy(textDestination = checkNotNull(allowed.textDestination).copy(
            sendAccess = LiveChatTextAccess.MembershipRequired,
        ))
        update(state, receiveOnly)
        transcriptText("To send here, you need to choose to switch to this room on the server.")
        transcriptText(reply.text)
        field().assertDoesNotExist()
        compose.onNodeWithText("Mic muted").assertIsDisplayed()

        update(state, allowed)
        transcriptText(reply.text)
        compose.onNodeWithText("Mic muted").assertIsDisplayed()
        send().assertIsNotEnabled()
        update(state, allowed.copy(activeCall = call.copy(confirmedMuted = false)))
        compose.onNodeWithText("Mic muted").assertDoesNotExist()
        transcriptText(reply.text)
        field().assertIsDisplayed()
        assertEquals(listOf(session to sent), compose.runOnIdle { sends.toList() })
    }

    @Test
    fun retainedSendAndStopCannotTargetReplacementBeforeRecomposition() {
        val state = mutableStateOf(projection())
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<LiveChatSession>()
        show(state, sends, onStop = { stops.add(it) })

        field().performTextInput("Previous draft")
        val oldSend = send().assertIsEnabled().clickAction()
        val oldStop = stop().clickAction()
        val replacement = LiveChatSession()
        compose.runOnIdle {
            state.value = projection(session = replacement) // Same scope and request numbers.
            oldSend()
            oldStop()
            assertTrue(sends.isEmpty())
            assertTrue(stops.isEmpty())
        }

        send().assertIsNotEnabled()
        field().performTextInput("Replacement draft")
        send().performClick()
        stop().performClick()
        val sent = LiveChannelChatEvent.Send(scope, firstRequest, "Replacement draft")
        assertEquals(listOf(replacement to sent), compose.runOnIdle { sends.toList() })
        assertEquals(listOf(replacement), compose.runOnIdle { stops.toList() })
    }

    @Test
    fun mutedSessionCanStopOnceDuringMembershipDenialWithoutTextAdmission() {
        val otherRoom = LiveChatScope(LiveChatEpoch(2), LiveChatChannel(8))
        val blocked = projection(at = otherRoom)
            .withAccess(LiveChatTextAccess.MembershipRequired)
            .copy(admittedScope = null, conversation = null)
        val state = mutableStateOf(blocked)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<LiveChatSession>()
        show(state, sends, onStop = { stops.add(it) })

        compose.onNodeWithText("To send here, you need to choose to switch to this room on the server.").assertIsDisplayed()
        compose.onNodeWithText("Mic muted").assertIsDisplayed()
        field().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled()

        update(state, blocked.copy(textDestination = null))
        compose.onNodeWithText("Mic muted").assertIsDisplayed()
        field().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled()

        update(state, blocked)
        val stopCurrent = stop().clickAction()
        compose.runOnIdle {
            stopCurrent()
            stopCurrent()
        }
        assertEquals(listOf(session), compose.runOnIdle { stops.toList() })
        assertTrue(compose.runOnIdle { sends.isEmpty() })
    }

    private fun transcriptText(text: String) {
        transcript().performScrollToNode(hasText(text))
        compose.onNodeWithText(text).assertIsDisplayed()
    }

    private fun transcript() = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))

    private fun show(
        state: MutableState<Projection>,
        sends: MutableList<Pair<LiveChatSession, LiveChannelChatEvent.Send>>,
        queued: Boolean = true,
        currentSession: () -> LiveChatSession? = { state.value.session },
        onStop: (LiveChatSession) -> Unit = {},
        recoverFailedDraft: (LiveChatSession, LiveChatScope, LiveChatRequestId) -> String? = { _, _, _ -> null },
    ) {
        compose.setContent {
            val projection = state.value
            InteractiveChannelChat(
                conversation = projection.conversation,
                admittedScope = projection.admittedScope,
                session = projection.session,
                currentSession = currentSession,
                textDestination = projection.textDestination,
                activeCall = projection.activeCall,
                onSend = { issuer, event ->
                    sends.add(issuer to event)
                    queued
                },
                onStop = onStop,
                recoverFailedDraft = recoverFailedDraft,
            )
        }
    }

    private fun update(state: MutableState<Projection>, projection: Projection) {
        compose.runOnIdle { state.value = projection }
    }

    private fun SemanticsNodeInteraction.clickAction() =
        requireNotNull(fetchSemanticsNode().config[SemanticsActions.OnClick].action)

    private fun field() = compose.onNodeWithContentDescription("Channel message")
    private fun send() = compose.onNodeWithText("Send")
    private fun stop() = compose.onNodeWithContentDescription("Stop connection")

    private data class Projection(
        val session: LiveChatSession?,
        val admittedScope: LiveChatScope?,
        val conversation: LiveChatConversation?,
        val textDestination: LiveChatTextDestination?,
        val activeCall: LiveChatCall?,
    ) {
        fun withAccess(access: LiveChatTextAccess) = copy(
            textDestination = checkNotNull(textDestination).copy(readAccess = access, sendAccess = access),
        )
    }

    private val session = LiveChatSession()
    private val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(3))
    private val firstRequest = LiveChatRequestId(7)

    private fun projection(
        at: LiveChatScope = scope,
        grant: LiveChatRequestId? = firstRequest,
        messages: List<LiveChatMessage> = emptyList(),
        session: LiveChatSession = this.session,
    ) = Projection(
        session = session,
        admittedScope = at,
        conversation = LiveChatConversation(at, "Atrium", "Listener", "Peer", grant, messages, session = session),
        textDestination = LiveChatTextDestination(
            session = session,
            selectedChannel = at.channel,
            actualSettledChannel = scope.channel,
            readAccess = LiveChatTextAccess.Allowed,
            sendAccess = LiveChatTextAccess.Allowed,
            authorizedScope = at,
        ),
        activeCall = LiveChatCall(scope.channel, confirmedMuted = true),
    )
}
