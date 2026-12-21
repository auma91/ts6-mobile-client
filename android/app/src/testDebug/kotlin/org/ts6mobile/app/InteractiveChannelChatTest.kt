package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.FutureTask
import java.util.concurrent.RejectedExecutionException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.feature.LiveChannelChatEvent.Send
import org.ts6mobile.feature.LiveChannelChatEvent.Stop
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatRequestId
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
    fun admissionRequiresVerifiedOwnerAndRefusesEverySend() {
        assertNull(admit(null))
        assertNull(admit(port, selectedChannel = LiveChatChannel(6)))
        assertEquals(LiveChatConversation(chat.scope, "Atrium", "Listener", "Peer", session = chat.session), chat.conversation)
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
    fun admissionRequiresExplicitAccessForTheSelectedChannelAndSettledPlacement() {
        val owner = TestPort()
        val allowed = requireNotNull(owner.destination)
        for (unavailable in listOf(
            null,
            allowed.copy(access = TextAccess.Unknown),
            allowed.copy(access = TextAccess.Denied),
            allowed.copy(access = TextAccess.MembershipRequired),
            allowed.copy(access = TextAccess.MembershipRequired, actualSettledChannel = LiveChatChannel(6)),
            allowed.copy(actualSettledChannel = null),
            allowed.copy(selectedChannel = LiveChatChannel(6)),
        )) {
            owner.destination = unavailable
            assertNull(admit(owner))
        }
        assertEquals(0, owner.takes)
        assertTrue(worker.isEmpty())
    }

    @Test
    fun readsExplicitlyAllowedSelectionWhileSettledInAnotherChannel() {
        val actual = LiveChatChannel(6)
        val owner = TestPort().also {
            it.destination = requireNotNull(it.destination).copy(actualSettledChannel = actual)
            it.incoming.addLast("selected channel message")
        }
        val active = requireNotNull(admit(owner))
        assertFalse(active.poll(active.scope.copy(channel = actual)))
        active.updateScope(active.scope, rosterChanged = false)
        assertTrue(active.poll(active.scope))
        drain()
        assertEquals(listOf(VerifiedRemote("selected channel message")), active.conversation?.messages)
        assertEquals(listOf(owner.scope.channel), owner.readTargets)
        assertTrue(active.onEvent(Stop(active.scope)))
    }

    @Test
    fun readRevalidatesScopeAndDestinationWithoutAnUpdate() {
        val invalidate = listOf<(TestPort) -> Unit>(
            { it.scope = it.scope.copy(epoch = LiveChatEpoch(20)) },
            { it.destination = null },
            { it.destination = requireNotNull(it.destination).copy(actualSettledChannel = null) },
            { it.destination = requireNotNull(it.destination).copy(access = TextAccess.Unknown) },
            { it.destination = requireNotNull(it.destination).copy(selectedChannel = LiveChatChannel(6)) },
        )
        for (revoke in invalidate) {
            for (stage in ReadStage.values()) {
                val owner = TestPort()
                val active = requireNotNull(admit(owner))
                val count = conversations.size
                owner.incoming.addLast("stale result")
                if (stage == ReadStage.Claimed) owner.beforeTake = { revoke(owner) }
                assertTrue(active.poll(active.scope))
                if (stage == ReadStage.Queued) revoke(owner)
                worker.runNext()
                if (stage == ReadStage.Posted) revoke(owner)
                ui.runNext()
                assertEquals(if (stage == ReadStage.Queued) 0 else 1, owner.takes)
                assertEquals(if (stage == ReadStage.Posted) 0 else 1, owner.incoming.size)
                assertNull(active.conversation)
                assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
                assertFalse(active.poll(active.scope))
                assertTrue(active.onEvent(Stop(active.scope)))
                assertFalse(active.onEvent(Stop(active.scope)))
            }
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
    fun rejectedReadDeliveryFencesRetainedCallbackAndClearsOnceOnUi() {
        val uiThread = Thread.currentThread()
        for (trigger in ClearTrigger.values()) {
            val owner = TestPort()
            val active = requireNotNull(admit(owner))
            val stop = Stop(active.scope)
            observe = { projection ->
                assertSame(uiThread, Thread.currentThread())
                if (projection == null) active.updateScope(active.scope, rosterChanged = false)
            }
            owner.incoming.addLast("visible message")
            assertTrue(active.poll(active.scope))
            drain()
            val visible = requireNotNull(conversations.last())
            assertEquals(listOf(VerifiedRemote("visible message")), visible.messages)
            val count = conversations.size

            owner.incoming.addLast("stale message")
            ui.reject = true
            assertTrue(active.poll(active.scope))
            val delivery = FutureTask<Unit> { worker.runNext() }
            Thread(delivery).start()
            delivery.get()
            ui.reject = false
            assertNull(active.conversation)
            assertFalse(active.poll(active.scope))
            assertFalse(active.onEvent(send(active)))
            assertEquals(count, conversations.size)

            val replacement = requireNotNull(admit(owner))
            val replacementProjection = replacement.conversation
            ui.runNext()
            assertEquals(count, conversations.size)
            when (trigger) {
                ClearTrigger.Scope -> active.updateScope(active.scope, rosterChanged = false)
                ClearTrigger.Stop -> assertTrue(active.onEvent(stop))
                ClearTrigger.Close -> active.close()
                ClearTrigger.Replacement -> active.updateScope(replacement.scope, rosterChanged = false)
            }
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
            assertEquals(trigger == ClearTrigger.Scope, active.onEvent(stop))
            assertFalse(active.onEvent(stop))
            active.close()
            assertEquals(count + 1, conversations.size)
            assertSame(replacementProjection, replacement.conversation)
        }
    }

    private enum class ClearTrigger { Scope, Stop, Close, Replacement }
    private enum class ReadStage { Queued, Claimed, Posted }
    private fun admit(owner: TestPort?, selectedChannel: LiveChatChannel = LiveChatChannel(5)) =
        InteractiveChannelChat.admit(owner, selectedChannel, worker, ui) {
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
        override val session = LiveChatSession()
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
