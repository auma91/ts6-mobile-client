package org.ts6mobile.feature

import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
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
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test

class InteractiveChannelChatTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun twoExplicitSendsUseFreshRequestsAlongsideVerifiedReplies() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val events = mutableListOf<LiveChannelChatEvent>()
        show(state, events)

        field().performTextInput("Check one")
        field().performImeAction()
        assertEquals(emptyList<LiveChannelChatEvent>(), compose.runOnIdle { events.toList() })
        field().assertTextContains("Check one")
        val sendFirst = send().assertIsEnabled().clickAction()
        compose.runOnIdle {
            sendFirst()
            sendFirst()
        }
        val first = LiveChannelChatEvent.Send(scope, firstRequest, "Check one")
        assertEquals(listOf(first), compose.runOnIdle { events.toList() })
        field().assertDoesNotExist()

        val reply = LiveChatMessage.VerifiedRemote("Reading you")
        update(state, projection(grant = null, messages = listOf(
            LiveChatMessage.Outgoing("Check one", LiveChatSendStatus.Pending), reply,
        )))
        transcriptText("Pending")
        transcriptText(reply.text)
        field().assertDoesNotExist()

        val firstExchange = listOf(
            LiveChatMessage.Outgoing("Check one", LiveChatSendStatus.AcceptedLocally), reply,
        )
        update(state, projection(grant = secondRequest, messages = firstExchange))
        send().assertIsNotEnabled()
        field().performTextInput("Check two")
        transcriptText("Accepted locally")
        field().assertTextContains("Check two")
        send().performSemanticsAction(SemanticsActions.OnClick)
        val second = LiveChannelChatEvent.Send(scope, secondRequest, "Check two")
        field().assertDoesNotExist()

        val secondReply = LiveChatMessage.VerifiedRemote("Reading you again")
        update(state, projection(grant = null, messages = firstExchange + listOf(
            LiveChatMessage.Outgoing("Check two", LiveChatSendStatus.Uncertain), secondReply,
        )))
        transcriptText(secondReply.text)
        transcriptText("Send outcome uncertain")
        update(state, initial.copy(admittedScope = null))
        update(state, initial)
        field().assertDoesNotExist()
        update(state, projection(grant = secondRequest, messages = firstExchange))
        field().assertDoesNotExist()
        assertEquals(listOf(first, second), compose.runOnIdle { events.toList() })
    }

    @Test
    fun replacementGrantDiscardsDraftAndDeclinesOlderProjection() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val events = mutableListOf<LiveChannelChatEvent>()
        show(state, events)

        field().performTextInput("Text for first grant")
        send().assertIsEnabled()
        val replacement = projection(grant = secondRequest)
        update(state, replacement)
        send().assertIsNotEnabled()
        update(state, initial)
        field().assertDoesNotExist()
        update(state, replacement)
        send().assertIsNotEnabled()
        assertEquals(emptyList<LiveChannelChatEvent>(), compose.runOnIdle { events.toList() })
    }

    @Test
    fun admissionAndMuteChangesDiscardDraftAndRejectOldScopes() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val events = mutableListOf<LiveChannelChatEvent>()
        show(state, events)

        for (revoked in listOf(
            initial.copy(confirmedMuted = false),
            initial.copy(conversation = null),
            initial.copy(admittedScope = null),
        )) {
            field().performTextInput("Draft before revocation")
            send().assertIsEnabled()
            update(state, revoked)
            field().assertDoesNotExist()
            transcript().assertDoesNotExist()
            if (revoked.admittedScope == null) stop().assertDoesNotExist()
            else stop().assertIsDisplayed().assertIsEnabled()
            update(state, initial)
            send().assertIsNotEnabled()
        }

        field().performTextInput("Draft for previous members")
        send().assertIsEnabled()
        val next = scope.copy(epoch = LiveChatEpoch(2))
        update(state, initial.copy(admittedScope = next))
        field().assertDoesNotExist()
        transcript().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled()
        update(state, projection(at = next))
        send().assertIsNotEnabled()
        for (stale in listOf(initial, projection(at = next.copy(channel = LiveChatChannel(9))))) {
            update(state, stale)
            field().assertDoesNotExist()
            transcript().assertDoesNotExist()
            stop().assertDoesNotExist()
        }
        update(state, projection(at = next))
        send().assertIsNotEnabled()
        field().performTextInput("Text for current members")
        send().performSemanticsAction(SemanticsActions.OnClick)
        val sent = LiveChannelChatEvent.Send(next, firstRequest, "Text for current members")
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
        update(state, projection(at = withoutGrant, grant = null))
        field().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled().performClick()
        update(state, projection(at = undisclosed).copy(conversation = null))
        field().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled().performClick()

        assertEquals(
            listOf(scope, withoutGrant, undisclosed).map { LiveChannelChatEvent.Stop(it) },
            compose.runOnIdle { events.toList() },
        )
    }

    @Test
    fun retainedActionsAreFencedAcrossGrantRevocationScopeChangeAndStop() {
        val state = mutableStateOf(projection())
        val events = mutableListOf<LiveChannelChatEvent>()
        var current: InteractiveChatPresentation? = null
        var dismissals = 0
        val dismiss = { dismissals += 1 }
        compose.setContent {
            val projection = state.value
            val chat = rememberInteractiveChat(
                conversation = projection.conversation,
                admittedScope = projection.admittedScope,
                confirmedMuted = projection.confirmedMuted,
                onEvent = { events.add(it) },
            )
            SideEffect { current = chat }
        }

        val first = compose.runOnIdle { requireNotNull(current) }
        val replacement = projection(grant = secondRequest)
        update(state, replacement)
        compose.runOnIdle { first.send("Replaced grant", dismiss) }
        for (revoked in listOf(
            replacement.copy(conversation = replacement.conversation!!.copy(requestId = null)),
            replacement.copy(confirmedMuted = false),
            replacement.copy(conversation = null),
            replacement.copy(admittedScope = null),
        )) {
            val before = compose.runOnIdle { requireNotNull(current) }
            update(state, revoked)
            assertNull(compose.runOnIdle { current?.requestId })
            update(state, replacement)
            compose.runOnIdle {
                before.send("Revoked action", dismiss)
                if (revoked.admittedScope == null) before.stop(dismiss)
            }
        }

        val beforeMove = compose.runOnIdle { requireNotNull(current) }
        val next = scope.copy(epoch = LiveChatEpoch(2))
        update(state, projection(at = next))
        compose.runOnIdle {
            beforeMove.send("Previous scope", dismiss)
            beforeMove.stop(dismiss)
            val live = requireNotNull(current)
            live.send("Current scope", dismiss)
            live.send("Duplicate action", dismiss)
        }
        val expected = LiveChannelChatEvent.Send(next, firstRequest, "Current scope")
        assertEquals(listOf(expected), compose.runOnIdle { events.toList() })
        update(state, replacement)
        assertNull(compose.runOnIdle { current })
        update(state, projection(at = next))
        assertNull(compose.runOnIdle { current?.requestId })

        update(state, projection(at = next, grant = secondRequest))
        compose.runOnIdle {
            val live = requireNotNull(current)
            live.stop(dismiss)
            live.send("Stopped scope", dismiss)
            live.stop(dismiss)
        }
        assertNull(compose.runOnIdle { current?.conversation })
        assertNull(compose.runOnIdle { current?.requestId })
        assertEquals(listOf(expected, LiveChannelChatEvent.Stop(next)), compose.runOnIdle { events.toList() })
        assertEquals(2, compose.runOnIdle { dismissals })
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

    private fun show(state: MutableState<Projection>, events: MutableList<LiveChannelChatEvent>) {
        compose.setContent {
            val projection = state.value
            InteractiveChannelChat(
                conversation = projection.conversation,
                admittedScope = projection.admittedScope,
                confirmedMuted = projection.confirmedMuted,
                onEvent = { events.add(it) },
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
        val admittedScope: LiveChatScope?,
        val conversation: LiveChatConversation?,
        val confirmedMuted: Boolean = true,
    )

    private val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(3))
    private val firstRequest = LiveChatRequestId(7)
    private val secondRequest = LiveChatRequestId(8)

    private fun projection(
        at: LiveChatScope = scope,
        grant: LiveChatRequestId? = firstRequest,
        messages: List<LiveChatMessage> = emptyList(),
    ) = Projection(at, LiveChatConversation(at, "Atrium", "Listener", "Peer", grant, messages))
}
