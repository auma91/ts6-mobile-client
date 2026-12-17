package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.MutedPlayback.TalkState

class MutedPlaybackTest {
    private val voice = TestVoice()
    private val sink = BufferedPlaybackSink()
    private val playback = MutedPlayback(voice, sink)

    @Test
    fun listensWhileMutedAndRetainsOnlyTheLatestUnconsumedFrame() {
        val first = pcm(-500)
        val second = pcm(800)
        voice.incoming.add(first)
        voice.incoming.add(second)

        playback.pumpFrame { error("Muted generation") }
        assertEquals(1, voice.takes)
        assertEquals(1, voice.incoming.size)
        playback.pumpFrame { error("Muted generation") }

        assertArrayEquals(second, sink.take())
        assertNull(sink.take())
        assertEquals(TalkState.MUTED, playback.talkState)
        assertEquals(0, voice.begins)
        assertEquals(0, voice.sends)
    }

    @Test
    fun explicitPressAllowsOneFramePerTickUntilSynchronousRelease() {
        val speech = pcm(-1200)
        assertTrue(playback.press())
        assertFalse(playback.press())
        assertEquals(TalkState.STARTING, playback.talkState)
        assertEquals(0, voice.begins)

        playback.pumpFrame { speech }
        assertArrayEquals(speech, voice.outgoing.single())
        assertEquals(TalkState.TALKING, playback.talkState)
        playback.pumpFrame { speech }
        assertEquals(1, voice.begins)
        assertEquals(2, voice.sends)

        playback.release()
        assertEquals(TalkState.MUTED, playback.talkState)
        assertEquals(1, voice.ends)
        assertFalse(voice.open)
        assertTrue(voice.outgoing.isEmpty())

        val received = pcm(230)
        voice.incoming.add(received)
        playback.pumpFrame { error("Released generation") }
        assertArrayEquals(received, sink.take())
        assertEquals(2, voice.sends)
    }

    @Test
    fun rejectsInvalidLengthsInBothDirections() {
        assertTrue(playback.press())
        for (size in listOf(0, 959, 961)) {
            voice.incoming.add(ShortArray(size))
            playback.pumpFrame { ShortArray(size) }
            assertNull(sink.take())
            assertEquals(0, voice.sends)
        }

        val valid = pcm(800)
        voice.incoming.add(valid)
        playback.pumpFrame { valid }
        assertArrayEquals(valid, sink.take())
        assertArrayEquals(valid, voice.outgoing.single())
    }

    @Test
    fun cancelAndInterruptionDropSpeechAndFlushPlayout() {
        val exits = listOf(MutedPlayback::cancel, MutedPlayback::onInterrupted)
        for (exit in exits) {
            val previousEnds = voice.ends
            assertTrue(playback.press())
            playback.pumpFrame { pcm(100) }
            assertEquals(1, voice.outgoing.size)
            voice.incoming.add(pcm(200))

            playback.pumpFrame {
                exit(playback)
                assertEquals(TalkState.MUTED, playback.talkState)
                assertEquals(previousEnds + 1, voice.ends)
                assertFalse(voice.open)
                assertTrue(voice.outgoing.isEmpty())
                assertNull(sink.take())
                pcm(300)
            }
            playback.pumpFrame { error("Unexpected resume") }
            assertEquals(previousEnds + 1, voice.ends)
        }
        assertEquals(exits.size, voice.sends)
    }

    @Test
    fun focusGainDropsTheReceiveBacklogAndRequiresANewPress() {
        assertTrue(playback.press())
        playback.pumpFrame { pcm(100) }
        voice.incoming.add(pcm(150))
        var loss: MutedPlayback.FocusLossToken? = null
        playback.pumpFrame {
            loss = playback.onFocusLost()
            pcm(175)
        }
        assertEquals(TalkState.MUTED, playback.talkState)
        assertEquals(1, voice.ends)
        assertEquals(1, voice.sends)
        assertNull(sink.take())
        assertFalse(voice.open)
        assertTrue(voice.outgoing.isEmpty())
        assertFalse(playback.press())

        voice.incoming.add(pcm(200))
        playback.pumpFrame { error("Unfocused generation") }
        assertNull(sink.take())
        repeat(5) { voice.incoming.add(pcm(300 + it)) }

        playback.onFocusGained(checkNotNull(loss))
        playback.pumpFrame { error("Unexpected transmit after gain") }
        assertNull(sink.take())
        assertEquals(1, voice.incoming.size)
        playback.pumpFrame()
        assertNull(sink.take())

        val fresh = pcm(500)
        voice.incoming.add(fresh)
        playback.pumpFrame { error("Unexpected transmit with fresh receive") }
        assertArrayEquals(fresh, sink.take())
        assertEquals(TalkState.MUTED, playback.talkState)
        assertEquals(1, voice.sends)

        assertTrue(playback.press())
        playback.pumpFrame { pcm(600) }
        assertEquals(2, voice.sends)
    }

    @Test
    fun staleGainAfterNewerLossLeavesListeningAndPressDisabled() {
        val staleLoss = playback.onFocusLost()
        val currentLoss = playback.onFocusLost()

        playback.onFocusGained(staleLoss)
        assertFalse(playback.press())
        playback.pumpFrame()
        voice.incoming.add(pcm(100))
        playback.pumpFrame { error("Unfocused generation") }
        assertNull(sink.take())

        playback.onFocusGained(currentLoss)
        playback.pumpFrame()
        val fresh = pcm(200)
        voice.incoming.add(fresh)
        playback.pumpFrame { error("Unexpected transmit after gain") }
        assertArrayEquals(fresh, sink.take())

        assertTrue(playback.press())
        playback.pumpFrame { fresh }
        assertArrayEquals(fresh, voice.outgoing.single())
    }

    @Test
    fun gainRejectsAnotherSessionsTokenAndConsumesItsOwnTokenOnce() {
        val other = MutedPlayback(TestVoice(), BufferedPlaybackSink())
        val foreignLoss = other.onFocusLost()
        val loss = playback.onFocusLost()

        playback.onFocusGained(foreignLoss)
        assertFalse(playback.press())

        playback.onFocusGained(loss)
        playback.pumpFrame()
        playback.onFocusGained(loss)

        val fresh = pcm(100)
        voice.incoming.add(fresh)
        playback.pumpFrame { error("Unexpected transmit after gain") }
        assertArrayEquals(fresh, sink.take())
    }

    @Test
    fun gainAfterCloseLeavesPlaybackClosed() {
        val loss = playback.onFocusLost()
        playback.close()

        playback.onFocusGained(loss)
        assertEquals(TalkState.CLOSED, playback.talkState)
        assertFalse(playback.press())
        playback.pumpFrame { error("Closed generation") }
        assertEquals(0, voice.takes)
        assertNull(sink.take())
    }

    @Test
    fun freshPressWaitsForMuteToFinish() {
        voice.duringEnd = {
            assertTrue(playback.press())
            playback.pumpFrame { error("Mute still in progress") }
            assertEquals(0, voice.begins)
        }

        playback.release()
        playback.pumpFrame { pcm(100) }
        assertEquals(1, voice.begins)
        assertEquals(1, voice.sends)
    }

    @Test
    fun releaseAndRepressDuringGenerationDropTheOldFrame() {
        assertTrue(playback.press())
        playback.pumpFrame {
            playback.release()
            assertTrue(playback.press())
            pcm(100)
        }
        assertEquals(0, voice.sends)
        assertEquals(TalkState.STARTING, playback.talkState)

        val fresh = pcm(200)
        playback.pumpFrame { fresh }
        assertEquals(2, voice.begins)
        assertArrayEquals(fresh, voice.outgoing.single())
    }

    @Test
    fun cancelFencesThePendingPressAndReceiveAlreadyInTheWorker() {
        assertTrue(playback.press())
        voice.incoming.add(pcm(100))
        voice.duringTake = {
            playback.cancel()
            assertTrue(playback.press())
        }

        playback.pumpFrame { error("Canceled press must not generate") }
        assertEquals(0, voice.begins)
        assertEquals(1, voice.ends)
        assertEquals(TalkState.STARTING, playback.talkState)
        assertNull(sink.take())

        voice.duringTake = {}
        val fresh = pcm(200)
        voice.incoming.add(fresh)
        playback.pumpFrame { fresh }
        assertEquals(1, voice.begins)
        assertArrayEquals(fresh, voice.outgoing.single())
        assertArrayEquals(fresh, sink.take())
    }

    @Test
    fun lateBeginCannotAuthorizeOrCancelTheNewPress() {
        assertTrue(playback.press())
        voice.duringBegin = {
            playback.release()
            assertFalse(voice.open)
            assertTrue(playback.press())
        }

        playback.pumpFrame { error("Late begin must not generate") }
        assertEquals(2, voice.ends)
        assertFalse(voice.open)
        assertEquals(TalkState.STARTING, playback.talkState)

        voice.duringBegin = {}
        val fresh = pcm(1400)
        playback.pumpFrame { fresh }
        assertEquals(2, voice.begins)
        assertArrayEquals(fresh, voice.outgoing.single())
    }

    @Test
    fun inFlightSendChecksThePortGateAndKeepsANewerPressPending() {
        assertTrue(playback.press())
        voice.duringSend = {
            playback.release()
            assertTrue(playback.press())
        }

        playback.pumpFrame { pcm(100) }
        assertEquals(1, voice.sends)
        assertTrue(voice.outgoing.isEmpty())
        assertEquals(TalkState.STARTING, playback.talkState)
        assertFalse(voice.open)

        voice.duringSend = {}
        val fresh = pcm(200)
        playback.pumpFrame { fresh }
        assertArrayEquals(fresh, voice.outgoing.single())
    }

    @Test
    fun denialMutesWithoutRetryAndKeepsReceiving() {
        voice.allowBegin = false
        assertTrue(playback.press())
        playback.pumpFrame { error("Denied generation") }
        playback.pumpFrame { error("Automatic begin retry") }
        assertEquals(1, voice.begins)
        assertEquals(0, voice.sends)
        assertEquals(TalkState.MUTED, playback.talkState)

        voice.allowBegin = true
        voice.allowSend = false
        val received = pcm(900)
        voice.incoming.add(received)
        assertTrue(playback.press())
        playback.pumpFrame { pcm(100) }
        playback.pumpFrame { error("Automatic send retry") }
        assertEquals(2, voice.begins)
        assertEquals(1, voice.sends)
        assertEquals(2, voice.ends)
        assertFalse(voice.open)
        assertEquals(TalkState.MUTED, playback.talkState)
        assertArrayEquals(received, sink.take())
    }

    @Test(timeout = 10000)
    fun closeFlushesWhileBeginIsBlockedOnAnotherThreadAndMutesItsLateSuccess() {
        val started = CountDownLatch(1)
        val finishBegin = CountDownLatch(1)
        voice.duringBegin = {
            started.countDown()
            check(finishBegin.await(5, SECONDS))
        }
        voice.incoming.add(pcm(100))
        assertTrue(playback.press())
        val worker = FutureTask<Unit> { playback.pumpFrame { error("Closed generation") } }
        Thread(worker).apply { isDaemon = true }.start()

        try {
            assertTrue(started.await(5, SECONDS))
            playback.close()
            assertEquals(1, voice.ends)
            assertEquals(TalkState.CLOSED, playback.talkState)
            assertFalse(playback.press())
            assertNull(sink.take())
        } finally {
            finishBegin.countDown()
        }
        worker.get(5, SECONDS)
        assertEquals(2, voice.ends)
        assertFalse(voice.open)
        assertEquals(0, voice.sends)
        playback.pumpFrame { error("Closed tick") }
        assertEquals(1, voice.takes)
    }

    @Test(timeout = 10000)
    fun closeFlushesPlaybackAndWithholdsClosedWhileEndTalkIsStalled() {
        voice.incoming.add(pcm(100))
        assertTrue(playback.press())
        playback.pumpFrame { pcm(200) }
        assertEquals(TalkState.TALKING, playback.talkState)

        val enteredEnd = CountDownLatch(1)
        val finishEnd = CountDownLatch(1)
        voice.duringEnd = {
            if (enteredEnd.count != 0L) {
                enteredEnd.countDown()
                check(finishEnd.await(5, SECONDS))
            }
        }
        val closer = FutureTask<Unit> { playback.close() }
        Thread(closer).apply { isDaemon = true }.start()

        try {
            assertTrue(enteredEnd.await(5, SECONDS))
            assertTrue(voice.open)
            assertEquals(TalkState.STOPPING, playback.talkState)
            assertNull(sink.take())
            assertFalse(playback.press())
            playback.pumpFrame { error("Retired generation") }
            assertEquals(1, voice.takes)

            playback.cancel()
            assertFalse(voice.open)
            assertEquals(TalkState.STOPPING, playback.talkState)

            playback.close()
            assertEquals(TalkState.CLOSED, playback.talkState)
            assertNull(sink.take())
        } finally {
            finishEnd.countDown()
        }
        closer.get(5, SECONDS)
        assertEquals(TalkState.CLOSED, playback.talkState)
        assertFalse(voice.open)
    }

    @Test
    fun pumpFailureClosesTheGateAndFlushesPlayback() {
        voice.incoming.add(pcm(100))
        assertTrue(playback.press())

        assertThrows(IllegalStateException::class.java) {
            playback.pumpFrame { error("Synthetic generator failed") }
        }

        assertEquals(TalkState.CLOSED, playback.talkState)
        assertFalse(voice.open)
        assertNull(sink.take())
        assertEquals(1, voice.ends)
        assertEquals(0, voice.sends)
    }

    private fun pcm(start: Int) = ShortArray(960) { (start + it).toShort() }

    private class TestVoice : VoicePort {
        val incoming = ArrayDeque<ShortArray>()
        val outgoing = ArrayDeque<ShortArray>()
        var allowBegin = true
        var allowSend = true
        var open = false
        var takes = 0
        var begins = 0
        var sends = 0
        var ends = 0
        var duringTake: () -> Unit = {}
        var duringBegin: () -> Unit = {}
        var duringSend: () -> Unit = {}
        var duringEnd: () -> Unit = {}

        override fun takeVoice(): ShortArray? {
            takes++
            val frame = incoming.pollFirst()
            duringTake()
            return frame
        }

        override fun beginTalk(): Boolean {
            begins++
            duringBegin()
            open = allowBegin
            return open
        }

        override fun sendVoice(pcm: ShortArray): Boolean {
            sends++
            duringSend()
            if (!open || !allowSend) return false
            outgoing.add(pcm.copyOf())
            return true
        }

        override fun endTalk() {
            ends++
            duringEnd()
            open = false
            outgoing.clear()
        }
    }
}
