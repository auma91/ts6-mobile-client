package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class NativeSessionTest {
    private val tasks = ArrayDeque<Runnable>()
    private val rejectedTasks = ArrayDeque<Runnable>()
    private var rejectUi = false
    private val ui = Executor {
        if (rejectUi) {
            rejectedTasks.addLast(it)
            throw RejectedExecutionException()
        }
        tasks.addLast(it)
    }
    private val delivered = mutableListOf<LiveSessionState>()
    private val port = TestPort()
    private val session = NativeSession(port, ui) { delivered.add(it) }
    private val self = LiveMember(401, "synthetic self", true)
    private val root = LiveChannel(121, null, "synthetic root", emptyList())
    private val child = LiveChannel(122, root.id, "synthetic child", listOf(self))
    private val connected = LiveSessionState(LinkPhase.Connected, listOf(root, child), muted = true)

    @Test
    fun deliversMutedSnapshotsAndWaitsForExplicitCloseAcknowledgement() {
        assertNull(session.disconnectAction())
        session.connect()
        val cancel = checkNotNull(session.disconnectAction())
        session.connect()
        val request = port.requests.single()
        val owner = TestOwner()
        request.events.connected(owner, connected)
        assertPhase(LinkPhase.Connecting)
        drain()
        assertEquals(connected, session.state)
        assertSame(cancel, session.disconnectAction())

        val updated = connected.copy(channels = listOf(root, child.copy(name = "updated")))
        request.events.snapshot(updated)
        drain()
        assertEquals(updated, session.state)
        session.connect()
        session.disconnect()
        session.disconnect()
        session.connect()
        assertEquals(LiveSessionState(LinkPhase.Disconnecting), session.state)
        assertNull(session.disconnectAction())
        assertEquals(1, port.requests.size)
        assertEquals(0, request.cancels)
        assertEquals(1, owner.closes)

        request.events.snapshot(connected)
        request.events.failed()
        owner.finishClose()
        drain()
        assertEquals(LiveSessionState(LinkPhase.Disconnected), session.state)
        assertEquals(listOf(LinkPhase.Connecting, LinkPhase.Connected, LinkPhase.Connected,
            LinkPhase.Disconnecting, LinkPhase.Disconnected), delivered.map { it.phase })
    }

    @Test
    fun stalePendingCancelCannotCancelSamePortReconnect() {
        session.connect()
        val first = port.requests.single()
        val oldCancel = checkNotNull(session.disconnectAction())
        oldCancel()
        assertEquals(1, first.cancels)
        drain()
        assertPhase(LinkPhase.Disconnected)

        session.connect()
        val second = port.requests.last()
        oldCancel()
        assertPhase(LinkPhase.Connecting)
        assertEquals(0, second.cancels)

        checkNotNull(session.disconnectAction()).invoke()
        assertEquals(1, second.cancels)
        drain()
        assertPhase(LinkPhase.Disconnected)
    }

    @Test
    fun staleConnectedStopCannotStopSamePortSameChannelReconnect() {
        val first = admit()
        val oldStop = checkNotNull(session.disconnectAction())
        oldStop()
        assertEquals(1, first.closes)
        first.finishClose()
        drain()
        assertPhase(LinkPhase.Disconnected)

        session.connect()
        val second = TestOwner()
        port.requests.last().events.connected(second, connected)
        drain()
        oldStop()
        assertEquals(connected, session.state)
        assertEquals(0, second.closes)

        checkNotNull(session.disconnectAction()).invoke()
        assertEquals(1, second.closes)
        second.finishClose()
        drain()
        assertPhase(LinkPhase.Disconnected)
    }

    @Test
    fun rejectedInitialDeliveryStopsTheSerializedRetainedAttempt() {
        val roster = MutedRoster(
            listOf(MutedRoster.Room(child.id, null, child.name)),
            listOf(MutedRoster.Member(self.id, child.id, self.name)),
            self.id, child.id, muted = true,
        )
        var reads = 0
        var stops = 0
        val native = object : SerializedAdmission.RetainedAttempt {
            override fun nextRoster(): SerializedAdmission.RosterUpdate? =
                if (reads++ == 0) SerializedAdmission.RosterUpdate(1uL, roster) else null

            override fun requestStop() { stops++ }

            override fun awaitEnd(): CloseResult = CloseResult.STOPPED
        }
        val worker = ArrayDeque<Runnable>()
        val port = SerializedAdmission.retained({ native }, Executor { worker.addLast(it) })
        val session = NativeSession(port, ui) { delivered.add(it) }
        session.connect()
        val cancel = checkNotNull(session.disconnectAction())
        rejectUi = true

        worker.removeFirst().run()

        assertEquals(1, reads)
        assertEquals(1, stops)
        assertEquals(listOf(LinkPhase.Connecting), delivered.map { it.phase })
        assertSame(cancel, session.disconnectAction())
        rejectedTasks.removeFirst().run()
        assertEquals(LinkPhase.Connecting, session.state.phase)
        cancel()
        assertEquals(LinkPhase.Disconnected, session.state.phase)
        assertEquals(1, stops)
    }

    @Test
    fun rejectedFailureClosesAdmissionReturnedAfterTheCallback() {
        port.beforeReturning = { it.events.failed() }
        rejectUi = true
        session.connect()

        assertEquals(1, port.requests.single().cancels)
        assertEquals(listOf(LinkPhase.Connecting), delivered.map { it.phase })
        checkNotNull(session.disconnectAction()).invoke()
        assertPhase(LinkPhase.Disconnected)
        assertEquals(1, port.requests.single().cancels)
    }

    @Test
    fun rejectedRosterHandoffKeepsStopAndFencesRejectedCallbacksAcrossReplacement() {
        session.connect()
        val request = port.requests.single()
        val owner = TestOwner()
        request.events.connected(owner, connected)
        request.events.snapshot(connected.copy(channels = listOf(root, child.copy(name = "queued"))))
        rejectUi = true
        tasks.removeFirst().run()

        assertEquals(connected, session.state)
        assertNull(session.selectionFence())
        assertEquals(1, owner.closes)
        assertEquals(0, request.cancels)
        request.events.connected(owner, connected)
        request.events.snapshot(connected)
        request.events.failed()
        assertEquals(1, rejectedTasks.size)

        val stop = checkNotNull(session.disconnectAction())
        stop()
        session.connect()
        assertEquals(1, port.requests.size)
        owner.finishClose()
        assertSame(stop, session.disconnectAction())
        assertEquals(2, rejectedTasks.size)
        rejectUi = false
        stop()
        assertPhase(LinkPhase.Disconnected)

        val replacement = admit()
        while (rejectedTasks.isNotEmpty()) rejectedTasks.removeFirst().run()
        stop()
        assertEquals(connected, session.state)
        assertEquals(0, replacement.closes)
        assertEquals(1, owner.closes)
    }

    @Test
    fun rejectedCloseAcknowledgementReconcilesTheOriginalOutcomeOnUi() {
        val owner = admit()
        val oldStop = checkNotNull(session.disconnectAction())
        oldStop()
        session.disconnect()
        session.connect()
        assertPhase(LinkPhase.Disconnecting)
        assertEquals(1, port.requests.size)
        assertEquals(1, owner.closes)

        rejectUi = true
        owner.finishClose()
        assertPhase(LinkPhase.Disconnecting)
        session.disconnect()
        assertPhase(LinkPhase.Disconnected)
        assertEquals(1, owner.closes)
        assertEquals(1, rejectedTasks.size)

        rejectUi = false
        val replacement = admit()
        rejectedTasks.removeFirst().run()
        oldStop()
        assertPhase(LinkPhase.Connected)
        assertEquals(0, replacement.closes)

        port.requests.last().events.failed()
        drain()
        rejectUi = true
        replacement.finishClose()
        assertPhase(LinkPhase.Disconnecting)
        session.reconcileClose()
        assertPhase(LinkPhase.Failed)
        assertEquals(1, replacement.closes)
    }

    @Test
    fun lifecycleReconcilesCompletedRetirementAfterRejectedRoster() {
        val owner = admit()
        rejectUi = true
        port.requests.single().events.snapshot(connected)
        owner.finishClose()
        assertPhase(LinkPhase.Connected)
        assertEquals(1, owner.closes)

        session.reconcileClose()

        assertPhase(LinkPhase.Failed)
        assertEquals(1, rejectedTasks.size)
        assertEquals(1, port.requests.size)
    }

    @Test
    fun pausedUiCoalescesBurstAndDeliversInitialBeforeLatest() {
        session.connect()
        val events = port.requests.single().events
        events.connected(TestOwner(), connected)
        repeat(500) { revision ->
            events.snapshot(connected.copy(channels = listOf(root, child.copy(name = "snapshot $revision"))))
        }
        assertEquals(1, tasks.size)
        val latest = connected.copy(channels = listOf(root, child.copy(name = "snapshot 499")))
        tasks.addLast(Runnable {
            assertEquals(connected, session.state)
            assertNull(session.selectionFence())
            assertEquals(1, tasks.size)
        })

        drain()

        assertEquals(listOf(LiveSessionState(LinkPhase.Connecting), connected, latest), delivered)
        assertNotNull(session.selectionFence())
    }

    @Test
    fun initialIsDeliveredFirstAndSelectionWaitsForAnEqualPendingUpdate() {
        session.connect()
        val events = port.requests.single().events
        events.connected(TestOwner(), connected)
        events.snapshot(connected)

        tasks.removeFirst().run()
        val initial = session.state
        assertEquals(connected, initial)
        assertNull(session.selectionFence())
        val initialFence = checkNotNull(session.deliveredSelectionFence())
        drain()

        assertEquals(connected, session.state)
        assertNotSame(initial, session.state)
        assertSame(initialFence, session.selectionFence())
    }

    @Test
    fun placementFenceChangesBeforeACoalescedMoveAwayAndBackIsDelivered() {
        admit()
        val events = port.requests.single().events
        val original = checkNotNull(session.selectionFence())
        val renamed = connected.copy(channels = listOf(root, child.copy(name = "Renamed room")))
        events.snapshot(renamed)
        assertNull(session.selectionFence())
        drain()
        assertSame(original, session.selectionFence())

        val moved = connected.copy(
            channels = listOf(root.copy(members = listOf(self)), child.copy(members = emptyList())),
        )
        events.snapshot(moved)
        assertNull(session.selectionFence())
        events.snapshot(renamed)
        assertNull(session.selectionFence())
        assertEquals(1, tasks.size)
        assertEquals(renamed, session.state)

        drain()

        assertNotSame(original, checkNotNull(session.selectionFence()))
        assertEquals(listOf(LiveSessionState(LinkPhase.Connecting), connected, renamed, renamed), delivered)
    }

    @Test
    fun cancelsPendingAdmissionImmediatelyAndDisposesLateSuccessAcrossAttempts() {
        session.connect()
        val first = port.requests.single()
        first.events.failed()
        session.disconnect()
        assertEquals(1, first.cancels)
        assertPhase(LinkPhase.Disconnecting)
        drain()
        assertPhase(LinkPhase.Disconnected)
        session.connect()
        val second = port.requests.last()
        val owner = TestOwner()
        second.events.connected(owner, connected)

        val stale = TestOwner()
        first.events.connected(stale, connected)
        assertEquals(1, stale.closes)
        first.events.snapshot(connected.copy(muted = false))
        drain()
        assertEquals(connected, session.state)
        assertEquals(0, owner.closes)
    }

    @Test
    fun closesOwnerTransferredBeforeItsConnectedCallbackReachesUi() {
        session.connect()
        val request = port.requests.single()
        val owner = TestOwner()
        request.events.connected(owner, connected)
        request.events.snapshot(connected.copy(channels = listOf(root, child.copy(name = "pending"))))
        session.disconnect()
        assertEquals(1, request.cancels)
        assertEquals(1, owner.closes)
        assertPhase(LinkPhase.Disconnecting)
        request.events.snapshot(connected)
        assertEquals(1, tasks.size)
        owner.finishClose()
        drain()
        assertPhase(LinkPhase.Disconnected)
        assertFalse(delivered.any { it.phase == LinkPhase.Connected })
    }

    @Test
    fun lifecycleCloseCancelsPendingAdmissionAndPermanentlyFencesCallbacks() {
        session.connect()
        val request = port.requests.single()
        val cancel = checkNotNull(session.disconnectAction())
        session.close()
        cancel()
        assertNull(session.disconnectAction())
        session.close()
        val late = TestOwner()
        request.events.connected(late, connected)
        request.events.failed()
        session.connect()
        drain()
        assertEquals(1, request.cancels)
        assertEquals(1, late.closes)
        assertEquals(1, port.requests.size)
        assertEquals(listOf(LinkPhase.Connecting), delivered.map { it.phase })
        assertEquals(LiveSessionState(LinkPhase.Disconnected), session.state)
    }

    @Test
    fun lifecycleCloseReleasesAnActiveOwnerAndClearsTheSnapshot() {
        val owner = admit()
        port.requests.single().events.snapshot(connected.copy(muted = false))
        session.close()
        session.close()
        owner.finishClose()
        drain()
        assertEquals(1, owner.closes)
        assertEquals(LiveSessionState(LinkPhase.Disconnected), session.state)
        assertEquals(listOf(LinkPhase.Connecting, LinkPhase.Connected), delivered.map { it.phase })
    }

    @Test
    fun rejectsMalformedInitialSnapshotsAndOnlyRetriesOnExplicitConnect() {
        val invalid = listOf(
            LiveSessionState(LinkPhase.Connected, listOf(root, child)),
            connected.copy(phase = LinkPhase.Connecting),
            connected.copy(muted = false),
            connected.copy(channels = emptyList()),
            connected.copy(channels = listOf(child, root)),
            connected.copy(channels = listOf(root, root, child)),
            connected.copy(channels = listOf(root, child.copy(id = 0))),
            connected.copy(channels = listOf(root, child.copy(members = listOf(self.copy(id = -1))))),
            connected.copy(channels = listOf(root.copy(members = listOf(self)), child)),
            connected.copy(channels = listOf(root.copy(members = listOf(self.copy(id = 402))), child)),
        )

        invalid.forEachIndexed { index, snapshot ->
            session.connect()
            val owner = TestOwner()
            port.requests.last().events.connected(owner, snapshot)
            drain()
            assertPhase(LinkPhase.Disconnecting)
            session.connect()
            assertEquals(index + 1, port.requests.size)
            owner.finishClose()
            drain()
            assertEquals(LiveSessionState(LinkPhase.Failed), session.state)
            assertEquals(1, owner.closes)
            assertEquals(index + 1, port.requests.size)
        }
        assertFalse(delivered.any { it.phase == LinkPhase.Connected })
    }

    @Test
    fun unmutedUpdateClosesTheOwnerAndClearsConnectedState() {
        val owner = admit()
        val events = port.requests.single().events
        events.snapshot(connected.copy(muted = false))
        events.snapshot(connected)
        assertNull(session.selectionFence())
        drain()
        assertEquals(1, owner.closes)
        assertEquals(LiveSessionState(LinkPhase.Disconnecting), session.state)
        owner.finishClose()
        drain()
        assertEquals(LiveSessionState(LinkPhase.Failed), session.state)
        assertFalse(delivered.any { it.phase == LinkPhase.Connected && !it.muted })
    }

    @Test
    fun malformedMiddleUpdateCannotBeHiddenWhileUiIsPaused() {
        session.connect()
        val owner = TestOwner()
        val events = port.requests.single().events
        events.connected(owner, connected)
        events.snapshot(connected)
        events.snapshot(connected.copy(channels = listOf(root, child.copy(members = emptyList()))))
        events.snapshot(connected)
        assertEquals(1, tasks.size)

        drain()

        assertEquals(1, owner.closes)
        assertEquals(listOf(LinkPhase.Connecting, LinkPhase.Disconnecting), delivered.map { it.phase })
        owner.finishClose()
        drain()
        assertEquals(LiveSessionState(LinkPhase.Failed), session.state)
    }

    @Test
    fun failureDropsQueuedSnapshotsAndLateUpdatesAcrossReconnect() {
        session.connect()
        val owner = TestOwner()
        val events = port.requests.single().events
        events.connected(owner, connected)
        events.snapshot(connected)
        events.failed()
        events.snapshot(connected)
        assertEquals(1, tasks.size)
        drain()
        assertEquals(1, owner.closes)
        assertFalse(delivered.any { it.phase == LinkPhase.Connected })
        owner.finishClose()
        drain()
        assertPhase(LinkPhase.Failed)

        session.connect()
        val fresh = connected.copy(channels = listOf(root, child.copy(name = "fresh")))
        port.requests.last().events.connected(TestOwner(), fresh)
        events.snapshot(connected)
        events.failed()
        assertEquals(1, tasks.size)
        drain()
        assertEquals(fresh, session.state)
    }

    @Test
    fun admissionFailureCancelsAndLeavesManualRetryAvailable() {
        session.connect()
        port.requests.single().events.failed()
        drain()
        assertEquals(LiveSessionState(LinkPhase.Failed), session.state)
        assertEquals(1, port.requests.single().cancels)
        session.connect()
        assertEquals(2, port.requests.size)
    }

    @Test
    fun redactsNamesAndHandlesFromStrings() {
        for (value in listOf(self, root, child, connected)) {
            assertFalse(value.toString().contains("synthetic"))
            assertFalse(listOf("121", "122", "401").any { value.toString().contains(it) })
        }
    }

    private fun admit(): TestOwner = TestOwner().also { owner ->
        val previousRequests = port.requests.size
        session.connect()
        assertEquals(previousRequests + 1, port.requests.size)
        port.requests.last().events.connected(owner, connected)
        drain()
    }

    private fun assertPhase(expected: LinkPhase) = assertEquals(expected, session.state.phase)

    private fun drain() {
        while (tasks.isNotEmpty()) tasks.removeFirst().run()
    }

    private class TestPort : NativeSessionPort {
        val requests = mutableListOf<Request>()
        var beforeReturning: ((Request) -> Unit)? = null

        override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission =
            Request(events).also {
                requests.add(it)
                beforeReturning?.invoke(it)
            }

        class Request(val events: NativeSessionPort.Events) : NativeSessionPort.Admission {
            var cancels = 0
            override fun cancel() { cancels++ }
            override fun close(onClosed: (CloseResult) -> Unit) {
                cancel()
                onClosed(CloseResult.STOPPED)
            }
        }
    }

    private class TestOwner : NativeSessionPort.Owner {
        var closes = 0
        private var onClosed: ((CloseResult) -> Unit)? = null

        override fun close(onClosed: (CloseResult) -> Unit) {
            closes++
            this.onClosed = onClosed
        }

        fun finishClose() = checkNotNull(onClosed).invoke(CloseResult.STOPPED)
    }
}
