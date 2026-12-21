package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.MutedPlayback.TalkState

class AndroidPlaybackTest {
    @Test(timeout = 15000)
    fun mutedPlayoutRecoversOnlyAfterMatchingFocusGainAndClosesWithoutAnotherTick() {
        val voice = TestVoice()
        val output = TestOutput(writeResult = { pcm, offset, count ->
            if (pcm[offset] == 100.toShort() && offset == 0) 320 else count
        })
        val voiceWorker = Thread.currentThread()
        val session = AndroidPlayback(voice) {
            check(Thread.currentThread() !== voiceWorker)
            output.open()
        }
        val playback = session.playback

        fun pumpWithSyntheticTransmit() = session.pumpFrame {
            playback.pumpFrame { pcm(900) }
        }

        try {
            assertEquals(TalkState.MUTED, playback.talkState)
            voice.incoming.add(pcm(100))
            pumpWithSyntheticTransmit()
            output.expect("open", "play", "write:100:0:960")
            session.pumpFrame()
            output.expect("write:100:320:640")
            assertEquals(0, voice.begins)
            assertTrue(voice.sent.isEmpty())

            assertTrue(playback.press())
            pumpWithSyntheticTransmit()
            assertTrue(voice.gateOpen)
            session.pumpFrame {
                playback.pumpFrame {
                    playback.release()
                    assertFalse(voice.gateOpen)
                    pcm(901)
                }
            }
            assertEquals(listOf(900.toShort()), voice.sent)

            assertTrue(playback.press())
            session.pumpFrame()
            assertTrue(voice.gateOpen)
            val stale = playback.onFocusLost()
            assertFalse(voice.gateOpen)
            output.expect("discard")

            val current = playback.onFocusLost()
            playback.onFocusGained(stale)
            assertFalse(playback.press())
            voice.incoming.add(pcm(-100))
            pumpWithSyntheticTransmit()

            voice.incoming.add(pcm(-200))
            voice.incoming.add(pcm(-300))
            playback.onFocusGained(current)
            pumpWithSyntheticTransmit()
            assertTrue(voice.incoming.isEmpty())
            voice.incoming.add(pcm(500))
            pumpWithSyntheticTransmit()
            output.expect("play", "write:500:0:960")
            assertEquals(TalkState.MUTED, playback.talkState)
            assertEquals(2, voice.begins)
            assertEquals(listOf(900.toShort()), voice.sent)

            assertTrue(playback.press())
            session.pumpFrame()
            assertTrue(voice.gateOpen)
            session.close()
            assertFalse(voice.gateOpen)
            assertEquals(TalkState.CLOSED, playback.talkState)
            assertFalse(playback.press())
            output.expect("discard", "release")
        } finally {
            session.close()
            output.awaitStop()
        }
        assertTrue(output.events.isEmpty())
    }

    @Test(timeout = 15000)
    fun openOrPlayFailureCancelsPendingPressBeforeTheNextVoiceTick() {
        for (failOnOpen in listOf(true, false)) {
            val fail = CountDownLatch(1)
            fun failStartup() {
                check(fail.await(5, SECONDS))
                throw AssertionError("Output startup failed")
            }

            val voice = TestVoice()
            val output = TestOutput(
                onOpen = { if (failOnOpen) failStartup() },
                onPlay = { if (!failOnOpen) failStartup() },
            )
            val session = AndroidPlayback(voice, output::open)
            val playback = session.playback
            try {
                voice.incoming.add(pcm(10))
                session.pumpFrame()
                output.expect("open")
                if (!failOnOpen) output.expect("play")
                assertTrue(playback.press())
                assertEquals(TalkState.STARTING, playback.talkState)

                fail.countDown()
                output.awaitStop()
                assertEquals(TalkState.CLOSED, playback.talkState)
                assertFalse(playback.press())
                assertFalse(voice.gateOpen)
                session.pumpFrame { playback.pumpFrame { pcm(900) } }
                assertEquals(0, voice.begins)
                assertTrue(voice.sent.isEmpty())
                if (!failOnOpen) output.expect("discard", "release")
                assertTrue(output.events.isEmpty())
            } finally {
                fail.countDown()
                session.close()
                output.awaitStop()
            }
        }
    }

    @Test(timeout = 15000)
    fun invalidWriteClosesActiveTalkBeforeCleanupAfterPartialAndZeroWrites() {
        val voice = TestVoice()
        val results = ArrayDeque(listOf(320, 0, -6))
        var gateAtDiscard: Boolean? = null
        val output = TestOutput(
            writeResult = { _, _, _ -> results.removeFirst() },
            onDiscard = { gateAtDiscard = voice.gateOpen },
        )
        val session = AndroidPlayback(voice, output::open)
        val playback = session.playback

        try {
            assertTrue(playback.press())
            voice.incoming.add(pcm(10))
            session.pumpFrame { playback.pumpFrame { pcm(900) } }
            output.expect("open", "play", "write:10:0:960")
            assertEquals(TalkState.TALKING, playback.talkState)
            session.pumpFrame()
            output.expect("write:10:320:640")
            assertTrue(voice.gateOpen)

            session.pumpFrame()
            output.expect("write:10:320:640", "discard", "release")
            output.awaitStop()
            assertEquals(false, gateAtDiscard)
            assertEquals(TalkState.CLOSED, playback.talkState)
            val focusLoss = playback.onFocusLost()
            playback.onFocusGained(focusLoss)
            assertFalse(playback.press())

            // A delegated voice tick can still reconcile the closed controller.
            var pumped = false
            voice.incoming.add(pcm(20))
            session.pumpFrame {
                pumped = true
                playback.pumpFrame { pcm(901) }
            }
            assertTrue(pumped)
            assertEquals(1, voice.begins)
            assertEquals(listOf(900.toShort()), voice.sent)
        } finally {
            session.close()
            output.awaitStop()
        }
        assertTrue(output.events.isEmpty())
    }

    private fun pcm(sample: Short) = ShortArray(MutedPlayback.FrameSamples) { sample }

    private class TestVoice : VoicePort {
        val incoming = ArrayDeque<ShortArray>()
        val sent = mutableListOf<Short>()
        var begins = 0
            private set
        @Volatile
        var gateOpen = false
            private set

        override fun takeVoice(): ShortArray? = incoming.pollFirst()

        override fun beginTalk(): Boolean {
            begins++
            gateOpen = true
            return true
        }

        override fun endTalk() {
            gateOpen = false
        }

        override fun sendVoice(pcm: ShortArray): Boolean {
            check(gateOpen)
            sent.add(pcm.first())
            return true
        }
    }

    private class TestOutput(
        private val writeResult: (ShortArray, Int, Int) -> Int = { _, _, count -> count },
        private val onOpen: () -> Unit = {},
        private val onPlay: () -> Unit = {},
        private val onDiscard: () -> Unit = {},
    ) : PlatformPlaybackOutput {
        val events = LinkedBlockingQueue<String>()

        @Volatile
        private var worker: Thread? = null

        fun open(): PlatformPlaybackOutput {
            check(worker == null)
            worker = Thread.currentThread()
            record("open")
            onOpen()
            return this
        }

        fun expect(vararg expected: String) {
            expected.forEach { assertEquals(it, events.poll(5, SECONDS)) }
        }

        fun awaitStop() {
            val thread = worker ?: return
            thread.join(SECONDS.toMillis(5))
            assertFalse("Playback worker still running", thread.isAlive)
        }

        override fun play() {
            record("play")
            onPlay()
        }

        override fun write(pcm: ShortArray, offset: Int, count: Int): Int {
            record("write:${pcm[offset]}:$offset:$count")
            return writeResult(pcm, offset, count)
        }

        override fun discard() {
            record("discard")
            onDiscard()
        }

        override fun release() = record("release")

        private fun record(event: String) {
            check(Thread.currentThread() === worker)
            events.add(event)
        }
    }
}
