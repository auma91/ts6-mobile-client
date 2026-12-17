package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test
import org.ts6mobile.app.MutedRoster.Member
import org.ts6mobile.app.MutedRoster.Room
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class MutedRosterTest {
    private val root = Room(8101, null, "synthetic root")
    private val otherRoot = Room(8103, null, "synthetic other root")
    private val child = Room(8102, root.id, "synthetic child")
    private val grandchild = Room(8104, child.id, "synthetic grandchild")
    private val self = Member(9101, child.id, "synthetic self")
    private val peer = Member(9103, child.id, self.name)
    private val elsewhere = Member(root.id, otherRoot.id, "synthetic elsewhere")
    private val roster = MutedRoster(
        rooms = listOf(root, otherRoot, child, grandchild),
        members = listOf(peer, elsewhere, self),
        local = self.id,
        channel = child.id,
        muted = true,
    )

    @Test
    fun preservesParentFirstOrderAndVisibleMemberOrderAndPlacesSelfByHandle() {
        val expected = LiveSessionState(
            LinkPhase.Connected,
            listOf(
                LiveChannel(root.id, null, root.name, emptyList()),
                LiveChannel(
                    otherRoot.id, null, otherRoot.name,
                    listOf(LiveMember(elsewhere.id, elsewhere.name, self = false)),
                ),
                LiveChannel(
                    child.id, root.id, child.name,
                    listOf(
                        LiveMember(peer.id, peer.name, self = false),
                        LiveMember(self.id, self.name, self = true),
                    ),
                ),
                LiveChannel(grandchild.id, child.id, grandchild.name, emptyList()),
            ),
            muted = true,
        )
        assertEquals(expected, roster.toLiveSessionState())
    }

    @Test
    fun rejectsMalformedTrees() {
        val malformed = listOf(
            emptyList(),
            listOf(child, root, otherRoot, grandchild),
            roster.rooms + root,
            roster.rooms + Room(0, null, "synthetic zero"),
            roster.rooms + Room(-1, null, "synthetic negative"),
            roster.rooms + Room(8105, 8106, "synthetic orphan"),
            roster.rooms + Room(8105, 8105, "synthetic self parent"),
            listOf(root.copy(parent = child.id), otherRoot, child, grandchild),
        )
        for (rooms in malformed) assertNull(roster.copy(rooms = rooms).toLiveSessionState())
    }

    @Test
    fun rejectsUnknownTargetsDuplicateMembersAndInvalidHandles() {
        val malformed = listOf(
            roster.copy(channel = 8105),
            roster.copy(channel = 0),
            roster.copy(local = 0),
            roster.copy(local = -1),
            roster.copy(members = roster.members + peer.copy(channel = otherRoot.id)),
            roster.copy(members = roster.members + self.copy(channel = otherRoot.id)),
            roster.copy(members = roster.members + peer.copy(id = 0)),
            roster.copy(members = roster.members + peer.copy(id = -1)),
            roster.copy(members = roster.members + Member(9105, 8105, "synthetic orphan")),
            roster.copy(members = roster.members + Member(9105, 0, "synthetic invalid target")),
        )
        for (snapshot in malformed) assertNull(snapshot.toLiveSessionState())
    }

    @Test
    fun rejectsAnAbsentOrMisplacedSelfAndAnExplicitlyUnmutedSnapshot() {
        assertNull(roster.copy(members = listOf(peer, elsewhere)).toLiveSessionState())
        assertNull(roster.copy(channel = otherRoot.id).toLiveSessionState())
        assertNull(roster.copy(muted = false).toLiveSessionState())
    }

    @Test
    fun acceptsTheRustLimitsAndRejectsEitherOverflow() {
        val rooms = List(4096) { index ->
            Room(index + 1L, index.toLong().takeIf { it != 0L }, "synthetic room")
        }
        val members = List(4096) { index ->
            Member(Long.MAX_VALUE - index, rooms.last().id, "synthetic member")
        }
        val full = MutedRoster(rooms, members, members.first().id, rooms.last().id, muted = true)
        val state = checkNotNull(full.toLiveSessionState())
        assertEquals(4096, state.channels.size)
        assertEquals(4096, state.channels.last().members.size)
        val extraRoom = Room(4097, null, "synthetic overflow")
        val extraMember = Member(1, full.channel, "synthetic overflow")
        assertNull(full.copy(rooms = rooms + extraRoom).toLiveSessionState())
        assertNull(full.copy(members = members + extraMember).toLiveSessionState())
    }

    @Test
    fun publishesDetachedUnmodifiableListsAndRedactsStrings() {
        val rooms = roster.rooms.toMutableList()
        val members = roster.members.toMutableList()
        val input = roster.copy(rooms = rooms, members = members)
        val state = checkNotNull(input.toLiveSessionState())
        rooms.clear()
        members.clear()
        assertEquals(roster.toLiveSessionState(), state)
        val visible = state.channels.first { it.id == child.id }.members
        assertThrows(UnsupportedOperationException::class.java) {
            (state.channels as MutableList<LiveChannel>).clear()
        }
        assertThrows(UnsupportedOperationException::class.java) {
            (visible as MutableList<LiveMember>).clear()
        }

        for (value in listOf(roster, root, self, state) + state.channels + visible) {
            val printed = value.toString()
            assertFalse(printed.contains("synthetic"))
            assertFalse(listOf("8101", "8102", "8103", "8104", "9101", "9103").any { it in printed })
        }
    }

    @Test
    fun canceledAttemptCannotReplaceAFreshProjectedRosterWithReusedHandles() {
        val stale = checkNotNull(roster.toLiveSessionState())
        val reconnected = roster.copy(
            members = listOf(peer, elsewhere, self.copy(channel = otherRoot.id)),
            channel = otherRoot.id,
        )
        val fresh = checkNotNull(reconnected.toLiveSessionState())
        assertEquals(child.id, stale.channels.single { it.members.any(LiveMember::self) }.id)
        assertEquals(otherRoot.id, fresh.channels.single { it.members.any(LiveMember::self) }.id)

        val tasks = ArrayDeque<Runnable>()
        val attempts = mutableListOf<NativeSessionPort.Events>()
        val delivered = mutableListOf<LiveSessionState>()
        var cancels = 0
        val port = object : NativeSessionPort {
            override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission {
                attempts.add(events)
                return object : NativeSessionPort.Admission {
                    override fun cancel() { cancels++ }

                    override fun close(onClosed: (CloseResult) -> Unit) {
                        cancel()
                        onClosed(CloseResult.STOPPED)
                    }
                }
            }
        }
        val session = NativeSession(port, Executor { tasks.addLast(it) }) { delivered.add(it) }

        session.connect()
        val canceled = attempts.single()
        canceled.failed() // Queued before cancellation and ignored while disconnecting.
        session.disconnect()
        assertEquals(1, cancels)
        assertEquals(LinkPhase.Disconnecting, session.state.phase)
        while (tasks.isNotEmpty()) tasks.removeFirst().run()
        assertEquals(LinkPhase.Disconnected, session.state.phase)
        session.connect()
        assertEquals(2, attempts.size)
        var freshCloses = 0
        val freshOwner = NativeSessionPort.Owner { onClosed ->
            freshCloses++
            onClosed(CloseResult.STOPPED)
        }
        attempts.last().connected(freshOwner, fresh)
        while (tasks.isNotEmpty()) tasks.removeFirst().run()
        assertEquals(fresh, session.state)

        var staleCloses = 0
        val staleOwner = NativeSessionPort.Owner { onClosed ->
            staleCloses++
            onClosed(CloseResult.STOPPED)
        }
        canceled.connected(staleOwner, stale)
        canceled.snapshot(stale)
        while (tasks.isNotEmpty()) tasks.removeFirst().run()

        assertEquals(1, staleCloses)
        assertEquals(0, freshCloses)
        assertEquals(fresh, session.state)
        assertEquals(listOf(fresh), delivered.filter { it.phase == LinkPhase.Connected })
    }
}
