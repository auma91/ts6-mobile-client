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
        val drafts = InteractiveChatDrafts()
        val selectedDraft = "  Draft for the selected channel  "
        val settledDraft = "Draft for the settled channel"
        drafts[target] = selectedDraft
        drafts[other] = settledDraft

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
        drafts.submit(restoredScope, grant) { submitted ->
            assertEquals(selectedDraft, submitted)
            true
        }
        assertEquals("", drafts[target])

        drafts.recoverFailed(settledScope) { _, _ -> error("Recovery must stay in the selected channel") }
        drafts.recoverFailed(restoredScope) { failedScope, failedRequest ->
            assertEquals(scope, failedScope)
            assertEquals(request, failedRequest)
            selectedDraft
        }
        assertEquals(selectedDraft, drafts[target])
        assertEquals(settledDraft, drafts[other])
    }

    @Test
    fun rejectedSendKeepsTheDraftAndQueueingHidesIt() {
        val drafts = InteractiveChatDrafts()
        drafts[target] = "First room"
        assertEquals("", drafts[other])
        drafts[other] = "Second room"

        drafts.submit(scope, request) { false }
        drafts.recoverFailed(scope) { _, _ -> error("A rejected send never queued") }
        assertEquals("First room", drafts[target])
        assertEquals("Second room", drafts[other])
        drafts.submit(scope, request) { true }
        assertEquals("", drafts[target])
        assertEquals("Second room", drafts[other])
    }

    @Test
    fun definiteFailureRestoresExactTextOnlyForTheQueuedScopeAndRequest() {
        val drafts = InteractiveChatDrafts()
        val text = "  First room  "
        drafts[target] = text
        drafts[other] = "Second room"
        drafts.submit(scope, request) { submitted ->
            assertEquals(text, submitted)
            true
        }

        drafts.recoverFailed(scope.copy(channel = other)) { _, _ -> error("Wrong target") }
        drafts.recoverFailed(scope.copy(epoch = LiveChatEpoch(2))) { _, _ -> error("Wrong admission") }
        drafts.recoverFailed(scope) { _, _ -> null }
        val differentRequest = LiveChatRequestId(8)
        drafts.recoverFailed(scope) { _, requested -> text.takeIf { requested == differentRequest } }
        assertEquals("", drafts[target])
        drafts.recoverFailed(scope) { at, requested -> text.takeIf { at == scope && requested == request } }
        assertEquals(text, drafts[target])
        assertEquals("Second room", drafts[other])
        drafts.recoverFailed(scope) { _, _ -> error("This failure was already recovered") }
    }

    @Test
    fun failureCannotOverwriteNewerEditsEvenWhenTheNewDraftWasErased() {
        val drafts = InteractiveChatDrafts()
        drafts[target] = "Original"
        drafts.submit(scope, request) { true }

        drafts[target] = "Newer draft"
        drafts.recoverFailed(scope) { _, _ -> error("The newer draft replaced this recovery candidate") }
        assertEquals("Newer draft", drafts[target])

        drafts[target] = ""
        drafts.recoverFailed(scope) { _, _ -> error("Deleting the newer draft cannot revive a queued send") }
        assertEquals("", drafts[target])
    }

    @Test
    fun clearingSessionMemoryDropsDraftsAndQueuedRecovery() {
        val drafts = InteractiveChatDrafts()
        drafts[target] = "First room"
        drafts.submit(scope, request) { true }
        drafts[other] = "Second room"
        drafts.clear()
        drafts.recoverFailed(scope) { _, _ -> error("Session memory was cleared") }
        assertEquals("", drafts[target])
        assertEquals("", drafts[other])
    }
}
