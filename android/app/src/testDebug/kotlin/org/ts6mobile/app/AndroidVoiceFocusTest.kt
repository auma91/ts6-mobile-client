package org.ts6mobile.app

import android.media.AudioManager.AUDIOFOCUS_GAIN
import android.media.AudioManager.AUDIOFOCUS_LOSS
import android.media.AudioManager.AUDIOFOCUS_LOSS_TRANSIENT
import android.media.AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK
import android.media.AudioManager.AUDIOFOCUS_REQUEST_DELAYED
import android.media.AudioManager.AUDIOFOCUS_REQUEST_FAILED
import android.media.AudioManager.AUDIOFOCUS_REQUEST_GRANTED
import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidVoiceFocusTest {
    @Test
    fun explicitRequestIsRequiredAndRejectedRequestsStayGated() = withFixture { f ->
        assertTrue(f.provider.requests.isEmpty())
        assertFalse(f.io.press())
        assertEquals(1, f.tick(10, 11))
        f.voice.incoming.clear()

        for (result in listOf(AUDIOFOCUS_REQUEST_FAILED, AUDIOFOCUS_REQUEST_DELAYED, null)) {
            f.provider.respond = { request ->
                request.change(AUDIOFOCUS_GAIN)
                result ?: throw IllegalStateException("request failed")
            }
            assertFalse(f.focus.requestFocus())
            val rejected = f.provider.requests.last()
            assertEquals(1, rejected.abandons)
            rejected.change(AUDIOFOCUS_GAIN)
            assertFalse(f.io.press())
            // An unfocused tick drops one frame. A mistaken gain would drain the entire backlog.
            assertEquals(1, f.tick(20, 21))
            f.voice.incoming.clear()
        }

        assertEquals(0, f.voice.begins)
        assertTrue(f.records.isEmpty())
        assertTrue(f.outputEvents.isEmpty())
    }

    @Test(timeout = 15000)
    fun transientAndDuckFlushAndRecoverListeningWithoutResumingTalk() = withFixture { f ->
        assertTrue(f.focus.requestFocus())
        f.io.pumpFrame() // Complete initial receive recovery.
        val request = f.provider.requests.single()

        for ((index, loss) in listOf(AUDIOFOCUS_LOSS_TRANSIENT, AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK).withIndex()) {
            assertTrue(f.io.press())
            f.tick(10)
            f.expectOutput("write:10")
            assertTrue(f.voice.gateOpen)

            request.change(loss)
            assertFalse(f.voice.gateOpen)
            assertFalse(f.io.press())
            assertFalse(f.focus.requestFocus())
            f.expectOutput("discard")
            f.tick(-10)
            assertEquals(1, f.records.last().releases)

            f.voice.incoming.add(pcm(-20))
            request.change(AUDIOFOCUS_GAIN)
            f.io.pumpFrame()
            f.tick(20)
            f.expectOutput("write:20")
            assertEquals(index + 1, f.voice.begins)
            assertEquals(index + 1, f.voice.sends)
            assertFalse(f.voice.gateOpen)
        }
        assertEquals(0, request.abandons)
    }

    @Test
    fun permanentLossAndSupersededCallbacksRequireFreshAuthorization() = withFixture { f ->
        assertTrue(f.focus.requestFocus())
        val old = f.provider.requests.single()
        assertTrue(f.io.press())
        f.io.pumpFrame()
        old.change(AUDIOFOCUS_LOSS)
        assertFalse(f.voice.gateOpen)
        assertEquals(1, old.abandons)
        old.change(AUDIOFOCUS_GAIN)
        assertFalse(f.io.press())

        assertTrue(f.focus.requestFocus())
        val current = f.provider.requests.last()
        assertEquals(2, f.provider.requests.size)
        old.change(AUDIOFOCUS_LOSS)
        assertFalse(f.io.press())
        f.io.pumpFrame()
        assertTrue(f.io.press())
        f.io.pumpFrame()
        current.change(AUDIOFOCUS_LOSS_TRANSIENT)
        current.change(AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK)
        old.change(AUDIOFOCUS_GAIN)
        assertFalse(f.io.press())
        current.change(AUDIOFOCUS_GAIN)
        assertFalse(f.io.press())
        f.io.pumpFrame()
        assertTrue(f.io.press())
        f.io.pumpFrame()
        assertEquals(3, f.voice.sends)
    }

    @Test
    fun interruptionDuringRequestAndPttCancellationNeverArmAnOldPress() = withFixture { f ->
        f.provider.respond = { request ->
            request.change(AUDIOFOCUS_GAIN)
            assertFalse(f.io.press())
            f.io.cancel()
            request.change(AUDIOFOCUS_LOSS_TRANSIENT)
            AUDIOFOCUS_REQUEST_GRANTED
        }
        assertFalse(f.focus.requestFocus())
        assertFalse(f.io.press())
        val request = f.provider.requests.single()
        request.change(AUDIOFOCUS_GAIN)
        f.io.pumpFrame()
        assertEquals(0, f.voice.begins)

        assertTrue(f.io.press())
        f.io.cancel()
        request.change(AUDIOFOCUS_GAIN)
        f.io.pumpFrame()
        assertEquals(0, f.voice.begins)
        assertTrue(f.io.press())
        f.io.pumpFrame()
        assertEquals(1, f.voice.sends)
    }

    @Test
    fun permanentLossBeforeGrantRetiresTheRequest() = withFixture { f ->
        f.provider.respond = { request ->
            request.change(AUDIOFOCUS_LOSS)
            request.change(AUDIOFOCUS_GAIN)
            AUDIOFOCUS_REQUEST_GRANTED
        }
        assertFalse(f.focus.requestFocus())
        assertEquals(1, f.provider.requests.single().abandons)
        assertFalse(f.io.press())
        f.provider.respond = { AUDIOFOCUS_REQUEST_GRANTED }
        assertTrue(f.focus.requestFocus())
        assertTrue(f.io.press())
    }

    private inline fun withFixture(test: (Fixture) -> Unit) {
        val fixture = Fixture()
        try {
            test(fixture)
        } finally {
            fixture.focus.closeOnWorker()
        }
    }

    private fun <T> runOnThread(action: () -> T): FutureTask<T> = FutureTask { action() }.also { task ->
        Thread(task).apply { isDaemon = true }.start()
    }

    private class Fixture(duringRead: () -> Unit = {}, duringStop: () -> Unit = {}) {
        val voice = FakeVoice()
        val records = mutableListOf<FakeRecord>()
        val outputEvents = LinkedBlockingQueue<String>()
        val io = AndroidVoiceIO(
            voice,
            hasMicPermission = { true },
            openRecord = { FakeRecord(duringRead, duringStop).also { records.add(it) } },
            openOutput = {
                object : PlatformPlaybackOutput {
                    override fun play() = Unit
                    override fun discard() { outputEvents.add("discard") }
                    override fun release() = Unit
                    override fun write(pcm: ShortArray, offset: Int, count: Int): Int {
                        outputEvents.add("write:${pcm[offset]}")
                        return count
                    }
                }
            },
        )
        val provider = FakeProvider()
        val focus = AndroidVoiceFocus(io, provider::create)

        fun tick(vararg samples: Int): Int {
            samples.forEach { voice.incoming.add(pcm(it)) }
            io.pumpFrame()
            return voice.incoming.size
        }

        fun expectOutput(event: String) = assertEquals(event, outputEvents.poll(5, SECONDS))
    }

    private class FakeProvider {
        var respond: (FakeRequest) -> Int = { AUDIOFOCUS_REQUEST_GRANTED }
        val requests = mutableListOf<FakeRequest>()

        fun create(onChange: (Int) -> Unit) = FakeRequest(onChange, respond).also { requests.add(it) }
    }

    private class FakeRequest(val change: (Int) -> Unit, private val respond: (FakeRequest) -> Int) :
        AndroidVoiceFocus.Request {
        var abandons = 0
        override fun request() = respond(this)
        override fun abandon() { abandons++ }
    }

    private class FakeVoice : VoicePort {
        val incoming = ArrayDeque<ShortArray>()
        var begins = 0
        var sends = 0
        var onEndTalk = {}
        @Volatile var gateOpen = false

        override fun takeVoice(): ShortArray? = incoming.pollFirst()
        override fun beginTalk(): Boolean {
            begins++
            gateOpen = true
            return true
        }

        override fun endTalk() {
            gateOpen = false
            onEndTalk()
        }
        override fun sendVoice(pcm: ShortArray): Boolean {
            assertTrue(gateOpen)
            sends++
            return true
        }
    }

    private class FakeRecord(
        private val duringRead: () -> Unit,
        private val duringStop: () -> Unit,
    ) : PlatformCaptureRecord {
        private val worker = Thread.currentThread()
        var stops = 0
        var releases = 0
        var stopThread: Thread? = null
        override fun start(commitStart: () -> Boolean) {
            commitStart()
        }
        override fun read(samples: ShortArray, offset: Int, count: Int): Int {
            duringRead()
            return count
        }

        override fun stop() {
            stopThread = Thread.currentThread()
            stops++
            duringStop()
        }

        override fun release() {
            assertEquals(worker, Thread.currentThread())
            releases++
        }
    }

    private companion object {
        fun pcm(sample: Int) = ShortArray(MutedPlayback.FrameSamples) { sample.toShort() }
    }
}
