package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.feature.LiveChannelChatEvent.Send
import org.ts6mobile.feature.LiveChannelChatEvent.Stop
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatMessage.Outgoing
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatSendStatus
import org.ts6mobile.feature.LiveChatSendStatus.AcceptedLocally
import org.ts6mobile.feature.LiveChatSendStatus.Failed
import org.ts6mobile.feature.LiveChatSendStatus.Pending
import org.ts6mobile.feature.LiveChatSendStatus.Uncertain

class InteractiveChannelChatTest {
    private val worker = Queue()
    private val ui = Queue()
    private val conversations = mutableListOf<LiveChatConversation?>()
    private var observe: (LiveChatConversation?) -> Unit = {}
    private val port = TestPort()
    private val chat = requireNotNull(admit(port))

    @Test
    fun noGrantWithoutConfirmedMuteAndAnAuthorizedInteractiveOwner() {
        assertNull(admit(port, muted = false))
        assertNull(admit(null))
        val wrongChannel = chat.scope.copy(channel = LiveChatChannel(6))
        assertFalse(chat.onEvent(send().copy(scope = wrongChannel)))
        assertFalse(chat.onEvent(send().copy(requestId = LiveChatRequestId(2))))
        assertFalse(chat.poll(wrongChannel))
        assertTrue(worker.isEmpty())
        assertTrue(conversations.isEmpty())
    }

    @Test
    fun pollsRepeatedlyBeforeSendingAndKeepsTheFirstExplicitSendPendingUntilCompletion() {
        assertTrue(chat.poll(chat.scope))
        assertFalse(chat.poll(chat.scope))
        drain()
        assertTrue(conversations.isEmpty()) // Empty read.
        poll("remote one")
        poll("remote two")
        assertEquals(listOf(VerifiedRemote("remote one"), VerifiedRemote("remote two")), messages())
        port.incoming.addLast("independent third message")
        assertTrue(chat.poll(chat.scope))
        val event = send()
        assertTrue(chat.onEvent(event))
        assertFalse(chat.onEvent(event))
        val pending = requireNotNull(chat.conversation)
        assertNull(pending.requestId)
        assertTrue(port.sent.isEmpty())
        assertEquals(3, port.takes)
        repeat(2) { worker.runNext() }
        assertEquals(4, port.takes)
        assertEquals(listOf(event.text), port.sent)
        assertEquals(Outgoing(event.text, Pending), messages().last())
        repeat(2) { ui.runNext() }
        assertEquals(Outgoing(event.text, AcceptedLocally), messages()[2])
        assertEquals(VerifiedRemote("independent third message"), messages()[3])
        assertEquals(Outgoing(event.text, Pending), pending.messages.last())
    }

    @Test
    fun preservesRefusalAndUncertaintyAndOnlySendsAgainForAFreshGrant() {
        val outcomes = listOf<Pair<LiveChatSendStatus, () -> Boolean>>(
            Failed to { false },
            Uncertain to { error("synthetic send failure") },
            AcceptedLocally to { true },
        )
        val events = outcomes.map { (status, result) ->
            port.sendResult = result
            send().also { event ->
                assertTrue(chat.onEvent(event))
                drain()
                assertEquals(Outgoing(event.text, status), messages().last())
            }
        }
        for (event in events) assertFalse(chat.onEvent(event))
        assertTrue(worker.isEmpty())
        assertEquals(events.map { it.text }, port.sent) // Same text is valid under distinct grants.
    }

    @Test
    fun boundsHistoryWithoutForgettingConsumedRequests() {
        val first = send(text = "evicted")
        assertTrue(chat.onEvent(first))
        drain()
        repeat(70) { poll("remote $it") }
        assertEquals((6..69).map { VerifiedRemote("remote $it") }, messages())
        assertFalse(chat.onEvent(first))
        assertTrue(chat.onEvent(send(text = "fresh")))
        drain()
        assertEquals(64, messages().size)
        assertEquals(Outgoing("fresh", AcceptedLocally), messages().last())
        assertEquals(listOf("evicted", "fresh"), port.sent)
    }

    @Test
    fun enforcesStrictUtf8AndByteLimitsInBothDirections() {
        val boundary = "\uD83D\uDE00".repeat(1024)
        for (invalid in listOf("", "a\u0000b", "\uD800", "\uDC00", boundary + "x", "x".repeat(4097))) {
            assertFalse(chat.onEvent(send(text = invalid)))
            poll(invalid)
            assertTrue(messages().isEmpty())
        }
        assertFalse(chat.onEvent(send(text = " ")))
        assertTrue(chat.onEvent(send(text = boundary)))
        drain()
        poll(boundary)
        assertEquals(listOf(boundary), port.sent)
        assertEquals(listOf(Outgoing(boundary, AcceptedLocally), VerifiedRemote(boundary)), messages())
    }

    @Test
    fun scopeReplacementAndDisconnectAlsoRetireStop() {
        assertInvalidation(false) { assertTrue(it.onEvent(Stop(it.scope))) }
        assertInvalidation(false) { it.updateScope(null, confirmedMuted = false, rosterChanged = false) }
        assertInvalidation(false) { it.updateScope(null, confirmedMuted = true, rosterChanged = false) }
        assertInvalidation(false) {
            it.updateScope(it.scope, confirmedMuted = false, rosterChanged = false)
            it.updateScope(it.scope, confirmedMuted = true, rosterChanged = true)
        }
        assertInvalidation(false) {
            it.updateScope(it.scope.copy(channel = LiveChatChannel(6)), confirmedMuted = true, rosterChanged = false)
        }
    }

    @Test
    fun muteAndAuthorizationLossPreserveOnlyTheCurrentStop() {
        assertInvalidation(true) { it.updateScope(it.scope, confirmedMuted = false, rosterChanged = false) }
        assertInvalidation(true) {
            it.updateScope(it.scope, confirmedMuted = true, rosterChanged = false, chatAuthorized = false)
        }
    }

    @Test
    fun sameChannelReplacementRejectsOldEventsAndFencesPostedAndInFlightResults() {
        val oldComposer = send()
        port.incoming.addLast("old queued result")
        assertTrue(chat.poll(chat.scope))
        worker.runNext() // The old read is now waiting on UI delivery.
        port.sendResult = {
            chat.updateScope(chat.scope, confirmedMuted = true, rosterChanged = true)
            true
        }
        assertTrue(chat.onEvent(oldComposer))
        worker.runNext() // Retire the admission while the old send is in flight.
        val replacementPort = TestPort()
        val replacement = requireNotNull(admit(replacementPort))
        assertEquals(chat.scope.channel, replacement.scope.channel)
        assertNotEquals(chat.scope.epoch, replacement.scope.epoch)
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertFalse(replacement.onEvent(oldComposer))
        assertFalse(replacement.onEvent(Stop(oldComposer.scope)))
        assertFalse(replacement.poll(oldComposer.scope))
        val count = conversations.size
        ui.runNext()
        assertTrue(ui.isEmpty())
        assertEquals(count, conversations.size)
        assertTrue(replacement.onEvent(send(replacement, "replacement")))
        drain()
        assertEquals(listOf("replacement"), replacementPort.sent)
        assertEquals(listOf(Outgoing("replacement", AcceptedLocally)), messages(replacement))
    }

    @Test
    fun readFailureFencesQueuedSendsAndPreservesStopBeforeAndAfterUiDelivery() {
        for (stopBeforeDelivery in listOf(false, true)) {
            val owner = TestPort().also { it.readFails = true }
            val active = requireNotNull(admit(owner))
            assertTrue(active.poll(active.scope))
            assertTrue(active.onEvent(send(active)))
            repeat(2) { worker.runNext() }
            assertNull(active.conversation)
            assertTrue(owner.sent.isEmpty())
            val count = conversations.size
            val stop = Stop(active.scope)
            if (stopBeforeDelivery) assertTrue(active.onEvent(stop))
            ui.runNext()
            assertEquals(count + 1, conversations.size)
            assertNull(conversations.last())
            assertFalse(active.poll(active.scope))
            assertEquals(!stopBeforeDelivery, active.onEvent(stop))
            assertFalse(active.onEvent(stop))
        }
    }

    @Test
    fun handlesExecutorRejectionWithoutReplayingOrLeavingAnOpenGrantOnDeadUi() {
        worker.reject = true
        val rejected = send()
        assertTrue(chat.onEvent(rejected)) // The failed dispatch still consumed the send grant.
        assertEquals(Outgoing(rejected.text, Failed), messages().last())
        assertFalse(chat.onEvent(rejected))
        worker.reject = false
        val fresh = send(text = "fresh")
        assertTrue(chat.onEvent(fresh))
        worker.runNext()
        ui.reject = true
        worker.runNext()
        assertEquals(listOf(fresh.text), port.sent)
        assertNull(chat.conversation)
        assertFalse(chat.onEvent(fresh))
        val count = conversations.size
        ui.runNext()
        assertEquals(count, conversations.size)
    }

    @Test
    fun throwingObserverCannotStrandPendingOrPreventStop() {
        observe = { error("synthetic observer failure") }
        val event = send()
        assertTrue(chat.onEvent(event))
        assertEquals(Outgoing(event.text, Pending), messages().last())
        drain()
        assertEquals(Outgoing(event.text, AcceptedLocally), messages().last())
        assertFalse(chat.onEvent(event))
        assertEquals(listOf(event.text), port.sent)
        assertTrue(chat.onEvent(Stop(chat.scope)))
        assertFalse(chat.onEvent(Stop(chat.scope)))
    }

    @Test
    fun reentrantStopFromThrowingObserverCancelsThePendingSend() {
        val stop = Stop(chat.scope)
        observe = { projection ->
            assertEquals(projection != null, chat.onEvent(stop))
            error("synthetic observer failure")
        }
        assertTrue(chat.onEvent(send()))
        assertNull(chat.conversation)
        assertTrue(worker.isEmpty())
        assertTrue(port.sent.isEmpty())
        assertFalse(chat.onEvent(stop))
    }

    private fun assertInvalidation(canStop: Boolean, invalidate: (InteractiveChannelChat) -> Unit) {
        val ownedPort = TestPort()
        val active = requireNotNull(admit(ownedPort))
        val event = send(active)
        assertTrue(active.onEvent(event))
        assertTrue(active.poll(active.scope))
        invalidate(active)
        active.updateScope(active.scope, confirmedMuted = true, rosterChanged = false)
        assertNull(active.conversation)
        assertNull(conversations.last())
        repeat(2) { worker.runNext() }
        assertTrue(ui.isEmpty())
        assertFalse(active.onEvent(event))
        assertFalse(active.poll(active.scope))
        assertTrue(ownedPort.sent.isEmpty())
        assertEquals(0, ownedPort.takes)
        assertEquals(canStop, active.onEvent(Stop(active.scope)))
        assertFalse(active.onEvent(Stop(active.scope)))
    }

    private fun admit(owner: TestPort?, muted: Boolean = true) =
        InteractiveChannelChat.admit(owner, muted, worker, ui) {
            conversations.add(it)
            observe(it)
        }
    private fun send(active: InteractiveChannelChat = chat, text: String = "explicit send") =
        Send(active.scope, requireNotNull(active.conversation?.requestId), text)
    private fun messages(active: InteractiveChannelChat = chat) = requireNotNull(active.conversation).messages

    private fun poll(text: String) {
        port.incoming.addLast(text)
        assertTrue(chat.poll(chat.scope))
        drain()
    }

    private fun drain() {
        worker.runNext()
        ui.runNext()
    }

    private class Queue : Executor {
        private val tasks = ArrayDeque<Runnable>()
        var reject = false
        override fun execute(command: Runnable) {
            tasks.addLast(command)
            if (reject) throw RejectedExecutionException()
        }

        fun runNext() = tasks.removeFirst().run()
        fun isEmpty() = tasks.isEmpty()
    }

    private class TestPort : InteractiveChannelChat.VerifiedInteractiveOwner {
        override val channel = LiveChatChannel(5)
        override val channelName = "Atrium"
        override val localName = "Listener"
        override val remoteName = "Peer"
        val incoming = ArrayDeque<String>()
        val sent = mutableListOf<String>()
        var sendResult: () -> Boolean = { true }
        var readFails = false
        var takes = 0

        override fun sendChannel(text: String): Boolean {
            sent.add(text)
            return sendResult()
        }

        override fun takeChannel(): String? {
            takes++
            check(!readFails) { "synthetic read failure" }
            return incoming.pollFirst()
        }
    }
}
