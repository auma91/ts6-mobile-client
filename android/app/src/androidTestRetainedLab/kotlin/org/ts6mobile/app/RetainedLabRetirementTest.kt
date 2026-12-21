package org.ts6mobile.app

import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.End
import uniffi.windows_compat.RetainedAttemptInterface
import uniffi.windows_compat.RetainedUpdate

class RetainedLabRetirementTest {
    @Test
    fun restoresInterruptOnEntryAndDuringWait() {
        for (interruptOnEntry in listOf(false, true)) {
            val cleanup = RetainedLabCleanup()
            var waits = 0
            val retired = object : CompletableFuture<Unit>() {
                override fun get(timeout: Long, unit: TimeUnit) {
                    assertFalse(Thread.currentThread().isInterrupted)
                    if (++waits == 1 && !interruptOnEntry) throw InterruptedException("Synthetic wait interruption")
                    complete(Unit)
                }
            }
            try {
                if (interruptOnEntry) {
                    val failure = assertThrows(AssertionError::class.java) {
                        retainedPhase("Verify fixture") {
                            throw IllegalStateException("Synthetic wrapper", InterruptedException("Synthetic interruption"))
                        }
                    }
                    assertEquals("Verify fixture", failure.message)
                    assertNull(failure.cause)
                    assertTrue(Thread.currentThread().isInterrupted)
                }
                assertEquals(Unit, cleanup.awaitUntil(retired, journeyDeadline()))
                assertEquals(if (interruptOnEntry) 1 else 2, waits)
                assertFalse(Thread.currentThread().isInterrupted)
                cleanup.restoreInterrupt()
                assertTrue(Thread.currentThread().isInterrupted)
            } finally {
                Thread.interrupted()
            }
        }
    }

    private fun journeyDeadline() = System.nanoTime() + MILLISECONDS.toNanos(JourneyTimeoutMillis)

    @Test
    fun failedActivityStopInvalidatesRosterQueuedInNativeSession() {
        val fixture = RetirementHandle(End.STOPPED)
        val attempts = RetainedLabAttempts({ byteArrayOf(7) }) { fixture.input() }
        val phase = attempts.next()
        val ui = java.util.concurrent.LinkedBlockingQueue<Runnable>()
        val delivered = mutableListOf<LiveSessionState>()
        val notifying = CountDownLatch(1)
        val finishNotification = CountDownLatch(1)
        val notified = CountDownLatch(1)
        val stopping = CountDownLatch(1)
        val failStop = CountDownLatch(1)
        val retirement = java.util.concurrent.CompletableFuture<Result<Unit>>()
        val port = object : NativeSessionPort {
            override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission =
                attempts.adapter.port.connectMuted(object : NativeSessionPort.Events by events {
                    override fun failed() {
                        notifying.countDown()
                        check(finishNotification.await(JourneyTimeoutMillis, MILLISECONDS))
                        events.failed()
                        notified.countDown()
                    }
                })
        }

        NativeSession(port, { ui.add(it) }) { delivered.add(it) }.use { session ->
            session.connect()
            val deliverRoster = checkNotNull(ui.poll(JourneyTimeoutMillis, MILLISECONDS))
            assertTrue(fixture.reading.await(JourneyTimeoutMillis, MILLISECONDS))
            assertEquals(LinkPhase.Connecting, session.state.phase)

            Thread({
                val result = runCatching {
                    attempts.retire(RetainedLabCleanup(), timeoutMillis = JourneyTimeoutMillis) {
                        stopping.countDown()
                        check(failStop.await(JourneyTimeoutMillis, MILLISECONDS))
                        error("Synthetic dispatch detail")
                    }
                }
                retirement.complete(result)
            }, "retained-lab-test-retire").apply { isDaemon = true }.start()

            try {
                assertTrue(notifying.await(JourneyTimeoutMillis, MILLISECONDS))
                assertFalse(retirement.isDone)
                deliverRoster.run()
                assertEquals(LinkPhase.Disconnecting, session.state.phase)

                assertTrue(stopping.await(JourneyTimeoutMillis, MILLISECONDS))
                failStop.countDown()
                val result = retirement.get(JourneyTimeoutMillis, MILLISECONDS)
                val failure = assertThrows(AssertionError::class.java) { result.getOrThrow() }
                assertEquals("Stop retained Activity", failure.message)
                assertTrue(failure.suppressed.isEmpty())
                assertEquals(LabRetirement.VERIFIED, phase.retired.getNow(null))

                checkNotNull(ui.poll(JourneyTimeoutMillis, MILLISECONDS)).run()
                assertEquals(
                    listOf(LinkPhase.Connecting, LinkPhase.Disconnecting, LinkPhase.Failed),
                    delivered.map { it.phase },
                )
                assertTrue(delivered.all { it.channels.isEmpty() })
                fixture.assertRetiredOnce()

                var inputsClosed = 0
                attempts.closeInputs { inputsClosed++ }
                assertEquals(1, inputsClosed)
            } finally {
                failStop.countDown()
                finishNotification.countDown()
            }
            assertTrue(notified.await(JourneyTimeoutMillis, MILLISECONDS))
            assertTrue(ui.isEmpty())
        }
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

}
