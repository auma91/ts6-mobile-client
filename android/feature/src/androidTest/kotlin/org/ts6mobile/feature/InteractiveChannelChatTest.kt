package org.ts6mobile.feature

import androidx.compose.runtime.MutableState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class InteractiveChannelChatTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun replacementGrantKeepsDraftAndDeclinesOlderProjection() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val events = mutableListOf<LiveChannelChatEvent>()
        show(state, events)

        field().performTextInput("Text for first grant")
        send().assertIsEnabled()
        val replacement = projection(grant = secondRequest)
        update(state, replacement.copy(textDestination = replacement.textDestination.copy(
            sendAccess = LiveChatTextAccess.Denied,
        )))
        field().assertDoesNotExist()
        update(state, initial)
        field().assertDoesNotExist()
        update(state, replacement)
        field().assertTextContains("Text for first grant")
        send().assertIsEnabled()
        update(state, initial)
        field().assertDoesNotExist()
        update(state, replacement)
        field().assertTextContains("Text for first grant")
        send().assertIsEnabled()
        assertEquals(emptyList<LiveChannelChatEvent>(), compose.runOnIdle { events.toList() })
    }

    @Test
    fun textWorksWithoutMicOrCallAndSelectionLeavesCallUnchanged() {
        val reply = LiveChatMessage.VerifiedRemote("Text without microphone access")
        val initial = projection(messages = listOf(reply)).copy(activeCall = null)
        val state = mutableStateOf(initial)
        val events = mutableListOf<LiveChannelChatEvent>()
        show(state, events)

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
        assertEquals(listOf(sent), compose.runOnIdle { events.toList() })

        val allowed = projection(at = otherRoom, messages = listOf(reply)).copy(activeCall = call)
        val receiveOnly = allowed.copy(textDestination = allowed.textDestination.copy(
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
        assertEquals(listOf(sent), compose.runOnIdle { events.toList() })
    }

    @Test
    fun stopCancelsImmediatelyAndWorksWithoutGrantOrTranscript() {
        val messages = listOf(LiveChatMessage.VerifiedRemote("Private transcript"))
        val state = mutableStateOf(projection(messages = messages))
        val events = mutableListOf<LiveChannelChatEvent>()
        show(state, events)

        field().performTextInput("Discard on stop")
        transcriptText("Private transcript")
        val lateSend = send().assertIsEnabled().clickAction()
        val stopCurrent = stop().clickAction()
        compose.runOnIdle {
            stopCurrent()
            lateSend()
            stopCurrent()
        }
        assertEquals(listOf(LiveChannelChatEvent.Stop(scope)), compose.runOnIdle { events.toList() })
        assertStoppedContentHidden()
        update(state, projection(grant = secondRequest, messages = messages))
        assertStoppedContentHidden()

        val withoutGrant = scope.copy(epoch = LiveChatEpoch(2))
        val undisclosed = scope.copy(epoch = LiveChatEpoch(3))
        val nextSession = LiveChatSession()
        update(state, projection(at = withoutGrant, grant = null, session = nextSession))
        field().assertDoesNotExist()
        update(state, projection(at = withoutGrant, session = nextSession))
        send().assertIsNotEnabled()
        update(state, projection(at = withoutGrant, grant = null, session = nextSession))
        stop().assertIsDisplayed().assertIsEnabled().performClick()
        update(state, projection(at = undisclosed, session = LiveChatSession()).copy(conversation = null))
        field().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled().performClick()

        assertEquals(
            listOf(scope, withoutGrant, undisclosed).map { LiveChannelChatEvent.Stop(it) },
            compose.runOnIdle { events.toList() },
        )
    }

    private fun assertStoppedContentHidden() {
        field().assertDoesNotExist()
        transcript().assertDoesNotExist()
        compose.onNodeWithText("Atrium").assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled()
    }

    private fun transcriptText(text: String) {
        transcript().performScrollToNode(hasText(text))
        compose.onNodeWithText(text).assertIsDisplayed()
    }

    private fun transcript() = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))

    private fun show(
        state: MutableState<Projection>,
        events: MutableList<LiveChannelChatEvent>,
        queued: Boolean = true,
        recoverFailedDraft: (LiveChatScope, LiveChatRequestId) -> String? = { _, _ -> null },
    ) {
        compose.setContent {
            val projection = state.value
            InteractiveChannelChat(
                conversation = projection.conversation,
                admittedScope = projection.admittedScope,
                session = projection.session,
                textDestination = projection.textDestination,
                activeCall = projection.activeCall,
                onEvent = {
                    events.add(it)
                    queued
                },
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
        val textDestination: LiveChatTextDestination,
        val activeCall: LiveChatCall?,
    ) {
        fun withAccess(access: LiveChatTextAccess) = copy(
            textDestination = textDestination.copy(readAccess = access, sendAccess = access),
        )
    }

    private val session = LiveChatSession()
    private val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(3))
    private val firstRequest = LiveChatRequestId(7)
    private val secondRequest = LiveChatRequestId(8)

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
