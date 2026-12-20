package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.NamedRoom
import uniffi.windows_compat.RetainedAttemptInterface
import uniffi.windows_compat.RetainedUpdate
import uniffi.windows_compat.VisibleMember

class RetainedAdmissionTest {
    @Test
    fun projectsMutedRosterAndWaitsForEndBeforeOpeningAFreshAttempt() {
        val ui = LinkedBlockingQueue<Runnable>()
        fun nextUiTask(): Runnable = checkNotNull(ui.poll(5, SECONDS)) { "Expected a session callback" }

        val firstStopped = CountDownLatch(1)
        val awaitingFirstEnd = CountDownLatch(1)
        val releaseFirstEnd = CountDownLatch(1)
        val releaseStaleUpdate = CountDownLatch(1)
        val staleUpdate = update(3uL, 1, "Stale room", "Stale member")
        val firstUpdates = ArrayDeque(listOf(
            update(1uL, 1, "First room", "First member"),
            update(2uL, 1, "Updated room", "Updated member"),
            staleUpdate,
        ))
        val first = FakeAttempt(
            next = {
                firstUpdates.pollFirst()?.also {
                    if (it === staleUpdate) check(releaseStaleUpdate.await(5, SECONDS))
                } ?: run {
                    check(firstStopped.await(5, SECONDS))
                    null
                }
            },
            stop = firstStopped::countDown,
            end = {
                awaitingFirstEnd.countDown()
                check(releaseFirstEnd.await(5, SECONDS))
                End.STOPPED
            },
        )
        val freshStopped = CountDownLatch(1)
        val freshUpdates = ArrayDeque(listOf(update(1uL, 2, "Fresh room", "Fresh member")))
        val fresh = FakeAttempt(
            next = {
                freshUpdates.pollFirst() ?: run {
                    check(freshStopped.await(5, SECONDS))
                    null
                }
            },
            stop = freshStopped::countDown,
        )
        val records = listOf(byteArrayOf(7), byteArrayOf(8))
        val attempts = listOf(first, fresh)
        val supplied = AtomicInteger()
        val allocated = AtomicInteger()
        val inputsDisposed = AtomicInteger()
        val firstDisposalsAtReconnect = AtomicInteger(-1)
        val adapter = RetainedAdmission({
            val index = supplied.getAndIncrement()
            if (index == 1) firstDisposalsAtReconnect.set(first.disposals.get())
            records[index]
        }) {
            val attempt = attempts[allocated.getAndIncrement()]
            object : RetainedAdmission.Input {
                override fun appendByte(index: Int, value: Byte) = true
                override fun openRetained() = attempt.handle
                override fun destroy() { inputsDisposed.incrementAndGet() }
            }
        }

        val original = NativeSession(adapter.port, { ui.add(it) }) {}
        val replacement = NativeSession(adapter.port, { ui.add(it) }) {}
        try {
            assertEquals(0, supplied.get())
            assertEquals(0, allocated.get())
            original.connect()
            assertEquals(LiveSessionState(LinkPhase.Connecting), original.state)
            nextUiTask().run()
            assertEquals(connected(1, "First room", "First member"), original.state)
            nextUiTask().run()
            assertEquals(connected(1, "Updated room", "Updated member"), original.state)
            releaseStaleUpdate.countDown()
            val staleDelivery = nextUiTask()

            original.disconnect()
            assertEquals(1, first.stopCalls.get())
            assertEquals(LiveSessionState(LinkPhase.Disconnecting), original.state)
            assertTrue(awaitingFirstEnd.await(5, SECONDS))
            assertEquals(0, first.disposals.get())

            // A recreated activity uses a fresh controller with the same application port.
            original.close()
            assertEquals(LiveSessionState(LinkPhase.Disconnected), replacement.state)
            replacement.connect()
            assertEquals(LiveSessionState(LinkPhase.Connecting), replacement.state)
            assertEquals(1, supplied.get())
            releaseFirstEnd.countDown()
            nextUiTask().run() // Close acknowledgement for the retired controller.
            assertEquals(LiveSessionState(LinkPhase.Disconnected), original.state)
            assertEquals(LiveSessionState(LinkPhase.Connecting), replacement.state)
            nextUiTask().run()
            assertEquals(1, firstDisposalsAtReconnect.get())
            assertEquals(connected(2, "Fresh room", "Fresh member"), replacement.state)
            staleDelivery.run()
            assertEquals(LiveSessionState(LinkPhase.Disconnected), original.state)
            assertEquals(connected(2, "Fresh room", "Fresh member"), replacement.state)

            replacement.disconnect()
            assertEquals(1, fresh.stopCalls.get())
            assertEquals(LiveSessionState(LinkPhase.Disconnecting), replacement.state)
            nextUiTask().run()
            assertEquals(LiveSessionState(LinkPhase.Disconnected), replacement.state)
            assertEquals(2, supplied.get())
            assertEquals(2, allocated.get())
            assertEquals(2, inputsDisposed.get())
            records.forEach { assertArrayEquals(ByteArray(1), it) }
            attempts.forEach {
                assertEquals(1, it.stopCalls.get())
                assertEquals(1, it.endCalls.get())
                assertEquals(1, it.disposals.get())
            }
        } finally {
            try {
                original.close()
                replacement.close()
            } finally {
                releaseStaleUpdate.countDown()
                firstStopped.countDown()
                freshStopped.countDown()
                releaseFirstEnd.countDown()
            }
        }
    }

    private fun update(revision: ULong, roomId: Long, room: String, member: String) = RetainedUpdate(
        revision,
        MutedSnapshot(listOf(NamedRoom(roomId, null, room)), listOf(VisibleMember(3, roomId, member)), 3, roomId, true),
    )

    private fun connected(roomId: Long, room: String, member: String) = LiveSessionState(
        LinkPhase.Connected,
        listOf(LiveChannel(roomId, null, room, listOf(LiveMember(3, member, self = true)))),
        muted = true,
    )

    @Test
    fun copiesGeneratedUpdatesAndKeepsUnsignedRevisions() {
        val rooms = mutableListOf(NamedRoom(1, null, "synthetic root"), NamedRoom(2, 1, "synthetic child"))
        val members = mutableListOf(VisibleMember(3, 2, "synthetic listener"))
        val snapshot = MutedSnapshot(rooms, members, 3, 2, true)
        val updates = ArrayDeque(listOf(RetainedUpdate(1uL, snapshot), RetainedUpdate(ULong.MAX_VALUE, snapshot)))
        val native = FakeAttempt(next = updates::pollFirst)
        val attempt = checkNotNull(adapter(byteArrayOf(7), native).openMuted())
        val first = checkNotNull(attempt.nextRoster())
        rooms[1].name = "synthetic updated child"
        members[0].channel = 1
        val second = checkNotNull(attempt.nextRoster())
        rooms.clear()
        members.clear()

        assertEquals(1uL, first.revision)
        assertEquals(ULong.MAX_VALUE, second.revision)
        assertEquals(
            MutedRoster(
                listOf(MutedRoster.Room(1, null, "synthetic root"), MutedRoster.Room(2, 1, "synthetic child")),
                listOf(MutedRoster.Member(3, 2, "synthetic listener")), 3, 2, true,
            ),
            first.roster,
        )
        assertEquals("synthetic updated child", second.roster.rooms[1].name)
        assertEquals(1L, second.roster.members.single().channel)
        assertThrows(UnsupportedOperationException::class.java) { (first.roster.rooms as MutableList<*>).clear() }
        assertThrows(UnsupportedOperationException::class.java) { (first.roster.members as MutableList<*>).clear() }
        assertNull(attempt.nextRoster())
        assertEquals(CloseResult.STOPPED, attempt.awaitEnd())
    }

    @Test
    fun wipesFreshInputOnRejectionOrBindingFailure() {
        for (point in listOf("allocate", "append", "open")) {
            for (throwsOnRejection in listOf(false, true)) {
                val record = byteArrayOf(7, 8)
                var destroys = 0
                fun reject(): Nothing? {
                    if (throwsOnRejection) throw UnsatisfiedLinkError()
                    return null
                }
                val adapter = RetainedAdmission({ record }) { size ->
                    assertEquals(2, size)
                    if (point == "allocate") reject() else {
                        object : RetainedAdmission.Input {
                            override fun appendByte(index: Int, value: Byte): Boolean {
                                assertEquals((7 + index).toByte(), value)
                                if (point == "append") reject()
                                return point != "append"
                            }

                            override fun openRetained(): RetainedAdmission.Handle? {
                                assertEquals("open", point)
                                return reject()
                            }

                            override fun destroy() {
                                destroys++
                                assertArrayEquals(ByteArray(2), record)
                            }
                        }
                    }
                }
                if (throwsOnRejection) {
                    assertThrows(IllegalStateException::class.java) { adapter.openMuted() }
                } else {
                    assertNull(adapter.openMuted())
                }
                assertEquals(if (point == "allocate") 0 else 1, destroys)
                assertArrayEquals(ByteArray(2), record)
            }
        }
    }

    @Test
    fun inputDisposalFailureRetiresOpenedAttemptBeforeThrowing() {
        val calls = mutableListOf<String>()
        val native = FakeAttempt(
            stop = { calls.add("stop") },
            end = {
                calls.add("end")
                End.STOPPED
            },
            destroy = { calls.add("attempt destroy") },
        )
        val adapter = adapter(byteArrayOf(7), native) {
            calls.add("input destroy")
            throw UnsatisfiedLinkError()
        }

        assertThrows(IllegalStateException::class.java) { adapter.openMuted() }
        assertEquals(listOf("input destroy", "stop", "end", "attempt destroy"), calls)
    }

    @Test
    fun stopIsIndependentOfBlockedRosterRead() = withWorkers { workers ->
        val reading = CountDownLatch(1)
        val stopped = CountDownLatch(1)
        val native = FakeAttempt(
            next = {
                reading.countDown()
                check(stopped.await(5, SECONDS))
                null
            },
            stop = stopped::countDown,
        )
        val attempt = checkNotNull(adapter(byteArrayOf(7), native).openMuted())
        val read = workers.submit<SerializedAdmission.RosterUpdate?> { attempt.nextRoster() }
        assertTrue(reading.await(5, SECONDS))
        workers.submit { repeat(2) { attempt.requestStop() } }.get(5, SECONDS)
        assertNull(read.get(5, SECONDS))
        assertEquals(CloseResult.STOPPED, attempt.awaitEnd())
        assertEquals(1, native.stopCalls.get())
    }

    @Test
    fun oneUiStopRetriesTransientFailureWhileRosterReadIsBlocked() {
        val reading = CountDownLatch(1)
        val stopped = CountDownLatch(1)
        val stopCalls = AtomicInteger()
        val native = FakeAttempt(
            next = {
                reading.countDown()
                check(stopped.await(5, SECONDS))
                null
            },
            stop = {
                if (stopCalls.incrementAndGet() == 1) throw UnsatisfiedLinkError()
                stopped.countDown()
            },
        )
        val ui = CompletableFuture<Runnable>()
        val session = NativeSession(adapter(byteArrayOf(7), native).port, { ui.complete(it) }) {}
        val disconnected = session.state
        try {
            session.connect()
            assertTrue(reading.await(5, SECONDS))
            session.disconnect()
            assertEquals(2, native.stopCalls.get())
            ui.get(5, SECONDS).run()
            assertEquals(disconnected, session.state)
            assertEquals(1, native.endCalls.get())
            assertEquals(1, native.disposals.get())
        } finally {
            stopped.countDown()
            session.close()
        }
    }

    @Test
    fun laterStopStillWakesReadAfterInitialStopAndRetryFail() = withWorkers { workers ->
        val reading = CountDownLatch(1)
        val stopped = CountDownLatch(1)
        val stopCalls = AtomicInteger()
        val native = FakeAttempt(
            next = {
                reading.countDown()
                check(stopped.await(5, SECONDS))
                null
            },
            stop = {
                if (stopCalls.incrementAndGet() <= 2) error("synthetic stop failure")
                stopped.countDown()
            },
        )
        val attempt = checkNotNull(adapter(byteArrayOf(7), native).openMuted())
        val read = workers.submit<SerializedAdmission.RosterUpdate?> { attempt.nextRoster() }
        assertTrue(reading.await(5, SECONDS))
        attempt.requestStop()
        assertEquals(2, native.stopCalls.get())
        assertEquals(1L, stopped.count)
        attempt.requestStop()
        assertNull(read.get(5, SECONDS))
        attempt.requestStop()
        assertEquals(CloseResult.STOPPED, attempt.awaitEnd())
        attempt.requestStop()
        assertEquals(CloseResult.STOPPED, attempt.awaitEnd())
        assertEquals(3, native.stopCalls.get())
        assertEquals(1, native.endCalls.get())
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun repeatedStopFailuresShareOneBudgetWithUnverifiedEnd() {
        for (explicitStops in listOf(1, 5)) {
            val native = FakeAttempt(stop = { error("synthetic stop failure") }, end = { End.UNVERIFIED_RELEASE })
            val attempt = checkNotNull(adapter(byteArrayOf(7), native).openMuted())

            repeat(explicitStops) { attempt.requestStop() }
            assertEquals(if (explicitStops == 1) 2 else 3, native.stopCalls.get())
            assertEquals(CloseResult.UNVERIFIED_RELEASE, attempt.awaitEnd())
            attempt.requestStop()
            assertEquals(CloseResult.UNVERIFIED_RELEASE, attempt.awaitEnd())
            assertEquals(3, native.stopCalls.get())
            assertEquals(1, native.endCalls.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun stopIsIndependentOfEndAndDisposalWaitsForIt() = withWorkers { workers ->
        val ending = CountDownLatch(1)
        val stopping = CountDownLatch(1)
        val finishStop = CountDownLatch(1)
        val stopFinished = CountDownLatch(1)
        val native = FakeAttempt(
            end = {
                ending.countDown()
                check(stopping.await(5, SECONDS))
                End.FAILED
            },
            stop = {
                stopping.countDown()
                check(finishStop.await(5, SECONDS))
                stopFinished.countDown()
            },
            destroy = { assertEquals(0L, stopFinished.count) },
        )
        val attempt = checkNotNull(adapter(byteArrayOf(7), native).openMuted())
        val end = workers.submit<CloseResult?> { attempt.awaitEnd() }
        assertTrue(ending.await(5, SECONDS))
        val stop = workers.submit { attempt.requestStop() }
        assertTrue(stopping.await(5, SECONDS))
        workers.submit { attempt.requestStop() }.get(5, SECONDS)
        finishStop.countDown()

        stop.get(5, SECONDS)
        assertEquals(CloseResult.FAILED, end.get(5, SECONDS))
        attempt.requestStop()
        assertEquals(CloseResult.FAILED, attempt.awaitEnd())
        assertNull(attempt.nextRoster())
        assertEquals(1, native.stopCalls.get())
        assertEquals(1, native.endCalls.get())
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun uncertainEndOrDisposalBlocksFurtherAdmission() {
        val failures = listOf(
            FakeAttempt(end = { End.UNVERIFIED_RELEASE }),
            FakeAttempt(end = { throw UnsatisfiedLinkError() }),
            FakeAttempt(destroy = { error("synthetic disposal failure") }),
        )
        for (native in failures) {
            val binding = adapter(byteArrayOf(7), native)
            val port = binding.port
            val readFinished = CountDownLatch(1)
            val events = object : NativeSessionPort.Events {
                override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) = error("unexpected roster")
                override fun snapshot(snapshot: LiveSessionState) = error("unexpected roster")
                override fun failed() = readFinished.countDown()
            }
            val active = port.connectMuted(events)
            assertTrue(readFinished.await(5, SECONDS))
            val closed = CompletableFuture<CloseResult>()
            active.close { closed.complete(it) }
            assertEquals(CloseResult.UNVERIFIED_RELEASE, closed.get(5, SECONDS))

            assertSame(port, binding.port)
            val rejected = CompletableFuture<CloseResult>()
            port.connectMuted(events).close { rejected.complete(it) }
            assertEquals(CloseResult.UNVERIFIED_RELEASE, rejected.get(5, SECONDS))
            assertEquals(1, native.endCalls.get())
            assertEquals(1, native.disposals.get())
        }
    }

    private fun adapter(record: ByteArray, native: FakeAttempt, destroyInput: () -> Unit = {}) =
        RetainedAdmission({ record }) {
            object : RetainedAdmission.Input {
                override fun appendByte(index: Int, value: Byte) = true
                override fun openRetained() = native.handle
                override fun destroy() {
                    assertArrayEquals(ByteArray(1), record)
                    destroyInput()
                }
            }
        }

    private fun withWorkers(block: (ExecutorService) -> Unit) {
        val workers = Executors.newFixedThreadPool(3)
        try {
            block(workers)
        } finally {
            workers.shutdownNow()
            assertTrue(workers.awaitTermination(5, SECONDS))
        }
    }

    private class FakeAttempt(
        private val next: () -> RetainedUpdate? = { null },
        private val stop: () -> Unit = {},
        private val end: () -> End = { End.STOPPED },
        destroy: () -> Unit = {},
    ) : RetainedAttemptInterface {
        val stopCalls = AtomicInteger()
        val endCalls = AtomicInteger()
        val disposals = AtomicInteger()
        val handle = RetainedAdmission.Handle(this) {
            disposals.incrementAndGet()
            destroy()
        }

        override fun awaitNext(): RetainedUpdate? = next()

        override fun requestStop() {
            stopCalls.incrementAndGet()
            stop()
        }

        override fun awaitEnd(): End {
            endCalls.incrementAndGet()
            return end()
        }
    }
}
