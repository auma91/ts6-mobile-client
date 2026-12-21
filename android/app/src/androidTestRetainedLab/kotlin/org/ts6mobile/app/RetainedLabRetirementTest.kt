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
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.End
import uniffi.windows_compat.RetainedAttemptInterface
import uniffi.windows_compat.RetainedUpdate

class RetainedLabRetirementTest {
    @Test
    fun assertionDuringOpenWaitsForOneStopEndAndDisposal() {
        assertRetirement(disposeFails = false)
    }

    @Test
    fun disposalFailureKeepsFirstSanitizedAssertionAndDeniesRelease() {
        assertRetirement(disposeFails = true)
    }

    @Test
    fun unverifiedEndFailsRetirementButDisposalAllowsInputCleanup() {
        assertRetirement(disposeFails = false, end = End.UNVERIFIED_RELEASE)
    }

    @Test
    fun blockedStopSealsRecordStillInClaim() {
        assertBlockedStopSealsDemand(pauseDuringRead = true)
    }

    @Test
    fun blockedStopSealsRecordAlreadyTransferredToInput() {
        assertBlockedStopSealsDemand(pauseDuringRead = false)
    }

    private fun assertBlockedStopSealsDemand(pauseDuringRead: Boolean) {
        val record = byteArrayOf(7)
        val demands = AtomicInteger()
        val claiming = CountDownLatch(1)
        val finishClaim = CountDownLatch(1)
        val allocated = CountDownLatch(1)
        val nativeOpen = CountDownLatch(1)
        val disposed = CountDownLatch(1)
        val stopping = CountDownLatch(1)
        val finishStop = CountDownLatch(1)
        val stopped = CountDownLatch(1)
        val inputsClosed = CountDownLatch(1)
        fun pauseClaim() {
            claiming.countDown()
            check(finishClaim.await(JourneyTimeoutMillis, MILLISECONDS))
        }
        val attempts = RetainedLabAttempts({
            demands.incrementAndGet()
            if (pauseDuringRead) pauseClaim()
            record
        }) {
            allocated.countDown()
            object : RetainedAdmission.Input {
                override fun appendByte(index: Int, value: Byte): Boolean {
                    check(index == 0 && value == 7.toByte())
                    pauseClaim()
                    return true
                }

                override fun openRetained(): RetainedAdmission.Handle? {
                    nativeOpen.countDown()
                    return null
                }

                override fun destroy() = disposed.countDown()
            }
        }
        val phase = attempts.next()
        val admission = attempts.adapter.port.connectMuted(IgnoreEvents)
        val cleanup = RetainedLabCleanup()
        try {
            assertTrue(claiming.await(JourneyTimeoutMillis, MILLISECONDS))
            assertThrows(IllegalStateException::class.java) { attempts.next() }
            val timeout = assertThrows(AssertionError::class.java) {
                attempts.retire(cleanup, timeoutMillis = 0) {
                    stopping.countDown()
                    check(finishStop.await(JourneyTimeoutMillis, MILLISECONDS))
                    admission.close {}
                    stopped.countDown()
                }
            }
            assertEquals("Stop retained Activity (retirement timed out)", timeout.message)
            assertEquals(listOf("Open retained attempt (retirement timed out)"), timeout.suppressed.map { it.message })
            assertTrue(stopping.await(JourneyTimeoutMillis, MILLISECONDS))
            assertFalse(phase.retired.isDone)
            assertNull(attempts.adapter.openMuted())
            attempts.closeInputs(inputsClosed::countDown)
            assertEquals(1L, inputsClosed.count)

            finishClaim.countDown()
            assertEquals(LabRetirement.VERIFIED, cleanup.awaitUntil(phase.retired, journeyDeadline()))
            assertTrue(inputsClosed.await(JourneyTimeoutMillis, MILLISECONDS))
            assertEquals(0, record.single().toInt())
            assertEquals(pauseDuringRead, allocated.count > 0L)
            assertEquals(pauseDuringRead, disposed.count > 0L)
            assertEquals(1L, nativeOpen.count)
            assertNull(attempts.adapter.openMuted())
            assertEquals(1, demands.get())
        } finally {
            finishClaim.countDown()
            finishStop.countDown()
        }
        assertTrue(stopped.await(JourneyTimeoutMillis, MILLISECONDS))
    }

    @Test
    fun unclaimedAttemptCannotStartAfterSeal() {
        val unclaimed = RetainedLabAttempts({ error("Unexpected record read") }) { error("Unexpected allocation") }
        unclaimed.next()
        unclaimed.retire(RetainedLabCleanup()) { error("Unexpected lifecycle Stop") }
        assertNull(unclaimed.adapter.openMuted())
    }

    @Test
    fun preInterruptedRetirementStillRequestsStop() {
        assertRetirement(disposeFails = false, interruptBeforeStop = true)
    }

    @Test
    fun allocationFailureAllowsUnusedRecordCleanup() {
        val record = byteArrayOf(7)
        val attempts = RetainedLabAttempts({ record }) { throw LinkageError("Synthetic allocation detail") }
        val phase = attempts.next()
        val failure = assertThrows(IllegalStateException::class.java) { attempts.adapter.openMuted() }
        assertNull(failure.message)
        assertEquals(0, record.single().toInt())
        assertEquals("Open retained attempt (LinkageError)", phase.rosterFailure())
        attempts.retire(RetainedLabCleanup()) { error("Unexpected lifecycle Stop") }
        var closed = false
        attempts.closeInputs { closed = true }
        assertTrue(closed)
        assertNull(attempts.adapter.openMuted())
    }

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

    private fun assertRetirement(
        disposeFails: Boolean,
        end: End = End.STOPPED,
        interruptBeforeStop: Boolean = false,
    ) {
        val opening = CountDownLatch(1)
        val finishOpen = CountDownLatch(1)
        val order = mutableListOf<String>()
        lateinit var phase: LabAttemptPhases
        val attempts = RetainedLabAttempts({ byteArrayOf(7) }) {
            object : RetainedAdmission.Input {
                override fun appendByte(index: Int, value: Byte) = index == 0 && value == 7.toByte()
                override fun openRetained(): RetainedAdmission.Handle {
                    opening.countDown()
                    check(finishOpen.await(JourneyTimeoutMillis, MILLISECONDS))
                    return RetainedAdmission.Handle(object : RetainedAttemptInterface {
                        override fun awaitNext(): RetainedUpdate? {
                            order.add("Read")
                            return null
                        }
                        override fun requestStop() { order.add("Stop") }
                        override fun awaitEnd(): End {
                            check(!phase.retired.isDone)
                            order.add("End")
                            return end
                        }
                    }) {
                        check(!phase.retired.isDone)
                        order.add("Dispose")
                        if (disposeFails) error("Synthetic disposal detail")
                    }
                }
                override fun destroy() { order.add("Dispose input") }
            }
        }
        phase = attempts.next()
        val admission = attempts.adapter.port.connectMuted(IgnoreEvents)
        val cleanup = RetainedLabCleanup()
        try {
            assertTrue(opening.await(JourneyTimeoutMillis, MILLISECONDS))
            if (interruptBeforeStop) Thread.currentThread().interrupt()
            val first = assertThrows(AssertionError::class.java) {
                AutoCloseable {
                    attempts.retire(cleanup) {
                        assertFalse(Thread.currentThread().isInterrupted)
                        admission.close {}
                        finishOpen.countDown()
                    }
                }.use { retainedPhase("Verify fixture") { throw AssertionError("Synthetic assertion detail") } }
            }
            cleanup.restoreInterrupt()
            assertEquals(interruptBeforeStop, Thread.interrupted())
            assertEquals("Verify fixture", first.message)
            val expected = when {
                disposeFails -> LabRetirement.UNVERIFIED
                end == End.UNVERIFIED_RELEASE -> LabRetirement.DISPOSED
                else -> LabRetirement.VERIFIED
            }
            val suppressed = if (expected == LabRetirement.VERIFIED) {
                emptyList()
            } else {
                listOf("Verify retained End and disposal")
            }
            assertEquals(suppressed, first.suppressed.map { it.message })
            assertEquals(listOf("Dispose input", "Stop", "End", "Dispose"), order)
            assertEquals(expected, phase.retired.getNow(null))
            var closed = false
            attempts.closeInputs { closed = true }
            assertEquals(!disposeFails, closed)
            assertNull(attempts.adapter.openMuted())
            assertThrows(IllegalStateException::class.java) { attempts.next() }
        } finally {
            Thread.interrupted()
            admission.close {}
            finishOpen.countDown()
        }
    }

    private fun journeyDeadline() = System.nanoTime() + MILLISECONDS.toNanos(JourneyTimeoutMillis)

    private object IgnoreEvents : NativeSessionPort.Events {
        override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) = Unit
        override fun snapshot(snapshot: LiveSessionState) = Unit
        override fun failed() = Unit
    }
}
