package org.ts6mobile.app

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.End
import uniffi.windows_compat.RetainedAttemptInterface
import uniffi.windows_compat.RetainedUpdate

class RetainedLabRetirementTest {
    private fun journeyDeadline() = System.nanoTime() + MILLISECONDS.toNanos(JourneyTimeoutMillis)

    @Test
    fun failedActivityStopCancelsAttachedReadAndKeepsUnverifiedEnd() {
        val fixture = RetirementHandle(End.UNVERIFIED_RELEASE)
        val attempts = RetainedLabAttempts({ byteArrayOf(7) }) { fixture.input() }
        val phase = attempts.next()
        val events = RetirementEvents()
        val admission = attempts.adapter.port.connectMuted(events)
        val cleanup = RetainedLabCleanup()
        assertTrue(fixture.reading.await(JourneyTimeoutMillis, MILLISECONDS))
        assertEquals(1, events.connections.get())

        val failure = assertThrows(AssertionError::class.java) {
            attempts.retire(cleanup, timeoutMillis = JourneyTimeoutMillis) { error("Synthetic dispatch detail") }
        }
        assertEquals("Stop retained Activity", failure.message)
        assertNull(failure.cause)
        assertEquals(listOf("Verify retained End and disposal"), failure.suppressed.map { it.message })
        assertEquals(LabRetirement.DISPOSED, phase.retired.getNow(null))
        assertFalse(phase.stopped)
        assertCloseResult(NativeSessionPort.CloseResult.UNVERIFIED_RELEASE, admission, cleanup)
        assertEquals(2, fixture.reads.get())
        assertEquals(1, events.connections.get())
        assertEquals(0, events.lateCallbacks.get())
        fixture.assertRetiredOnce()
    }

    private fun assertCloseResult(
        expected: NativeSessionPort.CloseResult,
        admission: NativeSessionPort.Admission,
        cleanup: RetainedLabCleanup,
    ) {
        val closed = java.util.concurrent.CompletableFuture<NativeSessionPort.CloseResult>()
        admission.close { closed.complete(it) }
        assertEquals(expected, cleanup.awaitUntil(closed, journeyDeadline()))
    }

    private class RetirementHandle(private val end: End) : RetainedAttemptInterface {
        val reads = AtomicInteger()
        val reading = CountDownLatch(1)
        private val stopped = CountDownLatch(1)
        private val stops = AtomicInteger()
        private val ends = AtomicInteger()
        private val disposals = AtomicInteger()

        fun input(beforeOpen: () -> Unit = {}): RetainedAdmission.Input = object : RetainedAdmission.Input {
            override fun appendByte(index: Int, value: Byte) = index == 0 && value == 7.toByte()
            override fun openRetained(): RetainedAdmission.Handle {
                beforeOpen()
                return RetainedAdmission.Handle(this@RetirementHandle) { disposals.incrementAndGet() }
            }

            override fun destroy() = Unit
        }

        override fun awaitNext(): RetainedUpdate {
            val read = reads.incrementAndGet()
            if (read > 1) {
                reading.countDown()
                check(stopped.await(JourneyTimeoutMillis, MILLISECONDS))
            }
            return RetainedUpdate(
                read.toULong(),
                uniffi.windows_compat.MutedSnapshot(
                    listOf(uniffi.windows_compat.NamedRoom(1, null, "Synthetic room")),
                    listOf(uniffi.windows_compat.VisibleMember(2, 1, "Synthetic member")),
                    2,
                    1,
                    true,
                ),
            )
        }

        override fun requestStop() {
            stops.incrementAndGet()
            stopped.countDown()
        }

        override fun awaitEnd(): End {
            ends.incrementAndGet()
            return end
        }

        fun assertRetiredOnce() {
            assertEquals(1, stops.get())
            assertEquals(1, ends.get())
            assertEquals(1, disposals.get())
        }
    }

    private class RetirementEvents : NativeSessionPort.Events {
        val connections = AtomicInteger()
        val lateCallbacks = AtomicInteger()

        override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) {
            connections.incrementAndGet()
        }

        override fun snapshot(snapshot: LiveSessionState) {
            lateCallbacks.incrementAndGet()
        }

        override fun failed() {
            lateCallbacks.incrementAndGet()
        }
    }

}
