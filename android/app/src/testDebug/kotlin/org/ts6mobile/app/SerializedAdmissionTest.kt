package org.ts6mobile.app

import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class SerializedAdmissionTest {
    @Test
    fun cancellationDuringOpenWaitsForRetirementAcrossControllerRecreation() {
        val first = NativeAttempt(holdOpen = true)
        val fresh = NativeAttempt()
        Harness(first, fresh).use { harness ->
            val old = harness.controller()
            old.connect()
            first.open.awaitEntry()
            old.close()

            val canceledQueueEntry = harness.controller()
            canceledQueueEntry.connect()
            canceledQueueEntry.close()
            val recreated = harness.controller()
            recreated.connect()
            val overflow = harness.controller()
            overflow.connect()
            harness.drainUi()
            assertEquals(LinkPhase.Connecting, recreated.state.phase)
            assertEquals(LinkPhase.Failed, overflow.state.phase)
            assertEquals(1, harness.opens.get())

            first.open.release()
            first.end.awaitEntry()
            assertTrue(first.stoppedBeforeReady)
            assertEquals(1, harness.opens.get())
            harness.drainUi()
            assertEquals(listOf(LinkPhase.Connecting), old.phases)
            assertEquals(LinkPhase.Connecting, recreated.state.phase)

            first.end.release()
            fresh.end.awaitEntry()
            harness.drainUi()
            assertEquals(muted, recreated.state)
            recreated.disconnect()
            assertTrue(fresh.stops.get() > 0)
            fresh.end.release()
            harness.idle()
            assertEquals(LinkPhase.Disconnected, recreated.state.phase)
            assertEquals(2, harness.opens.get())
            assertEquals(1, first.ready.calls.get())
            assertEquals(1, first.end.calls.get())
        }
    }

    @Test
    fun cancelDuringReadyFencesLateSuccessAndOnlyRetriesOnAnExplicitConnect() {
        val first = NativeAttempt(holdReady = true)
        val retry = NativeAttempt()
        Harness(first, retry).use { harness ->
            val controller = harness.controller()
            controller.connect()
            first.ready.awaitEntry()
            controller.disconnect()
            assertTrue(first.stops.get() > 0)
            assertEquals(LinkPhase.Disconnecting, controller.state.phase)
            controller.connect()
            first.ready.release()
            first.end.awaitEntry()
            harness.drainUi()
            assertEquals(LinkPhase.Disconnecting, controller.state.phase)
            assertFalse(LinkPhase.Connected in controller.phases)

            first.end.release()
            harness.idle()
            assertEquals(LinkPhase.Disconnected, controller.state.phase)
            assertEquals(1, harness.opens.get())
            controller.connect()
            retry.end.awaitEntry()
            harness.drainUi()
            assertEquals(muted, controller.state)
            controller.disconnect()
            retry.end.release()
            harness.idle()
            assertEquals(LinkPhase.Disconnected, controller.state.phase)
            assertEquals(2, harness.opens.get())
        }
    }

    @Test
    fun unverifiedOrMissingEndFailsDisconnectAndPermanentlyRejectsLaterOpens() {
        for (status in listOf(CloseResult.UNVERIFIED_RELEASE, null)) {
            verifyUnprovenRetirement(NativeAttempt(endStatus = { status }), pending = false)
        }
    }

    @Test
    fun retirementExceptionAfterPendingCancelCannotAcknowledgeDisconnect() {
        verifyUnprovenRetirement(
            NativeAttempt(holdReady = true, endStatus = { error("missing evidence") }),
            pending = true,
        )
    }

    private fun verifyUnprovenRetirement(attempt: NativeAttempt, pending: Boolean) {
        Harness(attempt).use { harness ->
            val controller = harness.controller()
            controller.connect()
            if (pending) attempt.ready.awaitEntry() else attempt.end.awaitEntry()
            harness.drainUi()
            assertEquals(if (pending) LinkPhase.Connecting else LinkPhase.Connected, controller.state.phase)
            controller.disconnect()
            assertEquals(LinkPhase.Disconnecting, controller.state.phase)
            assertTrue(attempt.stops.get() > 0)
            val waiting = harness.controller()
            waiting.connect()
            assertEquals(LinkPhase.Connecting, waiting.state.phase)

            attempt.ready.release()
            attempt.end.release()
            harness.idle()
            assertEquals(LinkPhase.Failed, controller.state.phase)
            assertFalse(LinkPhase.Disconnected in controller.phases)
            assertEquals(LinkPhase.Failed, waiting.state.phase)
            assertEquals(1, attempt.end.calls.get())

            val later = harness.controller()
            later.connect()
            harness.idle()
            assertEquals(LinkPhase.Failed, later.state.phase)
            assertEquals(1, harness.opens.get())
        }
    }

    @Test
    fun wrongOrMissingReadyEvidenceStillRequiresWaitingForEnd() {
        val unmuted = NativeAttempt(snapshot = muted.copy(muted = false))
        val missing = NativeAttempt(snapshot = null)
        Harness(unmuted, missing).use { harness ->
            val controller = harness.controller()
            for (attempt in listOf(unmuted, missing)) {
                controller.connect()
                attempt.end.awaitEntry()
                harness.drainUi()
                assertEquals(LinkPhase.Connecting, controller.state.phase)
                assertEquals(1, attempt.ready.calls.get())
                assertEquals(1, attempt.end.calls.get())
                assertTrue(attempt.stops.get() > 0)
                attempt.end.release()
                harness.idle()
                assertEquals(LinkPhase.Failed, controller.state.phase)
            }
            assertFalse(LinkPhase.Connected in controller.phases)
        }
    }

    @Test
    fun unexpectedEndInvalidatesAReadySnapshotStillQueuedForUi() {
        val attempt = NativeAttempt()
        Harness(attempt).use { harness ->
            val controller = harness.controller()
            controller.connect()
            attempt.end.awaitEntry()
            attempt.end.release()
            harness.idle()
            assertEquals(LinkPhase.Failed, controller.state.phase)
            assertFalse(LinkPhase.Connected in controller.phases)
            assertEquals(1, harness.opens.get())
        }
    }

    @Test
    fun verifiedFailedEndReportsFailureDuringDisconnectAndAllowsExplicitRetry() {
        val failed = NativeAttempt(endStatus = { CloseResult.FAILED })
        val retry = NativeAttempt()
        Harness(failed, retry).use { harness ->
            val controller = harness.controller()
            controller.connect()
            failed.end.awaitEntry()
            harness.drainUi()
            assertEquals(LinkPhase.Connected, controller.state.phase)
            controller.disconnect()
            assertEquals(LinkPhase.Disconnecting, controller.state.phase)
            failed.end.release()
            harness.idle()
            assertEquals(LinkPhase.Failed, controller.state.phase)
            assertFalse(LinkPhase.Disconnected in controller.phases)
            assertEquals(1, harness.opens.get())

            controller.connect()
            retry.end.awaitEntry()
            harness.drainUi()
            assertEquals(muted, controller.state)
            assertEquals(2, harness.opens.get())
            controller.disconnect()
            retry.end.release()
            harness.idle()
            assertEquals(LinkPhase.Disconnected, controller.state.phase)
        }
    }

    @Test
    fun nullOpenReportsFailureAndAllowsExplicitRetry() {
        Harness(null, null).use { harness ->
            val controller = harness.controller()
            for (opens in 1..2) {
                controller.connect()
                harness.idle()
                assertEquals(LinkPhase.Failed, controller.state.phase)
                assertEquals(opens, harness.opens.get())
            }
        }
    }

    @Test
    fun throwingOpenWithoutAnAttemptHandleBlocksRetry() {
        val attempt = NativeAttempt(failOpen = true)
        Harness(attempt).use { harness ->
            val controller = harness.controller()
            repeat(2) {
                controller.connect()
                harness.idle()
                assertEquals(LinkPhase.Failed, controller.state.phase)
            }
            assertEquals(1, harness.opens.get())
        }
    }

    private class Harness(vararg attempts: NativeAttempt?) : AutoCloseable {
        private val worker = Executors.newSingleThreadExecutor()
        private val ui = ConcurrentLinkedQueue<Runnable>()
        val opens = AtomicInteger()
        private val port = SerializedAdmission({
            attempts[opens.getAndIncrement()]?.also { it.openMuted() }
        }, worker)

        fun controller() = Controller(port, Executor { ui.add(it) })

        fun drainUi() {
            while (true) {
                val callback = ui.poll() ?: return
                callback.run()
            }
        }

        fun idle() {
            worker.submit {}.get(5, SECONDS)
            drainUi()
        }

        override fun close() {
            worker.shutdownNow()
            assertTrue(worker.awaitTermination(5, SECONDS))
        }
    }

    private class Controller(port: NativeSessionPort, ui: Executor) : AutoCloseable {
        val phases = mutableListOf<LinkPhase>()
        private val session = NativeSession(port, ui) { phases.add(it.phase) }
        val state get() = session.state

        fun connect() = session.connect()
        fun disconnect() = session.disconnect()
        override fun close() = session.close()
    }

    private class NativeAttempt(
        holdOpen: Boolean = false,
        holdReady: Boolean = false,
        private val failOpen: Boolean = false,
        private val snapshot: LiveSessionState? = muted,
        private val endStatus: () -> CloseResult? = { CloseResult.STOPPED },
    ) : SerializedAdmission.Attempt {
        val open = Gate(holdOpen)
        val ready = Gate(holdReady)
        val end = Gate(held = true)
        val stops = AtomicInteger()
        var stoppedBeforeReady = false
            private set

        fun openMuted() {
            open.enter()
            check(!failOpen)
        }

        override fun awaitReady(): LiveSessionState? {
            stoppedBeforeReady = stops.get() > 0
            ready.enter()
            return snapshot
        }

        override fun awaitEnd(): CloseResult? {
            end.enter()
            return endStatus()
        }

        override fun requestStop() {
            stops.incrementAndGet()
        }
    }

    private class Gate(held: Boolean) {
        private val entered = CountDownLatch(1)
        private val released = CountDownLatch(if (held) 1 else 0)
        val calls = AtomicInteger()

        fun enter() {
            calls.incrementAndGet()
            entered.countDown()
            check(released.await(5, SECONDS))
        }

        fun awaitEntry() = assertTrue(entered.await(5, SECONDS))
        fun release() = released.countDown()
    }

    private companion object {
        val muted = LiveSessionState(
            LinkPhase.Connected,
            listOf(LiveChannel(1, null, "Sample room", listOf(LiveMember(1, "Sample listener", true)))),
            muted = true,
        )
    }
}
