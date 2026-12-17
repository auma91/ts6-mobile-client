package org.ts6mobile.app

import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.random.Random
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.LabVoicePump.Result

class LabVoicePumpTest {
    @Test
    fun requiresExplicitOptInAndConsumesTheAttempt() {
        val clock = FakeTime()
        val port = FakePort(clock)
        val speech = speech(first(25), second(25))
        val pump = LabVoicePump(false, speech, port, clock)

        assertEquals(Result.DISABLED, pump.run())
        assertEquals(Result.USED, pump.run())
        assertTrue(port.events.isEmpty())
        assertNull(speech.nextFrame())
    }

    @Test
    fun startsMutedSendsFirstPhraseOnceAndScoresConcurrentPeerWithEitherLengthOrdering() {
        for ((outgoingLength, peerLength) in listOf(25 to 45, 45 to 25)) {
            val clock = FakeTime()
            val outgoing = first(outgoingLength)
            val peer = second(peerLength)
            val port = FakePort(clock) { tick -> peer.getOrNull(tick - 2) }
            val speech = speech(outgoing, peer)
            val pump = LabVoicePump(true, speech, port, clock)

            assertEquals(Result.PEER_MATCHED, pump.run())
            assertEquals(outgoing, port.sent)
            assertEquals(listOf("mute", "take", "begin", "send"), port.events.take(4))
            assertEquals(1, port.events.count { it == "begin" })
            assertEquals(listOf(port.sendTimes.last()), port.releaseTimes)
            assertEquals(List(maxOf(outgoingLength, peerLength + 10)) { it * FrameNanos }, port.pollTimes)
            assertFalse(port.gateOpen)
            assertEquals(Result.USED, pump.run())
            assertNull(speech.nextFrame())
        }
    }

    @Test
    fun rejectsSelfEchoAndAnAbsentPeer() {
        val outgoing = first(25)
        for (incoming in listOf(outgoing, emptyList())) {
            val clock = FakeTime()
            val port = FakePort(clock, incoming::getOrNull)
            val pump = LabVoicePump(true, speech(outgoing, second(30)), port, clock)

            assertEquals(Result.PEER_UNMATCHED, pump.run())
            assertEquals(outgoing, port.sent)
            assertFalse(port.gateOpen)
        }
    }

    @Test
    fun quantizedWaitsKeepTwentyMillisecondCadenceAndOnePollPerReceiveSlot() {
        val quantum = 15_625_000L
        val clock = FakeTime(waitQuantum = quantum)
        val outgoing = first(228)
        val peer = second(227)
        val port = FakePort(clock, peer::getOrNull)
        val speech = speech(outgoing, peer)
        val pump = LabVoicePump(true, speech, port, clock)

        assertEquals(Result.PEER_MATCHED, pump.run())
        assertEquals(outgoing, port.sent)
        val nominalEnd = outgoing.lastIndex * FrameNanos
        assertTrue(port.sendTimes.last() in nominalEnd..(nominalEnd + quantum))
        assertTrue(port.sendTimes.zipWithNext().all { (first, second) -> second - first >= 15_000_000L })
        assertEquals(List(speech.receiveTickLimit) { it.toLong() }, port.pollTimes.map { it / FrameNanos })
    }

    @Test
    fun gradualDeadlineMissesPreserveTheFullSequentialPeerEnvelope() {
        val clock = FakeTime(waitQuantum = 15_625_000L)
        val outgoing = first(228)
        val random = Random(13)
        val peer = List(227) { if (random.nextBoolean()) 3_000 else 0 }
        val port = FakePort(clock, peer::getOrNull)
        clock.onWait = { clock.extraWait = (2 + port.pollTimes.size % 5) * 1_000_000L }
        val speech = speech(outgoing, peer)
        val pump = LabVoicePump(true, speech, port, clock)

        assertEquals(Result.PEER_MATCHED, pump.run())
        assertEquals(outgoing, port.sent)
        assertEquals(speech.receiveTickLimit, port.pollTimes.size)
        assertTrue(port.pollTimes.last() / FrameNanos - port.pollTimes.lastIndex >= 5)
        assertTrue(port.sendTimes.zipWithNext().all { (first, second) -> second - first >= 15_000_000L })
    }

    @Test
    fun lateWakeAndStalledTickSkipDeadlinesWithoutBurstingOrDroppingPcm() {
        val clock = FakeTime()
        clock.extraWait = 70_000_000L
        val outgoing = first(25)
        val peer = second(25)
        val port = FakePort(clock, peer::getOrNull)
        port.onTake = {
            if (port.pollTimes.size == 3) clock.now += 3 * FrameNanos
        }
        val pump = LabVoicePump(true, speech(outgoing, peer), port, clock)

        assertEquals(Result.PEER_MATCHED, pump.run())
        assertEquals(outgoing, port.sent)
        assertEquals(peer.size + 10, port.pollTimes.size)
        assertEquals(listOf(0L, 90_000_000L, 105_000_000L, 180_000_000L), port.pollTimes.take(4))
        assertTrue(port.sendTimes.zipWithNext().all { (first, second) -> second - first >= 15_000_000L })
        assertEquals(port.sendTimes.last(), port.releaseTimes.single())
    }

    @Test
    fun closesOnBeginOrSendRefusalWithoutRetrying() {
        for (denyBegin in listOf(true, false)) {
            val clock = FakeTime()
            val port = FakePort(clock)
            port.allowBegin = !denyBegin
            port.refuseSend = 2
            val speech = speech(first(25), second(25))
            val pump = LabVoicePump(true, speech, port, clock)

            assertEquals(Result.REFUSED, pump.run())
            assertEquals(1, port.events.count { it == "begin" })
            assertEquals(if (denyBegin) 0 else 2, port.events.count { it == "send" })
            assertEquals(if (denyBegin) 0 else 1, port.sent.size)
            assertFalse(port.gateOpen)
            assertNull(speech.nextFrame())
            assertEquals(Result.USED, pump.run())
        }
    }

    @Test
    fun closesOnTimeoutWhileTalking() {
        val clock = FakeTime()
        clock.extraWait = TimeUnit.SECONDS.toNanos(12)
        val port = FakePort(clock)
        val speech = speech(first(25), second(25))
        val pump = LabVoicePump(true, speech, port, clock)

        assertEquals(Result.TIMED_OUT, pump.run())
        assertEquals(listOf(0L), port.sendTimes)
        assertFalse(port.gateOpen)
        assertNull(speech.nextFrame())
    }

    @Test
    fun receiveCrossingTheDeadlineCannotAuthorizeTalk() {
        val clock = FakeTime()
        val port = FakePort(clock) { 1_000 }
        port.onTake = { clock.now = TimeUnit.SECONDS.toNanos(12) }
        val speech = speech(first(25), second(25))
        val pump = LabVoicePump(true, speech, port, clock)

        assertEquals(Result.TIMED_OUT, pump.run())
        assertEquals(1, port.pollTimes.size)
        assertFalse("begin" in port.events)
        assertTrue(port.sendTimes.isEmpty())
        assertFalse(port.gateOpen)
        assertNull(speech.nextFrame())
    }

    @Test
    fun laterFrameCannotBeHandedOffIfTheDeadlinePassesAfterTheGenerationCheck() {
        val clock = FakeTime()
        val port = FakePort(clock)
        port.onTake = {
            if (port.pollTimes.size == 2) {
                clock.now = TimeUnit.SECONDS.toNanos(12) - 1
                clock.advancePerRead = 1
            }
        }
        val speech = speech(first(25), second(25))
        val pump = LabVoicePump(true, speech, port, clock)

        assertEquals(Result.TIMED_OUT, pump.run())
        assertEquals(2, port.pollTimes.size)
        assertEquals(listOf(0L), port.sendTimes)
        assertEquals(1, port.releaseTimes.size)
        assertFalse(port.gateOpen)
        assertNull(speech.nextFrame())
    }

    @Test
    fun malformedInboundFrameFailsAndReleasesTalk() {
        val clock = FakeTime()
        val peer = second(25)
        val port = FakePort(clock, peer::getOrNull)
        port.malformedPoll = 2
        val speech = speech(first(25), peer)
        val pump = LabVoicePump(true, speech, port, clock)

        assertEquals(Result.FAILED, pump.run())
        assertEquals(2, port.pollTimes.size)
        assertEquals(listOf(0L), port.sendTimes)
        assertEquals(1, port.releaseTimes.size)
        assertFalse(port.gateOpen)
        assertNull(speech.nextFrame())
    }

    @Test
    fun closesOnPortFailureWhileTalking() {
        val clock = FakeTime()
        val port = FakePort(clock)
        port.onTake = {
            if (port.pollTimes.size == 2) error("synthetic port failure")
        }
        val speech = speech(first(25), second(25))
        val pump = LabVoicePump(true, speech, port, clock)

        assertEquals(Result.FAILED, pump.run())
        assertEquals(listOf(0L), port.sendTimes)
        assertFalse(port.gateOpen)
        assertNull(speech.nextFrame())
    }

    @Test
    fun stopBeforeRunPreventsPttAndDisposesOfSpeech() {
        val clock = FakeTime()
        val port = FakePort(clock)
        val speech = speech(first(25), second(25))
        val pump = LabVoicePump(true, speech, port, clock)

        pump.stop()
        assertEquals(Result.STOPPED, pump.run())
        assertEquals(listOf("mute"), port.events)
        assertNull(speech.nextFrame())
    }

    @Test
    fun stopClosesGateBeforeAnInFlightBeginReturnsAndFencesItsCompletion() {
        val clock = FakeTime()
        val port = FakePort(clock)
        val speech = speech(first(25), second(25))
        val pump = LabVoicePump(true, speech, port, clock)
        val entered = CountDownLatch(1)
        val unblock = CountDownLatch(1)
        port.onBegin = {
            entered.countDown()
            check(unblock.await(5, TimeUnit.SECONDS))
            port.gateOpen = true // Simulate a stale authorization completing after stop.
        }
        val result = FutureTask { pump.run() }
        Thread(result).apply { isDaemon = true }.start()
        try {
            assertTrue(entered.await(5, TimeUnit.SECONDS))
            assertTrue(port.gateOpen)
            pump.stop()
            assertFalse(port.gateOpen)
            assertNull(speech.nextFrame())
            assertFalse(result.isDone)
        } finally {
            unblock.countDown()
        }

        assertEquals(Result.STOPPED, result.get(5, TimeUnit.SECONDS))
        assertTrue(port.sent.isEmpty())
        assertFalse(port.gateOpen)
    }

    @Test
    fun stopDuringPacingSignalsTheWaitAndPreventsAnotherTick() {
        val clock = FakeTime()
        val port = FakePort(clock)
        val pump = LabVoicePump(true, speech(first(25), second(25)), port, clock)
        clock.onWait = { stopped ->
            pump.stop()
            assertEquals(0L, stopped.count)
            assertFalse(port.gateOpen)
        }

        assertEquals(Result.STOPPED, pump.run())
        assertEquals(listOf(0L), port.pollTimes)
        assertEquals(listOf(0L), port.sendTimes)
    }

    @Test
    fun stopDuringCleanupFencesACompletedPeerScore() {
        val clock = FakeTime()
        val peer = second(35)
        val port = FakePort(clock, peer::getOrNull)
        val pump = LabVoicePump(true, speech(first(25), peer), port, clock)
        port.onEnd = {
            if (port.events.count { it == "mute" } == 3) pump.stop()
        }

        assertEquals(Result.STOPPED, pump.run())
        assertEquals(45, port.pollTimes.size)
        assertFalse(port.gateOpen)
    }

    private class FakeTime(private val waitQuantum: Long = 1L) : LabVoicePump.Time {
        var now = 0L
        var advancePerRead = 0L
        var extraWait = 0L
        var onWait: (CountDownLatch) -> Unit = {}

        override fun nowNanos(): Long = now.also { now += advancePerRead }

        override fun awaitNanos(nanos: Long, stopped: CountDownLatch) {
            onWait(stopped)
            if (stopped.count != 0L) {
                val quanta = (nanos + waitQuantum - 1) / waitQuantum
                now += quanta * waitQuantum + extraWait
            }
            extraWait = 0L
        }
    }

    private class FakePort(
        private val clock: FakeTime,
        private val inbound: (Int) -> Int? = { null },
    ) : VoicePort {
        val events = mutableListOf<String>()
        val sent = mutableListOf<Int>()
        val pollTimes = mutableListOf<Long>()
        val sendTimes = mutableListOf<Long>()
        val releaseTimes = mutableListOf<Long>()
        var allowBegin = true
        var refuseSend: Int? = null
        var malformedPoll: Int? = null
        var onBegin: () -> Unit = {}
        var onTake: () -> Unit = {}
        var onEnd: () -> Unit = {}
        @Volatile var gateOpen = false

        override fun takeVoice(): ShortArray? {
            events += "take"
            val level = inbound(pollTimes.size)
            pollTimes += clock.now
            onTake()
            if (pollTimes.size == malformedPoll) return shortArrayOf(1)
            return level?.let { sample -> ShortArray(FrameSamples) { sample.toShort() } }
        }

        override fun beginTalk(): Boolean {
            events += "begin"
            gateOpen = allowBegin
            onBegin()
            return allowBegin
        }

        override fun sendVoice(pcm: ShortArray): Boolean {
            events += "send"
            sendTimes += clock.now
            assertTrue(gateOpen)
            assertEquals(FrameSamples, pcm.size)
            assertTrue(pcm.all { it == pcm[0] })
            if (sendTimes.size == refuseSend) return false
            sent += pcm[0].toInt()
            return true
        }

        override fun endTalk() {
            events += "mute"
            if (gateOpen) releaseTimes += clock.now
            gateOpen = false
            onEnd()
        }
    }

    private fun first(frames: Int) = List(frames) { if (it < 6) 1_000 + it * 100 else 0 }

    private fun second(frames: Int) = List(frames) { if (it >= frames - 9) 3_000 - (frames - it) * 70 else 0 }

    private fun speech(outgoing: List<Int>, peer: List<Int>): LabSpeech {
        val bytes = ByteBuffer.allocate(8 + (outgoing.size + peer.size) * FrameSamples * 2)
            .order(ByteOrder.LITTLE_ENDIAN)
        for (phrase in listOf(outgoing, peer)) {
            bytes.putInt(phrase.size * FrameSamples * 2)
            for (level in phrase) repeat(FrameSamples) { bytes.putShort(level.toShort()) }
        }
        return checkNotNull(LabSpeech.fromStagedPair(bytes.array()))
    }

    private companion object {
        const val FrameNanos = MutedPlayback.FrameMillis * 1_000_000L
        const val FrameSamples = MutedPlayback.FrameSamples
    }
}
