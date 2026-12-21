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
}
