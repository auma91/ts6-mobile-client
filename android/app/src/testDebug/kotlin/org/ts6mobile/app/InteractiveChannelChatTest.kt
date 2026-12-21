package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.feature.LiveChannelChatEvent.Stop
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSession

class InteractiveChannelChatTest {
    private val worker = Queue()
    private val ui = Queue()
    private val conversations = mutableListOf<LiveChatConversation?>()
    private var observe: (LiveChatConversation?) -> Unit = {}
    private val port = TestPort()
    private val chat = requireNotNull(admit(port))

    @Test
    fun changedIssuerFencesNewQueuedAndPostedReads() {
        for (newIssuer in listOf(null, LiveChatSession())) {
            for (stage in IssuerChange.values()) {
                val owner = TestPort()
                val active = requireNotNull(admit(owner))
                val initial = active.conversation
                val count = conversations.size
                owner.incoming.addLast("old message")
                if (stage == IssuerChange.Scheduling) owner.connection.session = newIssuer
                val queued = stage != IssuerChange.Scheduling
                assertEquals(queued, active.poll(active.scope))
                if (queued) {
                    if (stage == IssuerChange.Worker) owner.connection.session = newIssuer
                    worker.runNext()
                    if (stage == IssuerChange.Delivery) owner.connection.session = newIssuer
                    assertEquals(count, conversations.size)
                    ui.runNext()
                    assertNull(active.conversation)
                } else {
                    assertSame(initial, active.conversation)
                }
                assertSame(active.session, owner.session)
                assertEquals(if (stage == IssuerChange.Delivery) 1 else 0, owner.takes)
                assertEquals(if (queued) listOf<LiveChatConversation?>(null) else emptyList(), conversations.drop(count))
                assertTrue(worker.isEmpty())
                assertTrue(ui.isEmpty())
            }
        }
    }

    @Test
    fun receiveOnlyProjectionsKeepTheIssuingSessionUntilReplacement() {
        assertSame(port.session, chat.session)
        assertSame(port.session, chat.conversation?.session)
        poll("first")
        poll("second")
        assertEquals(2, conversations.size)
        for (projection in conversations) assertSame(chat.session, projection?.session)
        assertSame(chat.session, chat.conversation?.session)

        chat.updateScope(chat.scope, rosterChanged = true)
        assertNull(chat.conversation)
        chat.close()
        val readmitted = requireNotNull(admit(port))
        assertSame(chat.session, readmitted.session)
        assertSame(port.session, readmitted.conversation?.session)
        assertTrue(chat.scope != readmitted.scope)
        assertFalse(readmitted.onEvent(Stop(chat.scope)))
        assertFalse(readmitted.poll(chat.scope))
        assertTrue(readmitted.onEvent(Stop(readmitted.scope)))

        val replacementOwner = TestPort()
        val replacement = requireNotNull(admit(replacementOwner))
        assertNotSame(chat.session, replacement.session)
        assertSame(replacementOwner.session, replacement.conversation?.session)
    }

    @Test
    fun oldBridgeRejectsItsOwnStopAfterConnectionReplacementWithOrWithoutTextAccess() {
        for (textRevoked in listOf(false, true)) {
            val connection = TestConnection()
            val oldOwner = TestPort(connection)
            val old = requireNotNull(admit(oldOwner))
            val stop = Stop(old.scope)
            val count = conversations.size
            oldOwner.incoming.addLast("old posted message")
            assertTrue(old.poll(old.scope))
            worker.runNext()
            if (textRevoked) {
                oldOwner.destination = null
                old.updateScope(old.scope, rosterChanged = false)
                assertNull(old.conversation)
            }

            connection.session = LiveChatSession()
            val replacement = requireNotNull(admit(TestPort(connection)))
            val replacementProjection = replacement.conversation
            assertSame(old.session, oldOwner.session)
            assertNotSame(old.session, replacement.session)
            assertNull(admit(oldOwner))
            assertFalse(old.onEvent(stop))
            assertFalse(old.onEvent(stop))
            assertFalse(old.poll(old.scope))
            assertNull(old.conversation)
            ui.runNext()
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
            assertFalse(replacement.onEvent(stop))
            assertSame(replacementProjection, replacement.conversation)
            assertTrue(replacement.onEvent(Stop(replacement.scope)))
        }
    }

    @Test
    fun stopRechecksTheIssuerAfterReentrantReplacementDuringTheClearNotification() {
        val stop = Stop(chat.scope)
        val replacement = LiveChatSession()
        observe = { projection ->
            assertNull(projection)
            port.connection.session = replacement
            assertFalse(chat.onEvent(stop))
        }

        assertFalse(chat.onEvent(stop))
        assertFalse(chat.onEvent(stop))
        assertSame(chat.session, port.session)
        assertSame(replacement, port.connection.session)
        assertNull(chat.conversation)
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
    }

    @Test
    fun sameConnectionCanStopOnceAfterTextAccessIsRevoked() {
        port.destination = null
        chat.updateScope(chat.scope, rosterChanged = false)
        assertNull(chat.conversation)
        assertFalse(chat.poll(chat.scope))
        assertSame(chat.session, port.connection.session)
        assertFalse(chat.onEvent(Stop(chat.scope.copy(channel = LiveChatChannel(6)))))
        assertTrue(chat.onEvent(Stop(chat.scope)))
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
    }

    private enum class IssuerChange { Scheduling, Worker, Delivery }
    private fun admit(owner: TestPort?, selectedChannel: LiveChatChannel = LiveChatChannel(5)): InteractiveChannelChat? {
        val connection = owner?.connection
        return InteractiveChannelChat.admit(owner, { connection?.session }, selectedChannel, worker, ui) {
            conversations.add(it)
            observe(it)
        }
    }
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
    private class TestConnection {
        @Volatile var session: LiveChatSession? = LiveChatSession()
    }

    private class TestPort(val connection: TestConnection = TestConnection()) :
        InteractiveChannelChat.VerifiedInteractiveOwner {
        override val session = requireNotNull(connection.session)
        override var scope = LiveChatScope(LiveChatEpoch(19), LiveChatChannel(5))
        override val channelName = "Atrium"
        override val localName = "Listener"
        override val remoteName = "Peer"
        var destination: TextDestination? = TextDestination(scope.channel, scope.channel, TextAccess.Allowed)
        val incoming = ArrayDeque<String>()
        val readTargets = mutableListOf<LiveChatChannel>()
        var beforeTake: () -> Unit = {}
        var readFails = false
        val takes get() = readTargets.size

        override fun textDestination(scope: LiveChatScope, target: LiveChatChannel): TextDestination? =
            destination.takeIf { scope == this.scope && target == this.scope.channel }

        override fun takeChannel(scope: LiveChatScope, target: LiveChatChannel): String? {
            readTargets.add(target)
            beforeTake()
            check(!readFails) { "synthetic read failure" }
            val current = textDestination(scope, target)
            check(current != null && current.selectedChannel == target && current.actualSettledChannel != null &&
                current.access == TextAccess.Allowed)
            return incoming.pollFirst()
        }
    }
}
