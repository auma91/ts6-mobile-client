package org.ts6mobile.app

import android.app.Application
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.ComposeTestRule
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithText
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Rule
import org.junit.Test
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.NamedRoom
import uniffi.windows_compat.RetainedAttemptInterface
import uniffi.windows_compat.RetainedUpdate
import uniffi.windows_compat.VisibleMember
import uniffi.windows_compat.newLocalInput

class RetainedActivityTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test(timeout = 5_000L)
    fun offlineRetainedBindingRejectsInvalidRoute() {
        // Both Android ABI routes require an ASCII header. A leading NUL matches neither.
        val bytes = byteArrayOf(0, 10)
        try {
            val input = retainedPhase("Allocate synthetic retained input") {
                checkNotNull(newLocalInput(bytes.size))
            }
            AutoCloseable { retainedPhase("Dispose synthetic retained input", input::destroy) }.use {
                retainedPhase("Append synthetic retained bytes") {
                    for (index in bytes.indices) {
                        check(input.appendByte(index, bytes[index]))
                    }
                }
                val unexpected = retainedPhase("Open synthetic retained input") { input.openRetained() }
                if (unexpected != null) {
                    retainedPhase("Dispose unexpected retained attempt", unexpected::destroy)
                    throw AssertionError("Reject synthetic retained route")
                }
            }
        } finally {
            bytes.fill(0)
        }
    }

    @Test
    fun offlineMutedReconnect() {
        retainedPhase("Load retained binding") {
            newLocalInput(0)?.let {
                it.destroy()
                throw AssertionError()
            }
        }

        val fixture = OfflineAdmission(compose)
        try {
            driveMutedJourney(
                compose,
                fixture::install,
                beforeConnect = fixture::verifyIdle,
                connected = fixture::verifyRoster,
                stopping = fixture::verifyStopPending,
                stopped = { fixture.verifyIdle(it + 1) },
            )
        } finally {
            fixture.releaseEnds()
        }
    }
}

private class OfflineAdmission(private val compose: ComposeTestRule) {
    private val attempts = listOf(
        FakeAttempt("First synthetic room", "First synthetic listener", lateUpdate = true),
        FakeAttempt("Second synthetic room", "Second synthetic listener"),
    )
    private val lateLabels = listOf(LateRoom, LateListener)
    private val supplied = AtomicInteger()
    private val allocated = AtomicInteger()
    private val opened = AtomicInteger()
    private val inputsDisposed = AtomicInteger()

    private val adapter = RetainedAdmission({
        attempts.getOrNull(supplied.getAndIncrement())?.let { byteArrayOf(7) }
    }) { size ->
        check(size == 1)
        val attempt = attempts[allocated.getAndIncrement()]
        object : RetainedAdmission.Input {
            override fun appendByte(index: Int, value: Byte) = index == 0 && value == 7.toByte()

            override fun openRetained(): RetainedAdmission.Handle {
                opened.incrementAndGet()
                return attempt.handle
            }

            override fun destroy() {
                inputsDisposed.incrementAndGet()
            }
        }
    }

    fun install(application: Application): AutoCloseable = RetainedSessionStartup.install(application, adapter)

    fun verifyIdle(completed: Int) {
        check(supplied.get() == completed && allocated.get() == completed)
        check(opened.get() == completed && inputsDisposed.get() == completed)
        attempts.forEachIndexed { index, attempt ->
            val expected = if (index < completed) 1 else 0
            check(attempt.stopCalls.get() == expected)
            check(attempt.endCalls.get() == expected)
            check(attempt.disposals.get() == expected)
        }
        val labels = attempts.flatMap { listOf(it.room, it.listener) } + lateLabels
        compose.assertRosterHidden(*labels.toTypedArray())
    }

    fun verifyRoster(cycle: Int) {
        val attempt = attempts[cycle]
        check(attempt.readingAfterRoster.await(JourneyTimeoutMillis, MILLISECONDS))
        check(opened.get() == cycle + 1 && inputsDisposed.get() == cycle + 1)
        check(attempt.stopCalls.get() == 0 && attempt.endCalls.get() == 0 && attempt.disposals.get() == 0)
        val stale = attempts.take(cycle).flatMap { listOf(it.room, it.listener) } + lateLabels
        compose.assertRosterRowsDisplayed(attempt.room, attempt.listener, *stale.toTypedArray())
    }

    fun verifyStopPending(cycle: Int) {
        val attempt = attempts[cycle]
        check(attempt.awaitingEnd.await(JourneyTimeoutMillis, MILLISECONDS))
        check(attempt.stopCalls.get() == 1 && attempt.endCalls.get() == 1 && attempt.disposals.get() == 0)
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()
        compose.assertRosterHidden(attempt.room, attempt.listener, LateRoom, LateListener)
        attempt.finishEnd.countDown()
    }

    fun releaseEnds() {
        attempts.forEach { it.finishEnd.countDown() }
    }
}

private const val LateRoom = "Late synthetic room"
private const val LateListener = "Late synthetic listener"

private class FakeAttempt(val room: String, val listener: String, private val lateUpdate: Boolean = false) :
    RetainedAttemptInterface {
    val readingAfterRoster = CountDownLatch(1)
    val awaitingEnd = CountDownLatch(1)
    val finishEnd = CountDownLatch(1)
    val stopCalls = AtomicInteger()
    val endCalls = AtomicInteger()
    val disposals = AtomicInteger()
    val handle = RetainedAdmission.Handle(this) { disposals.incrementAndGet() }

    private val stopped = CountDownLatch(1)
    private var reads = 0

    override fun awaitNext(): RetainedUpdate? = when (reads++) {
        0 -> update(1uL, room, listener)
        1 -> {
            readingAfterRoster.countDown()
            check(stopped.await(JourneyTimeoutMillis, MILLISECONDS))
            if (lateUpdate) update(2uL, LateRoom, LateListener) else null
        }
        else -> null
    }

    override fun requestStop() {
        stopCalls.incrementAndGet()
        stopped.countDown()
    }

    override fun awaitEnd(): End {
        endCalls.incrementAndGet()
        awaitingEnd.countDown()
        check(finishEnd.await(JourneyTimeoutMillis, MILLISECONDS))
        return End.STOPPED
    }

    private fun update(revision: ULong, roomName: String, memberName: String) = RetainedUpdate(
        revision,
        MutedSnapshot(
            listOf(NamedRoom(1, null, roomName)),
            listOf(VisibleMember(3, 1, memberName)),
            3,
            1,
            true,
        ),
    )
}
