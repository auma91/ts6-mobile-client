package org.ts6mobile.app

import java.lang.reflect.Proxy
import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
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
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.NamedRoom
import uniffi.windows_compat.VisibleMember

class LabAdmissionTest {
    @Test
    fun projectsDetachedGeneratedRosterAndWipesOwnedRecordBeforeReady() {
        val record = byteArrayOf(1, 2, 3)
        val snapshot = snapshot()
        val native = FakeAttempt(ready = {
            assertArrayEquals(ByteArray(3), record)
            snapshot
        })
        val port = ManualPort(LabAdmission.forTest({ record }) {
            assertSame(record, it)
            assertArrayEquals(byteArrayOf(1, 2, 3), it)
            native.handle
        })
        val events = Events()
        val admission = port.connect(events)

        port.drain()
        snapshot.rooms[1].name = "synthetic changed room"
        snapshot.members[0].channel = 1
        assertEquals(
            LiveSessionState(
                LinkPhase.Connected,
                listOf(
                    LiveChannel(1, null, "synthetic root", emptyList()),
                    LiveChannel(2, 1, "synthetic child", listOf(LiveMember(3, "synthetic listener", true))),
                ),
                muted = true,
            ),
            events.states.single(),
        )
        assertEquals(CloseResult.STOPPED, admission.completed())
        assertEquals(1, native.endReads.get())
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun noRecordSkipsNativeOpenAndRejectedOpenWipesEachFreshRecord() {
        val first = byteArrayOf(1)
        val second = byteArrayOf(2)
        val records = listOf(null, first, second).iterator()
        val opened = mutableListOf<ByteArray>()
        val port = ManualPort(LabAdmission.forTest({ records.next() }) {
            opened.add(it)
            null
        })

        repeat(3) {
            val admission = port.connect()
            port.drain()
            assertEquals(CloseResult.FAILED, admission.completed())
        }
        assertEquals(2, opened.size)
        assertSame(first, opened[0])
        assertSame(second, opened[1])
        assertArrayEquals(ByteArray(1), first)
        assertArrayEquals(ByteArray(1), second)
    }

    @Test
    fun throwingOpenWipesRecordAndBlocksFurtherAttempts() {
        for (failure in listOf(IllegalStateException(), UnsatisfiedLinkError())) {
            val record = byteArrayOf(1, 2)
            var supplies = 0
            val factory = LabAdmission.forTest({
                supplies++
                record
            }) { throw failure }
            val port = ManualPort(factory)
            val failed = port.connect()
            val queued = port.connect()
            port.drain()

            assertArrayEquals(ByteArray(2), record)
            assertEquals(CloseResult.UNVERIFIED_RELEASE, failed.completed())
            assertEquals(CloseResult.UNVERIFIED_RELEASE, queued.completed())
            assertEquals(CloseResult.UNVERIFIED_RELEASE, port.connect().completed())
            assertEquals(1, supplies)
        }
    }

    @Test
    fun missingMuteOrPlacementStopsAndStillReadsEnd() {
        val invalid = listOf<() -> MutedSnapshot?>(
            { null },
            { snapshot().copy(muted = false) },
            { snapshot().copy(channel = 1) },
            { snapshot().copy(local = 0) },
            { snapshot().copy(members = emptyList()) },
            { throw UnsatisfiedLinkError() },
        )
        for (read in invalid) {
            val native = FakeAttempt(ready = read, end = { End.FAILED })
            val events = Events()
            val port = ManualPort(factory(native))
            val admission = port.connect(events)
            port.drain()

            assertTrue(events.states.isEmpty())
            assertEquals(CloseResult.FAILED, admission.completed())
            assertEquals(1, native.stops.get())
            assertEquals(1, native.endReads.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun unverifiedEndFailedReadOrFailedDisposalBlocksQueuedAndLaterOpens() {
        val failures = listOf(
            FakeAttempt(end = { End.UNVERIFIED_RELEASE }),
            FakeAttempt(ready = { null }, end = { error("synthetic missing end") }),
            FakeAttempt(destroy = { error("synthetic disposal failure") }),
        )
        for (native in failures) {
            var opens = 0
            val port = ManualPort(LabAdmission.forTest({ byteArrayOf(1) }) {
                opens++
                native.handle
            })
            val active = port.connect()
            val queued = port.connect()
            port.drain()

            assertEquals(CloseResult.UNVERIFIED_RELEASE, active.completed())
            assertEquals(CloseResult.UNVERIFIED_RELEASE, queued.completed())
            assertEquals(CloseResult.UNVERIFIED_RELEASE, port.connect().completed())
            assertEquals(1, opens)
            assertEquals(1, native.endReads.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun uncertainEndRequestsStopBeforeOneDisposalAndBlocksRetry() {
        val uncertainEnds = listOf<() -> End?>(
            { null },
            { End.UNVERIFIED_RELEASE },
            { error("synthetic end failure") },
            { throw UnsatisfiedLinkError() },
        )
        for (readEnd in uncertainEnds) {
            val calls = mutableListOf<String>()
            val attemptType = AttemptInterface::class.java
            // Model a missing return at the JVM boundary despite the generated non-null type.
            val native = Proxy.newProxyInstance(attemptType.classLoader, arrayOf(attemptType)) { _, method, _ ->
                when (method.name) {
                    "awaitReady" -> snapshot()
                    "awaitEnd" -> {
                        calls.add("end")
                        readEnd()
                    }
                    "requestStop" -> {
                        calls.add("stop")
                        null
                    }
                    else -> error("unexpected synthetic call")
                }
            } as AttemptInterface
            val port = ManualPort(LabAdmission.forTest({ byteArrayOf(1) }) {
                calls.add("open")
                LabAdmission.Handle(native) { calls.add("destroy") }
            })
            val active = port.connect()
            val queued = port.connect()
            port.drain()

            assertEquals(CloseResult.UNVERIFIED_RELEASE, active.completed())
            assertEquals(CloseResult.UNVERIFIED_RELEASE, queued.completed())
            assertEquals(CloseResult.UNVERIFIED_RELEASE, port.connect().completed())
            assertEquals(listOf("open", "end", "stop", "destroy"), calls)
        }
    }

    @Test
    fun cancelDuringOpenOrReadySuppressesLateSuccessAndSerializesNextAttempt() {
        for (cancelDuringOpen in listOf(true, false)) {
            val pending = Gate()
            val native = FakeAttempt(ready = {
                if (!cancelDuringOpen) pending.hold()
                snapshot()
            })
            val next = FakeAttempt()
            val opens = AtomicInteger()
            val factory = LabAdmission.forTest({ byteArrayOf(1) }) {
                if (opens.incrementAndGet() == 1) {
                    if (cancelDuringOpen) pending.hold()
                    native.handle
                } else {
                    assertEquals(1, native.disposals.get())
                    next.handle
                }
            }
            Worker().use { worker ->
                val port = SerializedAdmission(factory, worker.executor)
                val events = Events()
                val old = port.connectMuted(events)
                pending.awaitEntry()

                val result = AtomicReference<CloseResult>()
                old.close(result::set)
                assertNull(result.get())
                assertEquals(if (cancelDuringOpen) 0 else 1, native.stops.get())
                val freshEvents = Events()
                val fresh = port.connectMuted(freshEvents)
                assertEquals(1, opens.get())
                pending.release()
                worker.idle()

                assertTrue(events.states.isEmpty())
                assertEquals(1, freshEvents.states.size)
                assertEquals(1, native.stops.get())
                assertEquals(1, native.endReads.get())
                assertEquals(CloseResult.STOPPED, result.get())
                assertEquals(CloseResult.STOPPED, fresh.completed())
            }
        }
    }

    @Test
    fun stopDuringEndKeepsHandleAliveUntilStopReturns() {
        verifyStopDuringEnd(End.STOPPED, CloseResult.STOPPED)
        verifyStopDuringEnd(End.UNVERIFIED_RELEASE, CloseResult.UNVERIFIED_RELEASE)
    }

    private fun verifyStopDuringEnd(nativeEnd: End, result: CloseResult) {
        val ending = Gate()
        val stopping = Gate()
        val stopFinished = AtomicBoolean()
        val native = FakeAttempt(
            end = {
                ending.hold()
                nativeEnd
            },
            stop = {
                stopping.hold()
                stopFinished.set(true)
            },
            destroy = { assertTrue(stopFinished.get()) },
        )
        val attempt = checkNotNull(factory(native).openMuted())
        Worker().use { retirement ->
            Worker().use { stopper ->
                val end = retirement.executor.submit<CloseResult?> { attempt.awaitEnd() }
                ending.awaitEntry()
                val stop = stopper.executor.submit { attempt.requestStop() }
                stopping.awaitEntry()
                ending.release()
                attempt.requestStop()
                assertThrows(TimeoutException::class.java) { end.get(100, MILLISECONDS) }
                stopping.release()

                stop.get(5, SECONDS)
                assertEquals(result, end.get(5, SECONDS))
                assertEquals(1, native.stops.get())
                assertEquals(1, native.disposals.get())
            }
        }
    }

    @Test
    fun stopDuringAndAfterDisposalDoesNotCallNativeStop() {
        val disposing = Gate()
        val native = FakeAttempt(destroy = disposing::hold)
        val attempt = checkNotNull(factory(native).openMuted())
        Worker().use { worker ->
            val end = worker.executor.submit<CloseResult?> { attempt.awaitEnd() }
            disposing.awaitEntry()
            attempt.requestStop()
            disposing.release()
            assertEquals(CloseResult.STOPPED, end.get(5, SECONDS))
            attempt.requestStop()

            assertEquals(0, native.stops.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun stopFailureIsNonthrowingAndEndStillSuppliesRetirementEvidence() {
        val native = FakeAttempt(end = { End.FAILED }, stop = { throw UnsatisfiedLinkError() })
        val attempt = checkNotNull(factory(native).openMuted())
        attempt.requestStop()
        attempt.requestStop()
        assertEquals(CloseResult.FAILED, attempt.awaitEnd())
        assertEquals(1, native.stops.get())
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun uncertainEndRetriesFailedEarlyStopBeforeDisposal() {
        val calls = mutableListOf<String>()
        val native = FakeAttempt(
            end = {
                calls.add("end")
                End.UNVERIFIED_RELEASE
            },
            stop = {
                calls.add("stop")
                if (calls.size == 1) throw UnsatisfiedLinkError()
            },
            destroy = { calls.add("destroy") },
        )
        val attempt = checkNotNull(factory(native).openMuted())

        attempt.requestStop()
        attempt.requestStop()
        assertEquals(listOf("stop"), calls)
        assertEquals(CloseResult.UNVERIFIED_RELEASE, attempt.awaitEnd())
        attempt.requestStop()

        assertEquals(listOf("stop", "end", "stop", "destroy"), calls)
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun uncertainEndStillDisposesWhenFinalStopThrows() {
        val native = FakeAttempt(
            end = { End.UNVERIFIED_RELEASE },
            stop = { throw UnsatisfiedLinkError() },
        )
        val attempt = checkNotNull(factory(native).openMuted())

        assertEquals(CloseResult.UNVERIFIED_RELEASE, attempt.awaitEnd())
        attempt.requestStop()
        assertEquals(1, native.stops.get())
        assertEquals(1, native.disposals.get())
    }

    private fun factory(native: FakeAttempt) =
        LabAdmission.forTest({ byteArrayOf(1) }) { native.handle }

    private fun NativeSessionPort.Admission.completed(): CloseResult? {
        var result: CloseResult? = null
        close { result = it }
        return result
    }

    private class Events : NativeSessionPort.Events {
        val states = mutableListOf<LiveSessionState>()
        override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) {
            states.add(snapshot)
        }

        override fun snapshot(snapshot: LiveSessionState) = error("unexpected live update")
        override fun failed() = Unit
    }

    private class ManualPort(factory: LabAdmission) {
        private val tasks = ArrayDeque<Runnable>()
        private val port = SerializedAdmission(factory) { tasks.addLast(it) }

        fun connect(events: Events = Events()) = port.connectMuted(events)
        fun drain() = tasks.removeFirst().run()
    }

    private class Worker : AutoCloseable {
        val executor = Executors.newSingleThreadExecutor()

        fun idle() {
            executor.submit {}.get(5, SECONDS)
        }

        override fun close() {
            executor.shutdownNow()
            assertTrue(executor.awaitTermination(5, SECONDS))
        }
    }

    private class Gate {
        private val entered = CountDownLatch(1)
        private val released = CountDownLatch(1)

        fun hold() {
            entered.countDown()
            check(released.await(5, SECONDS))
        }

        fun awaitEntry() = assertTrue(entered.await(5, SECONDS))
        fun release() = released.countDown()
    }

    private class FakeAttempt(
        private val ready: () -> MutedSnapshot? = { snapshot() },
        private val end: () -> End = { End.STOPPED },
        private val stop: () -> Unit = {},
        private val destroy: () -> Unit = {},
    ) : AttemptInterface {
        val stops = AtomicInteger()
        val endReads = AtomicInteger()
        val disposals = AtomicInteger()
        val handle = LabAdmission.Handle(this) {
            disposals.incrementAndGet()
            destroy()
        }

        override fun awaitReady(): MutedSnapshot? = ready()

        override fun awaitEnd(): End {
            endReads.incrementAndGet()
            return end()
        }

        override fun requestStop() {
            stops.incrementAndGet()
            stop()
        }
    }

    private companion object {
        fun snapshot() = MutedSnapshot(
            rooms = listOf(NamedRoom(1, null, "synthetic root"), NamedRoom(2, 1, "synthetic child")),
            members = listOf(VisibleMember(3, 2, "synthetic listener")),
            local = 3,
            channel = 2,
            muted = true,
        )
    }
}
