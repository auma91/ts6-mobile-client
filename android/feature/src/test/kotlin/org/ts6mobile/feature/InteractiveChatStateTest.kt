package org.ts6mobile.feature

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test

class InteractiveChatStateTest {
    private val target = LiveChatChannel(3)
    private val other = LiveChatChannel(8)
    private val scope = LiveChatScope(LiveChatEpoch(1), target)
    private val request = LiveChatRequestId(7)
    private val session = LiveChatSession()
    private val conversation = LiveChatConversation(scope, "Atrium", "Listener", "Peer", request, session = session)
    private val destination = LiveChatTextDestination(
        session = session,
        selectedChannel = target,
        actualSettledChannel = other,
        readAccess = LiveChatTextAccess.Allowed,
        sendAccess = LiveChatTextAccess.Allowed,
        authorizedScope = scope,
    )

    @Test
    fun revokedSendStatusRequiresItsIssuerAndScopeAndCarriesNoTextAccess() {
        val notice = conversation.copy(revokedSendUncertain = true)
        val nextScope = scope.copy(epoch = LiveChatEpoch(2))
        assertEquals(LiveChatSendStatus.Uncertain, notice.revokedSendStatus(session, scope))
        assertNull(notice.revokedSendStatus(LiveChatSession(), scope))
        assertNull(notice.revokedSendStatus(session, nextScope))
        assertNull(notice.revokedSendStatus(session, null))
        assertNull(conversation.revokedSendStatus(session, scope))
        assertNull(destination.project(scope, notice))
        assertNull(LiveChannelChatState(scope, true, true, notice).admittedChat()?.conversation)
    }

    @Test
    fun readAndSendAccessAreIndependent() {
        val allowed = requireNotNull(destination.project(scope, conversation))
        assertEquals(conversation, allowed.disclosed)
        assertEquals(request, allowed.sendGrant)

        for (access in listOf(LiveChatTextAccess.MembershipRequired, LiveChatTextAccess.Denied, LiveChatTextAccess.Unknown)) {
            val readOnly = requireNotNull(destination.copy(sendAccess = access).project(scope, conversation))
            assertEquals(conversation, readOnly.disclosed)
            assertNull(readOnly.sendGrant)
            assertEquals(request, readOnly.offeredRequest)

            val sendOnly = requireNotNull(destination.copy(readAccess = access).project(scope, conversation))
            assertNull(sendOnly.disclosed)
            assertEquals(request, sendOnly.sendGrant)
        }
        val noGrant = conversation.copy(requestId = null)
        val receiveOnly = requireNotNull(destination.project(scope, noGrant))
        assertEquals(noGrant, receiveOnly.disclosed)
        assertNull(receiveOnly.sendGrant)
    }

    @Test
    fun unsettledPlacementAndMismatchedScopesHideTranscriptAndGrant() {
        val nextScope = scope.copy(epoch = LiveChatEpoch(2))
        assertNull(destination.project(nextScope, conversation))
        assertNull(destination.project(nextScope, conversation.copy(scope = nextScope)))
        assertNull(destination.project(null, conversation))
        assertNull(destination.copy(authorizedScope = null).project(scope, conversation))
        assertNull(destination.copy(selectedChannel = other).project(scope, conversation))
        assertNull(destination.copy(actualSettledChannel = null).project(scope, conversation))
    }

    @Test
    fun replacementSessionRejectsOldAndUnboundConversationsWithReusedIds() {
        val previous = conversation.copy(messages = listOf(LiveChatMessage.VerifiedRemote("Previous session")))
        assertSame(session, previous.session)
        val unbound = LiveChatConversation(scope, "Atrium", "Listener", "Peer", request, previous.messages)
        val replacementSession = LiveChatSession()
        val replacement = destination.copy(session = replacementSession)

        assertNull(replacement.project(scope, previous))
        assertNull(replacement.project(scope, unbound))

        val fresh = LiveChatConversation(
            scope, "Atrium", "Listener", "Peer", request,
            messages = listOf(LiveChatMessage.VerifiedRemote("Replacement session")),
            session = replacementSession,
        )
        val allowed = requireNotNull(replacement.project(scope, fresh))
        assertSame(fresh, allowed.disclosed)
        assertEquals(request, allowed.offeredRequest)
        assertEquals(request, allowed.sendGrant)
    }

    @Test
    fun membershipRequiredPreservesDraftForTheAuthorizedSelectedChannel() {
        val drafts = InteractiveChatDrafts(session)
        val selectedDraft = "  Draft for the selected channel  "
        val settledDraft = "Draft for the settled channel"
        drafts[session, target] = selectedDraft
        drafts[session, other] = settledDraft

        val blocked = destination.copy(sendAccess = LiveChatTextAccess.MembershipRequired)
        val readOnly = requireNotNull(blocked.project(scope, conversation))
        assertEquals(scope, readOnly.disclosed?.scope)
        assertNull(readOnly.sendGrant)

        val settledScope = scope.copy(channel = other)
        val settledConversation = conversation.copy(scope = settledScope, requestId = LiveChatRequestId(8))
        val allowedElsewhere = destination.copy(authorizedScope = settledScope)
        assertNull(allowedElsewhere.project(settledScope, settledConversation))

        val restored = requireNotNull(destination.project(scope, conversation))
        val restoredScope = requireNotNull(restored.disclosed).scope
        val grant = requireNotNull(restored.sendGrant)
        assertEquals(scope, restoredScope)
        assertEquals(request, grant)
        drafts.submit(session, restoredScope, grant) { submitted ->
            assertEquals(selectedDraft, submitted)
            true
        }
        assertEquals("", drafts[session, target])

        drafts.recoverFailed(session, settledScope) { _, _ -> error("Recovery must stay in the selected channel") }
        drafts.recoverFailed(session, restoredScope) { failedScope, failedRequest ->
            assertEquals(scope, failedScope)
            assertEquals(request, failedRequest)
            selectedDraft
        }
        assertEquals(selectedDraft, drafts[session, target])
        assertEquals(settledDraft, drafts[session, other])
    }

    @Test
    fun replacementSessionCannotReadEditOrSubmitAnEditingDraft() {
        val drafts = InteractiveChatDrafts(session)
        val replacement = LiveChatSession()
        val text = "  Original session draft  "
        drafts[session, target] = text

        assertEquals("", drafts[replacement, target])
        drafts.submit(replacement, scope, request) { error("Replacement must not dispatch the original draft") }
        drafts[replacement, target] = "Replacement draft"
        assertEquals(text, drafts[session, target])
        drafts[replacement, target] = ""
        assertEquals(text, drafts[session, target])

        drafts.submit(session, scope, request) { submitted ->
            assertEquals(text, submitted)
            true
        }
        assertEquals("", drafts[session, target])
    }

    @Test
    fun replacementSessionCannotConsumeQueuedRecoveryWithReusedIds() {
        val drafts = InteractiveChatDrafts(session)
        val replacement = LiveChatSession()
        val text = "Original queued draft"
        drafts[session, target] = text
        drafts.submit(session, scope, request) { true }

        drafts.recoverFailed(replacement, scope) { _, _ -> error("Replacement must not see queued recovery") }
        drafts[replacement, target] = ""
        assertEquals("", drafts[session, target])

        drafts.recoverFailed(session, scope) { failedScope, failedRequest ->
            assertEquals(scope, failedScope)
            assertEquals(request, failedRequest)
            text
        }
        assertEquals(text, drafts[session, target])
        assertEquals("", drafts[replacement, target])
    }

    @Test
    fun rejectedSendKeepsTheDraftAndQueueingHidesIt() {
        val drafts = InteractiveChatDrafts(session)
        drafts[session, target] = "First room"
        assertEquals("", drafts[session, other])
        drafts[session, other] = "Second room"

        drafts.submit(session, scope, request) { false }
        drafts.recoverFailed(session, scope) { _, _ -> error("A rejected send never queued") }
        assertEquals("First room", drafts[session, target])
        assertEquals("Second room", drafts[session, other])
        drafts.submit(session, scope, request) { true }
        assertEquals("", drafts[session, target])
        assertEquals("Second room", drafts[session, other])
    }

    @Test
    fun definiteFailureRestoresExactTextOnlyForTheQueuedScopeAndRequest() {
        val drafts = InteractiveChatDrafts(session)
        val text = "  First room  "
        drafts[session, target] = text
        drafts[session, other] = "Second room"
        drafts.submit(session, scope, request) { submitted ->
            assertEquals(text, submitted)
            true
        }

        drafts.recoverFailed(session, scope.copy(channel = other)) { _, _ -> error("Wrong target") }
        drafts.recoverFailed(session, scope.copy(epoch = LiveChatEpoch(2))) { _, _ -> error("Wrong admission") }
        drafts.recoverFailed(session, scope) { _, _ -> null }
        val differentRequest = LiveChatRequestId(8)
        drafts.recoverFailed(session, scope) { _, requested -> text.takeIf { requested == differentRequest } }
        assertEquals("", drafts[session, target])
        drafts.recoverFailed(session, scope) { at, requested -> text.takeIf { at == scope && requested == request } }
        assertEquals(text, drafts[session, target])
        assertEquals("Second room", drafts[session, other])
        drafts.recoverFailed(session, scope) { _, _ -> error("This failure was already recovered") }
    }

    @Test
    fun failureCannotOverwriteNewerEditsEvenWhenTheNewDraftWasErased() {
        val drafts = InteractiveChatDrafts(session)
        drafts[session, target] = "Original"
        drafts.submit(session, scope, request) { true }

        drafts[session, target] = "Newer draft"
        drafts.recoverFailed(session, scope) { _, _ -> error("The newer draft replaced this recovery candidate") }
        assertEquals("Newer draft", drafts[session, target])

        drafts[session, target] = ""
        drafts.recoverFailed(session, scope) { _, _ -> error("Deleting the newer draft cannot revive a queued send") }
        assertEquals("", drafts[session, target])
    }

    @Test
    fun clearingSessionMemoryDropsDraftsAndQueuedRecovery() {
        val drafts = InteractiveChatDrafts(session)
        drafts[session, target] = "First room"
        drafts.submit(session, scope, request) { true }
        drafts[session, other] = "Second room"
        drafts.clear()
        drafts.recoverFailed(session, scope) { _, _ -> error("Session memory was cleared") }
        assertEquals("", drafts[session, target])
        assertEquals("", drafts[session, other])
    }
}
