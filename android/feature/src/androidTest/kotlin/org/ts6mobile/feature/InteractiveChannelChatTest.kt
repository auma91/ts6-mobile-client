package org.ts6mobile.feature

import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.referentialEqualityPolicy
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.SoftwareKeyboardController
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class InteractiveChannelChatTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun revokedSendStatusSurvivesLostReadOnlyForItsIssuerAndScope() {
        val original = projection(messages = listOf(LiveChatMessage.VerifiedRemote("Previous transcript")))
        val notice = LiveChatConversation(scope, "", "", "", session = session, revokedSendUncertain = true)
        val staleEnvelope = checkNotNull(original.conversation).copy(revokedSendUncertain = true)
        val state = mutableStateOf(original)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        show(state, sends)

        compose.onNodeWithText("Previous transcript").assertIsDisplayed()
        val lostRead = original.withAccess(LiveChatTextAccess.Denied).copy(conversation = notice)
        val cachedAccess = original.copy(conversation = staleEnvelope)
        for (render in listOf(lostRead, lostRead.copy(textDestination = null), cachedAccess)) {
            update(state, render)
            compose.onNodeWithText("Send outcome uncertain").assertIsDisplayed()
            compose.onNodeWithText("Previous transcript").assertDoesNotExist()
            compose.onNodeWithText("Atrium").assertDoesNotExist()
            compose.onNodeWithText("Channel members").assertDoesNotExist()
            compose.onNodeWithText("Listener (you)").assertDoesNotExist()
            compose.onNodeWithText("Peer").assertDoesNotExist()
            field().assertDoesNotExist()
            send().assertDoesNotExist()
            stop().assertIsEnabled()
        }

        update(state, lostRead.copy(admittedScope = scope.copy(epoch = LiveChatEpoch(2))))
        compose.onNodeWithText("Send outcome uncertain").assertDoesNotExist()
        val replacement = projection(session = LiveChatSession())
        update(state, replacement.copy(conversation = notice))
        compose.onNodeWithText("Send outcome uncertain").assertDoesNotExist()
        field().assertDoesNotExist()
        assertTrue(compose.runOnIdle { sends.isEmpty() })
        update(state, replacement)
        field().performTextInput("Replacement draft")
        send().performClick()
        val sent = LiveChannelChatEvent.Send(scope, firstRequest, "Replacement draft")
        assertEquals(listOf(replacement.session to sent), compose.runOnIdle { sends.toList() })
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
    fun reentrantFirstOwnerLookupCannotDispatchStopTwice() {
        val state = mutableStateOf(projection())
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<LiveChatSession>()
        var duringLookup: () -> Unit = {}
        show(
            state, sends,
            onStop = { issuer ->
                stops.add(issuer)
                stops.size == 2
            },
            beforeStopOwnerLookup = { duringLookup() },
        )

        field().performTextInput("Keep this draft")
        val firstStop = stop().assertIsEnabled().clickAction()
        compose.runOnIdle {
            duringLookup = {
                duringLookup = {}
                firstStop()
            }
            firstStop()
            assertEquals(listOf(session), stops)
        }
        field().assertTextContains("Keep this draft")

        val freshStop = stop().assertIsEnabled().clickAction()
        compose.runOnIdle {
            freshStop()
            freshStop()
            assertEquals(listOf(session, session), stops)
            assertTrue(sends.isEmpty())
        }
        field().assertDoesNotExist()
    }

    @Test
    fun sameIssuerReplacementDuringKeyboardDismissalCanStillStop() =
        checkSameIssuerReplacement(replaceDuringDispatch = false)

    @Test
    fun rejectedStopAtDispatchPreservesDraftAndGrantFenceForReplacement() =
        checkSameIssuerReplacement(replaceDuringDispatch = true)

    private fun checkSameIssuerReplacement(replaceDuringDispatch: Boolean) {
        val currentScope = scope.copy(epoch = LiveChatEpoch(2))
        val initial = projection(at = currentScope)
        val replacement = initial.withAccess(LiveChatTextAccess.Denied)
            .copy(admittedScope = null, conversation = null, stopOwner = Any())
        val state = mutableStateOf(initial)
        val sends = mutableListOf<Pair<LiveChatSession, LiveChannelChatEvent.Send>>()
        val stops = mutableListOf<Pair<LiveChatSession, Any>>()
        var onHide: () -> Unit = {}
        var rejectDispatch = false
        lateinit var staleStop: () -> Boolean
        show(
            state, sends,
            onStop = {
                if (rejectDispatch) {
                    rejectDispatch = false
                    staleStop()
                    state.value = replacement
                    false
                } else {
                    stops.add(it to state.value.stopOwner)
                }
            },
            keyboard = object : SoftwareKeyboardController {
                override fun show() = Unit
                override fun hide() = onHide()
            },
        )

        field().performTextInput("Keep this draft")
        staleStop = stop().assertIsEnabled().clickAction()
        compose.runOnIdle {
            rejectDispatch = replaceDuringDispatch
            if (!replaceDuringDispatch) onHide = {
                onHide = { error("Reentrant or stale Stop dismissed the keyboard") }
                staleStop()
                state.value = replacement
            }
            staleStop()
            staleStop()
            assertTrue(stops.isEmpty())
            onHide = {}
        }
        field().assertDoesNotExist()

        update(state, projection().copy(stopOwner = replacement.stopOwner))
        field().assertDoesNotExist()
        val olderGrant = LiveChatRequestId(firstRequest.value - 1)
        update(state, projection(at = currentScope, grant = olderGrant).copy(stopOwner = replacement.stopOwner))
        field().assertDoesNotExist()
        update(state, initial.copy(stopOwner = replacement.stopOwner))
        field().assertTextContains("Keep this draft")

        update(state, replacement)
        field().assertDoesNotExist()
        val freshStop = stop().assertIsDisplayed().assertIsEnabled().clickAction()
        compose.runOnIdle {
            freshStop()
            freshStop()
        }
        assertEquals(listOf(session to replacement.stopOwner), compose.runOnIdle { stops.toList() })
        assertTrue(compose.runOnIdle { sends.isEmpty() })
    }

    private fun show(
        state: MutableState<Projection>,
        sends: MutableList<Pair<LiveChatSession, LiveChannelChatEvent.Send>>,
        queued: Boolean = true,
        onStop: (LiveChatSession) -> Boolean = { true },
        recoverFailedDraft: (LiveChatSession, LiveChatScope, LiveChatRequestId) -> String? = { _, _, _ -> null },
        keyboard: SoftwareKeyboardController? = null,
        beforeStopOwnerLookup: () -> Unit = {},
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
                    currentSession = { state.value.session },
                    currentText = {
                        val current = state.value
                        LiveChatTextSnapshot(current.admittedScope, current.conversation, current.textDestination)
                    },
                    textDestination = projection.textDestination,
                    activeCall = projection.activeCall,
                    onSend = { issuer, event ->
                        sends.add(issuer to event)
                        queued
                    },
                    isStopOwnerCurrent = {
                        beforeStopOwnerLookup()
                        state.value.stopOwner === projection.stopOwner
                    },
                    onStop = onStop,
                    recoverFailedDraft = recoverFailedDraft,
                )
            }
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
        val stopOwner: Any = Any(),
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
