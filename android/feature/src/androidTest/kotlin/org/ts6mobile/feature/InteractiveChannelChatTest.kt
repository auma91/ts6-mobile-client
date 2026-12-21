package org.ts6mobile.feature

import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.referentialEqualityPolicy
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.SoftwareKeyboardController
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
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class InteractiveChannelChatTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun twoExplicitSendsUseFreshRequestsAlongsideVerifiedReplies() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        show(state, sends)

        field().performTextInput("Check one")
        field().performImeAction()
        assertTrue(compose.runOnIdle { sends.isEmpty() })
        field().assertTextContains("Check one")
        val sendFirst = send().assertIsEnabled().clickAction()
        compose.runOnIdle {
            sendFirst()
            sendFirst()
        }
        val first = session to LiveChannelChatEvent.Send(scope, firstRequest, "Check one")
        assertEquals(listOf(first), compose.runOnIdle { sends.toList() })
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
        val second = session to LiveChannelChatEvent.Send(scope, secondRequest, "Check two")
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
        assertEquals(listOf(first, second), compose.runOnIdle { sends.toList() })
    }

    @Test
    fun replacementGrantKeepsDraftAndDeclinesOlderProjection() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        show(state, sends)

        field().performTextInput("Text for first grant")
        send().assertIsEnabled()
        val replacement = projection(grant = secondRequest)
        update(state, replacement.copy(textDestination = checkNotNull(replacement.textDestination).copy(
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
        assertTrue(compose.runOnIdle { sends.isEmpty() })
    }

    @Test
    fun accessAndAdmissionGapsHideDraftAndRejectOldScopes() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<LiveChatSession>()
        show(state, sends, onStop = { stops.add(it) })

        field().performTextInput("Draft before revocation")
        for (revoked in listOf(
            initial.withAccess(LiveChatTextAccess.Denied),
            initial.withAccess(LiveChatTextAccess.Unknown),
            initial.copy(textDestination = checkNotNull(initial.textDestination).copy(actualSettledChannel = null)),
            initial.copy(conversation = null),
            initial.copy(admittedScope = null),
        )) {
            send().assertIsEnabled()
            update(state, revoked)
            field().assertDoesNotExist()
            transcript().assertDoesNotExist()
            stop().assertIsDisplayed().assertIsEnabled()
            update(state, initial)
            field().assertTextContains("Draft before revocation")
        }

        val next = LiveChatScope(LiveChatEpoch(2), LiveChatChannel(8))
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
            stop().assertIsDisplayed().assertIsEnabled()
        }
        update(state, projection(at = next))
        send().assertIsNotEnabled()
        field().performTextInput("Text for current members")
        send().performSemanticsAction(SemanticsActions.OnClick)
        val sent = session to LiveChannelChatEvent.Send(next, firstRequest, "Text for current members")
        assertEquals(listOf(sent), compose.runOnIdle { sends.toList() })

        val latest = projection(at = scope.copy(epoch = LiveChatEpoch(3)))
        update(state, latest)
        field().assertTextContains("Draft before revocation")
        assertEquals(listOf(sent), compose.runOnIdle { sends.toList() })

        val withoutAdmission = latest.copy(admittedScope = null, conversation = null, textDestination = null)
        update(state, withoutAdmission)
        field().assertDoesNotExist()
        transcript().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled().performClick()
        assertEquals(listOf(session), compose.runOnIdle { stops.toList() })
        assertEquals(listOf(sent), compose.runOnIdle { sends.toList() })
        stop().assertIsDisplayed().assertIsEnabled()
        update(state, withoutAdmission.copy(session = null))
        stop().assertDoesNotExist()
    }

    @Test
    fun replacementSessionCanReuseScopeAndRequestWithoutOldChat() {
        val initial = projection(messages = listOf(LiveChatMessage.VerifiedRemote("Previous session")))
        val state = mutableStateOf(initial)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<LiveChatSession>()
        val current = showPresentation(state, sends, onStop = { stops.add(it) })
        var dismissals = 0
        val dismiss = { dismissals += 1 }

        val oldChat = compose.runOnIdle {
            val chat = requireNotNull(current())
            assertEquals(initial.conversation, chat.conversation)
            assertEquals(firstRequest, chat.requestId)
            chat.editDraft("Previous draft")
            chat
        }
        assertEquals("Previous draft", compose.runOnIdle { current()?.draft })

        val replacementSession = LiveChatSession()
        val replacement = projection(
            messages = listOf(LiveChatMessage.VerifiedRemote("Replacement session")),
            session = replacementSession,
        )
        update(state, replacement)
        compose.runOnIdle {
            val chat = requireNotNull(current())
            assertEquals(replacement.conversation, chat.conversation)
            assertEquals(firstRequest, chat.requestId)
            assertEquals("", chat.draft)
            oldChat.send(dismiss)
            oldChat.editDraft("Stale edit")
            requireNotNull(oldChat.stop)(dismiss)
            assertTrue(sends.isEmpty())
            assertTrue(stops.isEmpty())
            assertEquals(0, dismissals)
        }
        assertEquals("", compose.runOnIdle { current()?.draft })

        update(state, replacement.copy(conversation = initial.conversation))
        compose.runOnIdle {
            val chat = requireNotNull(current())
            assertNull(chat.conversation)
            assertNull(chat.requestId)
            requireNotNull(chat.stop)
        }

        update(state, replacement)
        compose.runOnIdle {
            val chat = requireNotNull(current())
            assertEquals(replacement.conversation, chat.conversation)
            assertEquals(firstRequest, chat.requestId)
            chat.editDraft("Fresh draft")
            chat.send(dismiss)
            chat.send(dismiss)
        }
        assertNull(compose.runOnIdle { current()?.requestId })
        val sent = LiveChannelChatEvent.Send(scope, firstRequest, "Fresh draft")
        assertEquals(listOf(replacementSession to sent), compose.runOnIdle { sends.toList() })
        assertTrue(compose.runOnIdle { stops.isEmpty() })
        assertEquals(1, compose.runOnIdle { dismissals })
    }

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
    fun retainedSendRequiresCurrentTextBeforeAndAfterKeyboardDismissal() {
        val initial = projection()
        val conversation = checkNotNull(initial.conversation)
        val destination = checkNotNull(initial.textDestination)
        val denied = initial.copy(textDestination = destination.copy(sendAccess = LiveChatTextAccess.Denied))
        val state = mutableStateOf(initial, referentialEqualityPolicy())
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        var onHide: () -> Unit = {}
        show(state, sends, keyboard = object : SoftwareKeyboardController {
            override fun show() = Unit
            override fun hide() = onHide()
        })

        field().performTextInput("Original draft")
        val oldSend = send().assertIsEnabled().clickAction()
        compose.runOnIdle {
            onHide = { error("Stale Send dismissed the keyboard") }
            val changedText = listOf(
                initial.copy(textDestination = destination.copy(selectedChannel = LiveChatChannel(8))),
                initial.copy(textDestination = destination.copy(actualSettledChannel = LiveChatChannel(8))),
                denied,
                initial.copy(conversation = conversation.copy(requestId = LiveChatRequestId(8))),
                initial.copy(conversation = conversation.copy()),
            )
            for (changed in changedText) {
                state.value = changed
                oldSend()
                assertTrue(sends.isEmpty())
            }

            state.value = initial
            onHide = {
                onHide = {}
                oldSend()
                state.value = denied
            }
            oldSend()
            assertTrue(sends.isEmpty())
        }
        field().assertDoesNotExist()

        update(state, initial)
        val freshSend = send().assertIsEnabled().clickAction()
        compose.runOnIdle {
            freshSend()
            freshSend()
        }
        val sent = LiveChannelChatEvent.Send(scope, firstRequest, "Original draft")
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
    fun failedDraftRecoveryUsesOnlyTheCurrentIssuer() {
        val state = mutableStateOf(projection())
        var ownerSession = session
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val recoveries = mutableListOf<Triple<LiveChatSession, LiveChatScope, LiveChatRequestId>>()
        var failure: Pair<LiveChatSession, LiveChannelChatEvent.Send>? = null
        show(
            state, sends,
            currentSession = { ownerSession },
            recoverFailedDraft = { issuer, at, request ->
                recoveries.add(Triple(issuer, at, request))
                failure?.takeIf { (failedIssuer, sent) ->
                    issuer === failedIssuer && sent.scope == at && sent.requestId == request
                }?.second?.text
            },
        )

        field().performTextInput("Previous failure")
        send().performClick()
        val replacement = LiveChatSession()
        val priorRecoveries = compose.runOnIdle {
            failure = sends.single()
            ownerSession = replacement
            state.value = projection(grant = secondRequest)
            recoveries.size
        }
        send().assertIsNotEnabled()
        assertEquals(priorRecoveries, compose.runOnIdle { recoveries.size })

        update(state, projection(session = replacement))
        send().assertIsNotEnabled()
        field().performTextInput("Replacement failure")
        send().performClick()
        compose.runOnIdle {
            failure = sends.last()
            state.value = projection(grant = secondRequest, session = replacement)
        }
        field().assertTextContains("Replacement failure")
        assertEquals(Triple(replacement, scope, firstRequest), compose.runOnIdle { recoveries.last() })
        assertEquals(2, compose.runOnIdle { sends.size })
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

    @Test
    fun rejectedSendKeepsDraftForFreshGrantAndDisconnectClearsIt() {
        val initial = projection()
        val state = mutableStateOf(initial)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<LiveChatSession>()
        val current = showPresentation(state, sends, queued = false, onStop = { stops.add(it) })

        compose.runOnIdle {
            val chat = requireNotNull(current())
            assertEquals(firstRequest, chat.requestId)
            chat.editDraft("Keep on rejection")
            chat.send {}
            chat.send {}
        }
        val attempted = session to LiveChannelChatEvent.Send(scope, firstRequest, "Keep on rejection")
        assertEquals(listOf(attempted), compose.runOnIdle { sends.toList() })
        assertNull(compose.runOnIdle { current()?.requestId })
        val fresh = projection(grant = secondRequest)
        update(state, fresh.withAccess(LiveChatTextAccess.Denied))
        compose.runOnIdle {
            assertEquals("You don't have permission to send messages to this channel.", current()?.blockedMessage)
            assertNull(current()?.requestId)
        }
        update(state, fresh)
        val beforeDisconnect = compose.runOnIdle {
            val chat = requireNotNull(current())
            assertEquals("Keep on rejection", chat.draft)
            assertEquals(secondRequest, chat.requestId)
            chat
        }

        update(state, fresh.copy(session = null))
        compose.runOnIdle {
            assertNull(current())
            beforeDisconnect.send { error("Disposed Send dismissed the keyboard") }
            beforeDisconnect.editDraft("Disposed edit")
            val stopBeforeDisconnect = requireNotNull(beforeDisconnect.stop)
            stopBeforeDisconnect { error("Disposed Stop dismissed the keyboard") }
            assertEquals(listOf(attempted), sends.toList())
            assertTrue(stops.isEmpty())
        }
        val reconnected = projection(at = scope.copy(epoch = LiveChatEpoch(2)), session = LiveChatSession())
        update(state, reconnected.copy(textDestination = fresh.textDestination))
        compose.runOnIdle {
            val chat = requireNotNull(current())
            assertNull(chat.requestId)
            assertNull(chat.conversation)
        }
        update(state, reconnected)
        compose.runOnIdle {
            val chat = requireNotNull(current())
            assertEquals(firstRequest, chat.requestId)
            assertEquals("", chat.draft)
            beforeDisconnect.send { error("Old Send dismissed the keyboard after reconnect") }
            assertEquals(listOf(attempted), sends.toList())
        }
    }

    @Test
    fun definiteQueuedFailureRestoresDraftWithoutResubmitting() {
        val state = mutableStateOf(projection())
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        var failed: Pair<LiveChatSession, LiveChannelChatEvent.Send>? = null
        show(state, sends, recoverFailedDraft = { issuer, at, request ->
            failed?.takeIf { (failedIssuer, sent) ->
                failedIssuer === issuer && sent.scope == at && sent.requestId == request
            }?.second?.text
        })

        val text = "Keep this if it fails"
        field().performTextInput(text)
        send().performSemanticsAction(SemanticsActions.OnClick)
        val queued = session to LiveChannelChatEvent.Send(scope, firstRequest, text)
        val pending = LiveChatMessage.Outgoing(text, LiveChatSendStatus.Pending)
        update(state, projection(grant = secondRequest, messages = listOf(pending)))
        send().assertIsNotEnabled()

        compose.runOnIdle {
            failed = sends.single()
            state.value = projection(grant = secondRequest, messages = listOf(pending.copy(
                status = LiveChatSendStatus.Failed,
            )))
        }
        field().assertTextContains(text)
        send().assertIsEnabled()
        assertEquals(listOf(queued), compose.runOnIdle { sends.toList() })
    }

    @Test
    fun stopCancelsImmediatelyAndWorksWithoutGrantOrTranscript() {
        val messages = listOf(LiveChatMessage.VerifiedRemote("Private transcript"))
        val state = mutableStateOf(projection(messages = messages))
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<LiveChatSession>()
        show(state, sends, onStop = { stops.add(it) })

        field().performTextInput("Discard on stop")
        transcriptText("Private transcript")
        val lateSend = send().assertIsEnabled().clickAction()
        val stopCurrent = stop().clickAction()
        compose.runOnIdle {
            stopCurrent()
            lateSend()
            stopCurrent()
        }
        assertEquals(listOf(session), compose.runOnIdle { stops.toList() })
        assertTrue(compose.runOnIdle { sends.isEmpty() })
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
        val lastSession = LiveChatSession()
        update(state, projection(at = undisclosed, session = lastSession).copy(conversation = null))
        field().assertDoesNotExist()
        stop().assertIsDisplayed().assertIsEnabled().performClick()

        assertEquals(listOf(session, nextSession, lastSession), compose.runOnIdle { stops.toList() })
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
        sends: MutableList<Pair<LiveChatSession, LiveChannelChatEvent.Send>>,
        queued: Boolean = true,
        currentSession: () -> LiveChatSession? = { state.value.session },
        onStop: (LiveChatSession) -> Unit = {},
        recoverFailedDraft: (LiveChatSession, LiveChatScope, LiveChatRequestId) -> String? = { _, _, _ -> null },
        keyboard: SoftwareKeyboardController? = null,
    ) {
        compose.setContent {
            val projection = state.value
            CompositionLocalProvider(
                LocalSoftwareKeyboardController provides (keyboard ?: LocalSoftwareKeyboardController.current),
            ) {
                InteractiveChannelChat(
                    conversation = projection.conversation,
                    admittedScope = projection.admittedScope,
                    session = projection.session,
                    currentSession = currentSession,
                    currentText = { state.value.textSnapshot() },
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
    }

    private fun showPresentation(
        state: MutableState<Projection>,
        sends: MutableList<Pair<LiveChatSession, LiveChannelChatEvent.Send>>,
        queued: Boolean = true,
        onStop: (LiveChatSession) -> Unit,
    ): () -> InteractiveChatPresentation? {
        var current: InteractiveChatPresentation? = null
        compose.setContent {
            val projection = state.value
            val chat = rememberInteractiveChat(
                conversation = projection.conversation,
                admittedScope = projection.admittedScope,
                session = projection.session,
                currentSession = { state.value.session },
                currentText = { state.value.textSnapshot() },
                textDestination = projection.textDestination,
                onSend = { issuer, event ->
                    sends.add(issuer to event)
                    queued
                },
                onStop = onStop,
                recoverFailedDraft = { _, _, _ -> null },
            )
            SideEffect { current = chat }
        }
        return { current }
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
        fun textSnapshot() = LiveChatTextSnapshot(admittedScope, conversation, textDestination)

        fun withAccess(access: LiveChatTextAccess) = copy(
            textDestination = checkNotNull(textDestination).copy(readAccess = access, sendAccess = access),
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
