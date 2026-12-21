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
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope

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
    fun rosterChangeRevokesReadsAndPreservesOneStop() {
        assertInvalidation(canStop = true) { active, _ -> changeRoster(active) }
        assertInvalidation(canStop = true) { active, owner ->
            owner.destination = null
            active.updateScope(active.scope, rosterChanged = false)
            changeRoster(active)
        }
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
    fun disconnectReplacementCloseAndConsumedStopRetireReadsAndStop() {
        val retirements = listOf<(InteractiveChannelChat) -> Unit>(
            { it.updateScope(null, rosterChanged = false) },
            { it.updateScope(it.scope.copy(channel = LiveChatChannel(6)), rosterChanged = false) },
            { it.close() },
            { assertTrue(it.onEvent(Stop(it.scope))) },
        )
        for (retire in retirements) {
            assertInvalidation(canStop = false) { active, _ -> retire(active) }
            assertInvalidation(canStop = false) { active, _ ->
                changeRoster(active)
                retire(active)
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
        chat.updateScope(replacement.scope, rosterChanged = false)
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
    private enum class ReadStage { Queued, Claimed, Posted }
    private fun assertInvalidation(canStop: Boolean, invalidate: (InteractiveChannelChat, TestPort) -> Unit) {
        for (stage in ReadStage.values()) {
            val owner = TestPort()
            val active = requireNotNull(admit(owner))
            val count = conversations.size
            owner.incoming.addLast("stale result")
            if (stage == ReadStage.Claimed) owner.beforeTake = { invalidate(active, owner) }
            assertTrue(active.poll(active.scope))
            if (stage == ReadStage.Queued) invalidate(active, owner)
            worker.runNext()
            if (stage == ReadStage.Posted) {
                invalidate(active, owner)
                ui.runNext()
            }
            active.updateScope(active.scope, rosterChanged = false)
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
        active.updateScope(active.scope, rosterChanged = true)
    }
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
