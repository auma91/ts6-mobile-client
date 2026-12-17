package org.ts6mobile.feature

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class LiveChatContractTest {
    @Test
    fun noAdmissionProducesNoChatOrStopScope() {
        assertNull(ready.copy(admittedScope = null).admittedChat())
    }

    @Test
    fun revokingMuteOrOptInPreservesStopScopeAndHidesChat() {
        for (state in listOf(ready.copy(confirmedMuted = false), ready.copy(isolatedPairEnabled = false))) {
            val admitted = requireNotNull(state.admittedChat())
            assertEquals(scope, admitted.scope)
            assertNull(admitted.conversation)
            assertNull(admitted.availableRequestId(submittedEpoch = null))
        }
    }

    @Test
    fun aStaleConversationCannotDiscloseOrGrantSendInTheCurrentScope() {
        for (current in listOf(scope.copy(epoch = LiveChatEpoch(2)), scope.copy(channel = LiveChatChannel(9)))) {
            val admitted = requireNotNull(ready.copy(admittedScope = current).admittedChat())
            assertEquals(current, admitted.scope)
            assertNull(admitted.conversation)
            assertNull(admitted.availableRequestId(submittedEpoch = null))
        }
    }

    @Test
    fun replacingTheGrantCannotReopenAnAlreadySubmittedEpoch() {
        val admitted = requireNotNull(ready.admittedChat())
        assertEquals(chat, admitted.conversation)
        assertEquals(request, admitted.availableRequestId(submittedEpoch = null))
        val replacement = LiveChatRequestId(8)
        val regranted = requireNotNull(ready.copy(conversation = chat.copy(requestId = replacement)).admittedChat())
        assertEquals(replacement, regranted.availableRequestId(submittedEpoch = null))
        assertNull(regranted.availableRequestId(submittedEpoch = scope.epoch))

        val next = scope.copy(epoch = LiveChatEpoch(2))
        val fresh = requireNotNull(ready.copy(admittedScope = next, conversation = chat.copy(scope = next)).admittedChat())
        assertEquals(request, fresh.availableRequestId(submittedEpoch = scope.epoch))
    }

    @Test
    fun aMissingGrantOrAnOutgoingMessageKeepsTheComposerClosed() {
        val outgoing = LiveChatMessage.Outgoing("Synthetic text", LiveChatSendStatus.Uncertain)
        for (snapshot in listOf(chat.copy(requestId = null), chat.copy(messages = listOf(outgoing)))) {
            val admitted = requireNotNull(ready.copy(conversation = snapshot).admittedChat())
            assertNull(admitted.availableRequestId(submittedEpoch = null))
        }
    }

    private val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(3))
    private val request = LiveChatRequestId(7)
    private val chat = LiveChatConversation(scope, "Atrium", "Listener", "Peer", request)
    private val ready = LiveChannelChatState(scope, confirmedMuted = true, isolatedPairEnabled = true, conversation = chat)
}
