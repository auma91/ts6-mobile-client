package org.ts6mobile.app

import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.app.SerializedAdmission.RosterUpdate
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveSessionState

class SerializedAdmissionRetainedTest {
    @Test
    fun publishesInitialAndNewerUnsignedRevisionsInOrder() {
        val attempt = RetainedAttempt()
        Harness(attempt).use { harness ->
            val events = RecordingEvents()
            val admission = harness.port.connectMuted(events)
            assertNotSame(Thread.currentThread(), attempt.awaitRead())

            val moved = roster.copy(
                members = listOf(self.copy(channel = otherRoom.id)),
                channel = otherRoom.id,
            )
            val occupied = moved.copy(members = moved.members + MutedRoster.Member(11, room.id, "Sample peer"))
            attempt.send(RosterUpdate(0uL, roster))
            attempt.awaitRead()
            attempt.send(RosterUpdate(Long.MAX_VALUE.toULong() + 1uL, moved))
            attempt.awaitRead()
            attempt.send(RosterUpdate(ULong.MAX_VALUE, occupied))
            attempt.awaitRead()

            val healthy = listOf(
                Event.Connected(admission, project(roster)),
                Event.Snapshot(project(moved)),
                Event.Snapshot(project(occupied)),
            )
            assertEquals(healthy, events.received())
            attempt.send(null)
            attempt.awaitEndEntry()
            assertEquals(healthy + Event.Failed, events.received())
            assertEquals(0, attempt.stops.get())
            attempt.releaseEnd()
            harness.idle()
            assertEquals(healthy + Event.Failed, events.received())
        }
    }

    @Test
    fun rejectsStaleDuplicateOrInvalidRosterAndStopsReading() {
        val revision = Long.MAX_VALUE.toULong() + 1uL
        val invalid = listOf(
            RosterUpdate(revision - 1uL, roster),
            RosterUpdate(revision, roster),
            RosterUpdate(revision + 1uL, roster.copy(rooms = roster.rooms + room)),
            RosterUpdate(revision + 1uL, roster.copy(members = emptyList())),
            RosterUpdate(revision + 1uL, roster.copy(local = 11, members = listOf(self.copy(id = 11)))),
            RosterUpdate(revision + 1uL, roster.copy(muted = false)),
        )
        for (update in invalid) {
            val attempt = RetainedAttempt()
            Harness(attempt).use { harness ->
                val events = RecordingEvents()
                val admission = harness.port.connectMuted(events)
                attempt.awaitRead()
                attempt.send(RosterUpdate(revision, roster))
                attempt.awaitRead()
                attempt.send(update)
                attempt.send(RosterUpdate(ULong.MAX_VALUE, roster))
                attempt.awaitEndEntry()

                val connected = Event.Connected(admission, project(roster))
                assertEquals(1, attempt.stops.get())
                assertEquals(listOf(connected, Event.Failed), events.received())
                attempt.releaseEnd()
                harness.idle()
                assertEquals(listOf(connected, Event.Failed), events.received())
                val outcomes = mutableListOf<CloseResult>()
                admission.close { outcomes.add(it) }
                assertEquals(listOf(CloseResult.FAILED), outcomes)
            }
        }
    }

    @Test
    fun invalidFirstRosterNeverTransfersOwnership() {
        val attempt = RetainedAttempt()
        Harness(attempt).use { harness ->
            val events = RecordingEvents()
            harness.port.connectMuted(events)
            attempt.awaitRead()
            attempt.send(RosterUpdate(0uL, roster.copy(muted = false)))
            attempt.awaitEndEntry()
            assertEquals(1, attempt.stops.get())
            assertEquals(listOf(Event.Failed), events.received())
            attempt.releaseEnd()
            harness.idle()
            assertEquals(listOf(Event.Failed), events.received())
        }
    }

    @Test
    fun readFailureClearsConnectedRosterBeforeEnd() {
        val attempt = RetainedAttempt()
        Harness(attempt).use { harness ->
            val ui = ConcurrentLinkedQueue<Runnable>()
            fun drainUi() {
                while (true) {
                    val task = ui.poll() ?: return
                    task.run()
                }
            }

            val session = NativeSession(harness.port, Executor { ui.add(it) }) {}
            session.connect()
            attempt.awaitRead()
            attempt.send(RosterUpdate(0uL, roster))
            attempt.awaitRead()
            drainUi()
            assertEquals(project(roster), session.state)

            attempt.failRead()
            attempt.awaitEndEntry()
            assertEquals(1, attempt.stops.get())
            drainUi()
            assertEquals(LiveSessionState(LinkPhase.Disconnecting), session.state)

            attempt.releaseEnd()
            harness.idle()
            drainUi()
            assertEquals(LiveSessionState(LinkPhase.Failed), session.state)
        }
    }

    @Test
    fun stopDuringReadDropsLateUpdateAndWaitsForEndBeforeOpeningReplacement() {
        val first = RetainedAttempt()
        val replacement = RetainedAttempt()
        Harness(first, replacement).use { harness ->
            val firstEvents = RecordingEvents()
            val firstAdmission = harness.port.connectMuted(firstEvents)
            first.awaitRead()
            first.send(RosterUpdate(ULong.MAX_VALUE - 1uL, roster))
            first.awaitRead()
            val outcomes = ConcurrentLinkedQueue<CloseResult>()
            firstAdmission.cancel()
            firstAdmission.close { outcomes.add(it) }
            assertEquals(1, first.stops.get())

            val freshEvents = RecordingEvents()
            val freshAdmission = harness.port.connectMuted(freshEvents)
            assertEquals(1, harness.opens.get())
            first.send(RosterUpdate(ULong.MAX_VALUE, roster))
            first.awaitEndEntry()
            assertEquals(1, harness.opens.get())
            assertTrue(outcomes.isEmpty())
            val connected = Event.Connected(firstAdmission, project(roster))
            assertEquals(listOf(connected), firstEvents.received())

            first.releaseEnd()
            replacement.awaitRead()
            assertEquals(listOf(CloseResult.STOPPED), outcomes.toList())
            assertEquals(2, harness.opens.get())
            replacement.send(RosterUpdate(0uL, roster))
            replacement.awaitRead()
            assertEquals(listOf(Event.Connected(freshAdmission, project(roster))), freshEvents.received())

            freshAdmission.cancel()
            replacement.send(null)
            replacement.awaitEndEntry()
            replacement.releaseEnd()
            harness.idle()
            assertEquals(listOf(connected), firstEvents.received())
        }
    }

    @Test
    fun missingEndRejectsQueuedAndLaterRetainedAttempts() {
        val attempt = RetainedAttempt(endResult = null)
        Harness(attempt).use { harness ->
            val original = RecordingEvents()
            val admission = harness.port.connectMuted(original)
            attempt.awaitRead()
            val outcomes = ConcurrentLinkedQueue<CloseResult>()
            admission.close { outcomes.add(it) }
            assertEquals(1, attempt.stops.get())

            val waiting = RecordingEvents()
            harness.port.connectMuted(waiting)
            attempt.send(RosterUpdate(0uL, roster))
            attempt.awaitEndEntry()
            assertTrue(original.received().isEmpty())
            assertTrue(waiting.received().isEmpty())
            assertTrue(outcomes.isEmpty())

            attempt.releaseEnd()
            harness.idle()
            assertEquals(listOf(CloseResult.UNVERIFIED_RELEASE), outcomes.toList())
            assertEquals(listOf(Event.Failed), waiting.received())
            val later = RecordingEvents()
            harness.port.connectMuted(later)
            assertEquals(listOf(Event.Failed), later.received())
            assertEquals(1, harness.opens.get())
            assertTrue(original.received().isEmpty())
        }
    }

    private sealed interface Event {
        data class Connected(val owner: NativeSessionPort.Owner, val state: LiveSessionState) : Event
        data class Snapshot(val state: LiveSessionState) : Event
        data object Failed : Event
    }

    private class RecordingEvents : NativeSessionPort.Events {
        private val events = ConcurrentLinkedQueue<Event>()

        fun received(): List<Event> = events.toList()

        override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) {
            events.add(Event.Connected(owner, snapshot))
        }

        override fun snapshot(snapshot: LiveSessionState) {
            events.add(Event.Snapshot(snapshot))
        }

        override fun failed() {
            events.add(Event.Failed)
        }
    }

    private class RetainedAttempt(private val endResult: CloseResult? = CloseResult.STOPPED) :
        SerializedAdmission.RetainedAttempt {
        private val reads = LinkedBlockingQueue<() -> RosterUpdate?>()
        private val readers = LinkedBlockingQueue<Thread>()
        private val endEntered = CountDownLatch(1)
        private val endReleased = CountDownLatch(1)
        val stops = AtomicInteger()

        fun send(update: RosterUpdate?) {
            reads.add { update }
        }

        fun failRead() {
            reads.add { error("Roster read failed") }
        }

        fun awaitRead(): Thread = checkNotNull(readers.poll(5, SECONDS))
        fun awaitEndEntry() = assertTrue(endEntered.await(5, SECONDS))
        fun releaseEnd() = endReleased.countDown()

        override fun nextRoster(): RosterUpdate? {
            readers.add(Thread.currentThread())
            val read = checkNotNull(reads.poll(5, SECONDS))
            return read()
        }

        override fun requestStop() {
            stops.incrementAndGet()
        }

        override fun awaitEnd(): CloseResult? {
            endEntered.countDown()
            check(endReleased.await(5, SECONDS))
            return endResult
        }
    }

    private class Harness(vararg attempts: RetainedAttempt) : AutoCloseable {
        private val worker = Executors.newSingleThreadExecutor()
        val opens = AtomicInteger()
        val port = SerializedAdmission.retained({ attempts[opens.getAndIncrement()] }, worker)

        fun idle() {
            worker.submit {}.get(5, SECONDS)
        }

        override fun close() {
            worker.shutdownNow()
            assertTrue(worker.awaitTermination(5, SECONDS))
        }
    }

    private companion object {
        val room = MutedRoster.Room(1, null, "Sample room")
        val otherRoom = MutedRoster.Room(2, null, "Sample second room")
        val self = MutedRoster.Member(10, room.id, "Sample listener")
        val roster = MutedRoster(listOf(room, otherRoom), listOf(self), self.id, room.id, muted = true)

        fun project(roster: MutedRoster): LiveSessionState = checkNotNull(roster.toLiveSessionState())
    }
}
