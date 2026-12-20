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
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatRequestId

class InteractiveChannelChatTest {
    private val worker = Queue()
    private val ui = Queue()
    private val conversations = mutableListOf<LiveChatConversation?>()
    private var observe: (LiveChatConversation?) -> Unit = {}
    private val port = TestPort()
    private val chat = requireNotNull(admit(port))

    @Test
    fun admissionRequiresVerifiedOwnerAndMuteAndRefusesEverySend() {
        assertNull(admit(port, muted = false))
        assertNull(admit(null))
        assertEquals(LiveChatConversation(chat.scope, "Atrium", "Listener", "Peer"), chat.conversation)
        val wrongChannel = chat.scope.copy(channel = LiveChatChannel(6))
        assertFalse(chat.onEvent(Stop(wrongChannel)))
        assertFalse(chat.poll(wrongChannel))
        assertFalse(chat.onEvent(send().copy(scope = wrongChannel)))
        for (id in listOf(1L, 2L, Long.MAX_VALUE)) {
            assertFalse(chat.onEvent(send().copy(requestId = LiveChatRequestId(id))))
        }
        assertTrue(worker.isEmpty())
        assertTrue(conversations.isEmpty())
        assertTrue(chat.onEvent(Stop(chat.scope)))
    }
    @Test
    fun pollsIndependentlyAndWaitsForDeliveryBeforePollingAgain() {
        assertTrue(chat.poll(chat.scope))
        assertFalse(chat.poll(chat.scope))
        worker.runNext()
        assertFalse(chat.poll(chat.scope))
        ui.runNext()
        assertTrue(conversations.isEmpty())
        poll("remote one")
        poll("remote two")
        assertEquals(listOf(VerifiedRemote("remote one"), VerifiedRemote("remote two")), messages())
        assertEquals(3, port.takes)
        assertTrue(conversations.all { it != null && it.requestId == null })
        assertFalse(chat.onEvent(send()))
        assertTrue(worker.isEmpty())
    }

    @Test
    fun keepsTheLatest64MessagesAndPublishesImmutableSnapshots() {
        poll("remote 0")
        val first = requireNotNull(chat.conversation)
        for (index in 1..69) poll("remote $index")
        assertEquals((6..69).map { VerifiedRemote("remote $it") }, messages())
        assertEquals(listOf(VerifiedRemote("remote 0")), first.messages)
        val mutation = runCatching { (first.messages as MutableList<LiveChatMessage>).clear() }
        assertTrue(mutation.exceptionOrNull() is UnsupportedOperationException)
    }
    @Test
    fun enforcesStrictUtf8AndByteLimitsOnReceive() {
        val boundary = "\uD83D\uDE00".repeat(1024)
        for (invalid in listOf("", "a\u0000b", "\uD800", "\uDC00", boundary + "x", "x".repeat(4097))) {
            poll(invalid)
            assertTrue(messages().isEmpty())
            assertTrue(conversations.isEmpty())
        }
        poll(boundary)
        assertEquals(listOf(VerifiedRemote(boundary)), messages())
    }

    @Test
    fun rosterChangeEvenWhileMutedRevokesReadsAndPreservesOneStop() {
        assertInvalidation(canStop = true, invalidate = ::changeRoster)
        assertInvalidation(canStop = true) {
            it.updateScope(it.scope, confirmedMuted = false, rosterChanged = false)
            changeRoster(it)
        }
    }
    @Test
    fun muteAndAuthorizationLossRevokeReadsAndPreserveOneStop() {
        assertInvalidation(canStop = true) {
            it.updateScope(it.scope, confirmedMuted = false, rosterChanged = false)
        }
        assertInvalidation(canStop = true) {
            it.updateScope(it.scope, confirmedMuted = true, rosterChanged = false, chatAuthorized = false)
        }
    }

    @Test
    fun disconnectReplacementCloseAndConsumedStopRetireReadsAndStop() {
        val retirements = listOf<(InteractiveChannelChat) -> Unit>(
            { it.updateScope(null, confirmedMuted = true, rosterChanged = false) },
            { it.updateScope(it.scope.copy(channel = LiveChatChannel(6)), confirmedMuted = true, rosterChanged = false) },
            { it.close() },
            { assertTrue(it.onEvent(Stop(it.scope))) },
        )
        for (retire in retirements) {
            assertInvalidation(canStop = false, invalidate = retire)
            assertInvalidation(canStop = false) {
                changeRoster(it)
                retire(it)
            }
        }
    }
    @Test
    fun sameChannelReplacementRejectsOldEventsAndFencesThePostedRead() {
        port.incoming.addLast("old posted message")
        assertTrue(chat.poll(chat.scope))
        worker.runNext()
        val replacement = requireNotNull(admit(TestPort()))
        assertEquals(chat.scope.channel, replacement.scope.channel)
        assertNotEquals(chat.scope.epoch, replacement.scope.epoch)
        chat.updateScope(replacement.scope, confirmedMuted = true, rosterChanged = false)
        ui.runNext()
        assertNull(chat.conversation)
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertFalse(replacement.onEvent(send()))
        assertFalse(replacement.onEvent(Stop(chat.scope)))
        assertFalse(replacement.poll(chat.scope))
        assertTrue(replacement.onEvent(Stop(replacement.scope)))
    }

    @Test
    fun readFailureRevokesImmediatelyAndAllowsOneStopBeforeOrAfterUiDelivery() {
        for (stopBeforeDelivery in listOf(false, true)) {
            val active = requireNotNull(admit(TestPort().also { it.readFails = true }))
            val count = conversations.size
            assertTrue(active.poll(active.scope))
            worker.runNext()
            assertNull(active.conversation)
            assertEquals(count, conversations.size)
            active.updateScope(active.scope, confirmedMuted = true, rosterChanged = false)
            assertFalse(active.poll(active.scope))
            assertFalse(active.onEvent(send(active)))

            val stop = Stop(active.scope)
            if (stopBeforeDelivery) assertTrue(active.onEvent(stop))
            ui.runNext()
            assertEquals(!stopBeforeDelivery, active.onEvent(stop))
            assertFalse(active.onEvent(stop))
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
        }
    }
    @Test
    fun disconnectFencesAPostedReadFailureNotification() {
        port.readFails = true
        assertTrue(chat.poll(chat.scope))
        worker.runNext()
        chat.updateScope(null, confirmedMuted = true, rosterChanged = false)
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
        ui.runNext()
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
        assertFalse(chat.onEvent(Stop(chat.scope)))
    }
    @Test
    fun rejectedWorkerReadCannotRunOrBlockASeparateRetry() {
        worker.reject = true
        assertFalse(chat.poll(chat.scope))
        worker.reject = false
        assertTrue(chat.poll(chat.scope))
        worker.runNext()
        assertEquals(0, port.takes)
        assertTrue(ui.isEmpty())
        drain()
        assertEquals(1, port.takes)
        assertTrue(conversations.isEmpty())
    }
    @Test
    fun rejectedUiDeliveryRevokesReadsAndFencesTheRejectedTask() {
        for (readFails in listOf(false, true)) {
            val owner = TestPort().also {
                it.readFails = readFails
                it.incoming.addLast("undeliverable")
            }
            val active = requireNotNull(admit(owner))
            ui.reject = true
            assertTrue(active.poll(active.scope))
            worker.runNext()
            ui.reject = false
            assertNull(active.conversation)
            assertFalse(active.poll(active.scope))
            ui.runNext()
            assertTrue(conversations.isEmpty())
            assertTrue(active.onEvent(Stop(active.scope)))
            assertFalse(active.onEvent(Stop(active.scope)))
        }
    }
    @Test
    fun throwingObserverCannotStrandReadsOrInterruptStop() {
        observe = { error("synthetic observer failure") }
        poll("first")
        poll("second")
        assertEquals(listOf(VerifiedRemote("first"), VerifiedRemote("second")), messages())
        assertTrue(chat.onEvent(Stop(chat.scope)))
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertNull(chat.conversation)
        assertNull(conversations.last())
    }
    @Test
    fun reentrantStopFromThrowingObserverFencesTheNextRead() {
        val stop = Stop(chat.scope)
        observe = { projection ->
            if (projection != null) assertTrue(chat.poll(chat.scope))
            assertEquals(projection != null, chat.onEvent(stop))
            error("synthetic observer failure")
        }
        poll("observed")
        worker.runNext()
        assertEquals(1, port.takes)
        assertTrue(ui.isEmpty())
        assertNull(chat.conversation)
        assertFalse(chat.onEvent(stop))
        assertEquals(2, conversations.size)
        assertNull(conversations.last())
    }
    private enum class ReadStage { Queued, Claimed, Posted }
    private fun assertInvalidation(canStop: Boolean, invalidate: (InteractiveChannelChat) -> Unit) {
        for (stage in ReadStage.values()) {
            val owner = TestPort()
            val active = requireNotNull(admit(owner))
            val count = conversations.size
            owner.incoming.addLast("stale result")
            if (stage == ReadStage.Claimed) owner.beforeTake = { invalidate(active) }
            assertTrue(active.poll(active.scope))
            if (stage == ReadStage.Queued) invalidate(active)
            worker.runNext()
            if (stage == ReadStage.Posted) {
                invalidate(active)
                ui.runNext()
            }
            active.updateScope(active.scope, confirmedMuted = true, rosterChanged = false)
            assertNull(active.conversation)
            assertEquals(if (stage == ReadStage.Queued) 0 else 1, owner.takes)
            assertTrue(ui.isEmpty())
            assertFalse(active.onEvent(send(active)))
            assertFalse(active.poll(active.scope))
            assertEquals(canStop, active.onEvent(Stop(active.scope)))
            assertFalse(active.onEvent(Stop(active.scope)))
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
        }
    }
    private fun changeRoster(active: InteractiveChannelChat) {
        active.updateScope(active.scope, confirmedMuted = true, rosterChanged = true)
    }
    private fun admit(owner: TestPort?, muted: Boolean = true) =
        InteractiveChannelChat.admit(owner, muted, worker, ui) {
            conversations.add(it)
            observe(it)
        }
    private fun send(active: InteractiveChannelChat = chat) =
        Send(active.scope, LiveChatRequestId(1), "refused send")
    private fun messages() = requireNotNull(chat.conversation).messages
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
        var beforeTake: () -> Unit = {}
        var readFails = false
        var takes = 0

        override fun sendChannel(text: String): Boolean = throw AssertionError("unexpected send")

        override fun takeChannel(): String? {
            takes++
            beforeTake()
            check(!readFails) { "synthetic read failure" }
            return incoming.pollFirst()
        }
    }
}
