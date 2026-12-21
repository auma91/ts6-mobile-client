package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.RetainedChatOwner.Evidence
import org.ts6mobile.app.RetainedChatOwner.SendResult
import org.ts6mobile.app.RetainedChatOwner.TakeResult
import org.ts6mobile.feature.LiveChannelChatEvent.Send
import org.ts6mobile.feature.LiveChannelChatEvent.Stop
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage.Outgoing
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSendStatus
import org.ts6mobile.feature.LiveChatSession

class RetainedChatOwnerTest {
    private val room = LiveChatChannel(7)
    private val other = LiveChatChannel(8)
    private val scope = LiveChatScope(LiveChatEpoch(9), room)
    private val self = MutedRoster.Member(1, room.value, "Listener")
    private val peer = MutedRoster.Member(2, room.value, "Peer")
    private val roster = MutedRoster(
        listOf(MutedRoster.Room(room.value, null, "Room"), MutedRoster.Room(other.value, null, "Other")),
        listOf(self, peer), self.id, room.value, muted = true,
    )
    private val allowed = Evidence(LiveChatSession(), scope, 12uL, roster, room, peer.id, TextAccess.Allowed)

    @Test
    fun setupBindsOnceAndClearsBothProofsBeforeReadiness() {
        val f = Fixture()
        f.native.ready = {
            assertCleared(f.native.localProof)
            assertCleared(f.peerProof)
            true
        }

        assertTrue(f.setup())
        assertFalse(f.owner.setup { error("setup was already attempted") })
        assertEquals(1, f.native.binds)
        assertEquals(TextAccess.Allowed, f.owner.textDestination(scope, room)?.sendAccess)
        assertNull(f.owner.textDestination(scope.copy(epoch = LiveChatEpoch(10)), room))
        assertNull(f.owner.textDestination(scope, other))
        assertEquals(0, f.native.revokes.get())
        // Audio state is independent of chat authority.
        f.evidence = allowed.copy(roster = roster.copy(muted = false))
        assertEquals(TextAccess.Allowed, f.owner.textDestination(scope, room)?.readAccess)
    }

    @Test
    fun admissionRequiresCurrentScopeSettledPlacementAndExactVerifiedPair() {
        for (evidence in listOf(
            null,
            allowed.copy(session = LiveChatSession()),
            allowed.copy(revision = 11uL),
            allowed.copy(scope = scope.copy(epoch = LiveChatEpoch(10))),
            allowed.copy(scope = scope.copy(channel = other)),
            allowed.copy(actualSettledChannel = null),
            allowed.copy(actualSettledChannel = other),
            allowed.copy(roster = roster.copy(channel = other.value)),
            allowed.copy(verifiedPeerId = null),
            allowed.copy(verifiedPeerId = self.id),
            allowed.copy(roster = roster.copy(members = listOf(self, peer.copy(id = 3)))),
            allowed.copy(roster = roster.copy(members = listOf(self, peer.copy(channel = other.value)))),
            allowed.copy(roster = roster.copy(members = listOf(peer))),
            allowed.copy(roster = roster.copy(members = listOf(self, peer, self.copy(channel = other.value)))),
            allowed.copy(roster = roster.copy(members = listOf(self, peer, peer.copy(id = 3)))),
        )) {
            val f = Fixture().also { it.evidence = evidence }
            assertFalse(f.setup())
            assertNull(f.admit())
            assertEquals(1, f.native.revokes.get())
        }
    }

    @Test
    fun queuedWorkRechecksSendPermissionAndPlacementAndPreservesStop() {
        val f = Fixture()
        assertTrue(f.setup())
        val chat = requireNotNull(f.admit())
        val queuedSend = send(chat)
        assertTrue(chat.onEvent(queuedSend))
        f.evidence = allowed.copy(sendAccess = TextAccess.Unknown)
        f.deliver()
        assertEquals(0, f.native.sends)
        assertEquals(listOf(Outgoing("outgoing", LiveChatSendStatus.Failed)), chat.conversation?.messages)
        assertNull(chat.conversation?.requestId)
        assertFalse(chat.onEvent(queuedSend))
        assertEquals(queuedSend.text, chat.recoverFailedDraft(queuedSend.scope, queuedSend.requestId))
        assertTrue(chat.poll(chat.scope))
        f.deliver()
        assertEquals(1, f.native.takes)

        assertTrue(chat.poll(chat.scope))
        f.evidence = allowed.copy(actualSettledChannel = null)
        f.deliver()
        assertNull(chat.conversation)
        assertEquals(1, f.native.takes)
        assertEquals(1, f.native.revokes.get())
        assertTrue(chat.onEvent(Stop(chat.scope)))
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertEquals(0, f.native.sends)
    }

    @Test
    fun mapsSendAndTakeOutcomesThroughInteractiveChatWithoutRetrying() {
        val f = Fixture()
        assertTrue(f.setup())
        val chat = requireNotNull(f.admit())
        assertSame(f.session, f.owner.session)
        assertSame(f.session, chat.session)
        assertSame(f.session, chat.conversation?.session)
        for ((result, expected) in listOf(
            SendResult.Accepted to LiveChatSendStatus.AcceptedLocally,
            SendResult.Denied to LiveChatSendStatus.Failed,
            SendResult.Uncertain to LiveChatSendStatus.Uncertain,
        )) {
            f.native.send = { result }
            assertTrue(chat.onEvent(send(chat)))
            f.deliver()
            assertEquals(Outgoing("outgoing", expected), chat.conversation?.messages?.last())
        }
        assertEquals(3, f.native.sends)
        assertTrue(chat.poll(chat.scope))
        f.deliver()
        assertEquals(3, chat.conversation?.messages?.size)
        f.native.take = { TakeResult.Message("incoming") }
        assertTrue(chat.poll(chat.scope))
        f.deliver()
        assertEquals(VerifiedRemote("incoming"), chat.conversation?.messages?.last())
        assertSame(f.session, chat.conversation?.session)
    }

    @Test
    fun foreignIssuerFencesDestinationAndReadEvenWithTheSameRevisionAndMembers() {
        val foreign = allowed.copy(session = LiveChatSession())
        for (duringRead in listOf(false, true)) {
            val f = Fixture()
            assertTrue(f.setup())
            val chat = requireNotNull(f.admit())
            assertTrue(chat.poll(chat.scope))
            if (duringRead) {
                f.native.take = {
                    f.evidence = foreign
                    TakeResult.Message("stale message")
                }
            } else {
                f.evidence = foreign
                assertNull(f.owner.textDestination(scope, room))
            }
            f.deliver()
            assertNull(chat.conversation)
            assertEquals(if (duringRead) 1 else 0, f.native.takes)
            assertNull(f.owner.textDestination(scope, room))
            assertEquals(1, f.native.revokes.get())
            assertTrue(chat.onEvent(Stop(chat.scope)))
        }
    }

    @Test
    fun nativeRevisionLostBeforeUncertainLeavesOnlyTheScopedStatus() =
        assertOnlyRevokedUncertainNotice()

    @Test
    fun evidenceLookupThrowsAfterUncertainLeavesOnlyTheScopedStatus() =
        assertOnlyRevokedUncertainNotice(IllegalStateException("Evidence lookup failed"))

    @Test
    fun evidenceLookupAndNativeCleanupThrowAfterUncertainLeavesOnlyTheScopedStatus() =
        assertOnlyRevokedUncertainNotice(
            evidenceFailure = IllegalStateException("Evidence lookup failed"),
            revokeFailure = IllegalStateException("Native revocation failed"),
        )

    private fun assertOnlyRevokedUncertainNotice(
        evidenceFailure: Exception? = null,
        revokeFailure: Exception? = null,
    ) {
        val f = Fixture()
        assertTrue(f.setup())
        val chat = requireNotNull(f.admit())
        f.native.take = { TakeResult.Message("prior message") }
        assertTrue(chat.poll(chat.scope))
        f.deliver()
        val event = send(chat)
        f.native.send = {
            f.native.revision = null
            f.evidenceFailure = evidenceFailure
            f.native.revokeFailure = revokeFailure
            SendResult.Uncertain
        }
        assertTrue(chat.onEvent(event))
        f.worker.runNext()
        assertEquals(1, f.native.revokes.get())
        val notice = LiveChatConversation(
            chat.scope, "", "", "",
            session = f.session,
            revokedSendUncertain = true,
        )
        assertEquals(notice, chat.conversation)
        chat.updateScope(chat.scope, rosterChanged = true)
        f.ui.runNext()
        assertEquals(notice, chat.conversation)
        f.evidenceFailure = null
        f.native.revision = allowed.revision
        assertNull(f.owner.textDestination(scope, room))
        assertNull(f.admit())
        assertNull(chat.recoverFailedDraft(event.scope, event.requestId))
        assertFalse(chat.onEvent(event))
        assertFalse(chat.poll(chat.scope))
        assertEquals(1, f.native.sends)
        assertTrue(chat.onEvent(Stop(chat.scope)))
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertNull(chat.conversation)
        f.owner.revokeChat()
        assertEquals(1, f.native.revokes.get())
    }

    @Test
    fun unavailableAndExpiredRevisionRevokeBeforeResultsCanBeUsed() {
        for (sending in listOf(false, true)) {
            val f = Fixture()
            assertTrue(f.setup())
            val chat = requireNotNull(f.admit())
            f.native.send = { SendResult.Unavailable }
            f.native.take = { TakeResult.Unavailable }
            assertTrue(if (sending) chat.onEvent(send(chat)) else chat.poll(chat.scope))
            f.worker.runNext()
            assertEquals(1, f.native.revokes.get())
            f.ui.runNext()
            assertNull(chat.conversation)
            assertTrue(chat.onEvent(Stop(chat.scope)))
        }

        for (revision in listOf(null, 13uL)) {
            val f = Fixture()
            assertTrue(f.setup())
            val chat = requireNotNull(f.admit())
            f.native.take = {
                f.native.revision = revision
                if (revision != null) f.evidence = allowed.copy(revision = revision)
                TakeResult.Message("late")
            }
            assertTrue(chat.poll(chat.scope))
            f.deliver()
            assertNull(chat.conversation)
            assertEquals(1, f.native.revokes.get())
        }
    }

    private fun send(chat: InteractiveChannelChat) =
        Send(chat.scope, requireNotNull(chat.conversation?.requestId), "outgoing")

    private fun assertCleared(proof: ByteArray?) {
        assertTrue(requireNotNull(proof).all { it == 0.toByte() })
    }

    private inner class Fixture {
        var evidence: Evidence? = allowed
        var evidenceFailure: Exception? = null
        var peerProof = ByteArray(32) { 2 }
        val native = FakeCalls()
        val session = allowed.session
        val owner = RetainedChatOwner(session, scope, native) {
            evidenceFailure?.let { throw it }
            evidence
        }
        val worker = Queue()
        val ui = Queue()

        fun setup() = owner.setup {
            assertEquals(32, it.size)
            assertTrue(it.all { byte -> byte == 1.toByte() })
            peerProof
        }

        fun admit(): InteractiveChannelChat? {
            val issuer = session
            return InteractiveChannelChat.admit(owner, { issuer }, room, worker, ui, sendEnabled = true) {}
        }

        fun deliver() {
            worker.runNext()
            ui.runNext()
        }
    }

    private class Queue : Executor {
        private val tasks = ArrayDeque<Runnable>()
        override fun execute(command: Runnable) {
            tasks.addLast(command)
        }
        fun runNext() = tasks.removeFirst().run()
    }

    private class FakeCalls : RetainedChatOwner.NativeCalls {
        var localProof: ByteArray? = ByteArray(32) { 1 }
        var revision: ULong? = 12uL
        var bind = true
        var ready: () -> Boolean = { true }
        var send: () -> SendResult = { SendResult.Accepted }
        var take: () -> TakeResult = { TakeResult.Empty }
        var revokeFailure: Exception? = null
        var binds = 0
        var sends = 0
        var takes = 0
        val revokes = AtomicInteger()

        override fun awaitPairProof() = localProof
        override fun bindPairProof(peer: ByteArray): Boolean {
            assertTrue(peer.all { it == 2.toByte() })
            binds++
            return bind
        }
        override fun awaitChatReady() = ready()
        override fun currentChatRevision() = revision
        override fun sendChannel(text: String): SendResult {
            sends++
            return send()
        }
        override fun takeChannel(): TakeResult {
            takes++
            return take()
        }
        override fun revokeChat() {
            revokes.incrementAndGet()
            revokeFailure?.let { throw it }
        }
    }
}
