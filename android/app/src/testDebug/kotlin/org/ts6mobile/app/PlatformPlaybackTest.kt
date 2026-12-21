package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PlatformPlaybackTest {
    private val sessions = mutableListOf<Session>()

    @After
    fun stopWorkers() {
        sessions.forEach { it.closeAndJoin() }
    }

    @Test(timeout = 15000)
    fun retainsOnePendingFrameAndResumesPartialWritesAtTheSampleOffset() {
        val results = ArrayDeque(listOf(320, 0, 640, 960))
        val output = TestOutput(writeResult = { results.removeFirst() })
        val session = session(output)
        val sink = session.sink
        sink.offer(0, pcm(-500))
        sink.drain()
        output.expect("play", "write:-500:0:960")

        sink.offer(0, pcm(100))
        sink.offer(0, pcm(200))
        sink.offer(1, pcm(300))
        sink.offer(0, ShortArray(MutedPlayback.FrameSamples - 1))
        sink.drain()
        output.expect("write:-500:320:640")
        sink.drain()
        output.expect("write:-500:320:640")
        sink.drain()
        output.expect("write:200:0:960")

        sink.close()
        session.expectStopped("discard", "release")
    }

    @Test(timeout = 15000)
    fun cancelAllowsFreshPumpsAndFocusLossDiscardsWithoutResuming() {
        val output = TestOutput(writeResult = { 120 })
        val session = session(output)
        val sink = session.sink
        val voice = ListenOnlyVoice()
        val playback = MutedPlayback(voice, sink)
        voice.incoming = pcm(-100)
        playback.pumpFrame()
        sink.drain()
        output.expect("play", "write:-100:0:960")
        sink.offer(0, pcm(-200))
        playback.cancel()
        output.expect("discard")

        voice.incoming = pcm(500)
        playback.pumpFrame()
        sink.flush(0)
        sink.flush(1)
        sink.offer(0, pcm(-300))
        sink.drain()
        output.expect("play", "write:500:0:960")
        assertEquals(MutedPlayback.TalkState.MUTED, playback.talkState)

        sink.offer(1, pcm(600))
        playback.onFocusLost()
        sink.offer(1, pcm(700))
        output.expect("discard")
        sink.close()
        session.expectStopped("release")
    }

    @Test(timeout = 15000)
    fun flushAndCloseWakeTheOwnedWorkerWithoutAnotherDrain() {
        val output = TestOutput()
        val session = session(output, onFailure = { output.events.add("failed") })
        val sink = session.sink
        sink.offer(0, pcm(10))
        sink.drain()
        output.expect("play", "write:10:0:960")

        sink.flush(1)
        output.expect("discard")
        sink.offer(1, pcm(20))
        sink.drain()
        output.expect("play", "write:20:0:960")

        sink.offer(1, pcm(30))
        sink.close()
        session.expectStopped("discard", "release")
    }

    @Test(timeout = 15000)
    fun startupValidationFailureNotifiesBeforeReleaseEvenIfOpeningOverlapsFlush() {
        val opening = Gate()
        val output = TestOutput(onCheckInitialized = { error("Invalid output") })
        val session = session(
            output, onOpen = opening::block, onFailure = { output.events.add("failed") },
        )
        val sink = session.sink
        sink.offer(0, pcm(10))
        sink.drain()
        try {
            opening.awaitEntry()
            sink.flush(1)
        } finally {
            opening.open()
        }

        session.expectStopped("failed", "release")
        opening.assertOpenedInTime()
    }

    @Test(timeout = 15000)
    fun flushDuringStartFencesTheFinalWrite() {
        val starting = Gate()
        val output = TestOutput(onPlay = starting::block)
        val session = session(output)
        val sink = session.sink
        sink.offer(0, pcm(10))
        sink.drain()
        try {
            starting.awaitEntry()
            sink.flush(1)
            sink.offer(1, pcm(20))
            sink.drain()
        } finally {
            starting.open()
        }

        output.expect("play", "discard", "play", "write:20:0:960")
        sink.close()
        session.expectStopped("discard", "release")
        starting.assertOpenedInTime()
    }

    @Test(timeout = 15000)
    fun closeSupersedesAFlushPublishedWhileTheWorkerCannotReceiveItsSignal() {
        val starting = Gate()
        val output = TestOutput(onPlay = starting::block)
        val session = session(output)
        val sink = session.sink
        sink.offer(0, pcm(10))
        sink.drain()
        try {
            starting.awaitEntry()
            sink.flush(1)
            sink.offer(1, pcm(20))
            sink.drain()
            sink.close()
        } finally {
            starting.open()
        }

        // The worker has no queued task to deliver either signal after play returns.
        session.expectStopped("play", "discard", "release")
        starting.assertOpenedInTime()
    }

    @Test(timeout = 15000)
    fun closeDuringDiscardAndReleaseReturnsWithoutWaitingAndReleasesOnce() {
        val discarding = Gate()
        val releasing = Gate()
        val output = TestOutput(onDiscard = discarding::block, onRelease = releasing::block)
        val session = session(output)
        val sink = session.sink
        sink.offer(0, pcm(10))
        sink.drain()
        try {
            output.expect("play", "write:10:0:960")
            sink.flush(1)
            discarding.awaitEntry()
            sink.close()
            sink.close()
            sink.flush(2)
            sink.offer(2, pcm(20))
            sink.drain()
            discarding.open()
            releasing.awaitEntry()
            sink.close()
            sink.drain()
        } finally {
            discarding.open()
            releasing.open()
        }

        session.expectStopped("discard", "release")
        discarding.assertOpenedInTime()
        releasing.assertOpenedInTime()
    }

    @Test(timeout = 15000)
    fun invalidOrThrowingWritesRetireAndReleaseOutputDespiteNewWork() {
        val failures = listOf<(Int) -> Int>({ -6 }, { it + 1 }, { error("Write failed") })
        for (failure in failures) {
            lateinit var sink: PlatformPlayback
            val output = TestOutput(writeResult = {
                sink.flush(1)
                sink.offer(1, pcm(20))
                sink.drain()
                failure(it)
            })
            val session = session(output, onFailure = { output.events.add("failed") })
            sink = session.sink
            sink.offer(0, pcm(10))
            sink.drain()

            output.expect("play", "write:10:0:960", "failed", "discard", "release")
            sink.offer(1, pcm(30))
            sink.drain()
            session.expectStopped()
        }
    }

    @Test(timeout = 15000)
    fun discardFailureStillReleasesAndPreventsResuming() {
        val output = TestOutput(onDiscard = { error("Discard failed") })
        val session = session(output, onFailure = { output.events.add("failed") })
        val sink = session.sink
        sink.offer(0, pcm(10))
        sink.drain()
        output.expect("play", "write:10:0:960")

        sink.flush(1)
        sink.offer(1, pcm(20))
        sink.drain()

        output.expect("discard", "failed", "release")
        session.expectStopped()
    }

    @Test(timeout = 15000)
    fun closeDuringOpenSkipsStartAndReleasesOnTheWorker() {
        val opening = Gate()
        val output = TestOutput()
        val session = session(output, onOpen = opening::block)
        val sink = session.sink
        sink.offer(0, pcm(10))
        sink.drain()
        try {
            opening.awaitEntry()
            sink.close()
            sink.close()
            sink.flush(1)
            sink.offer(1, pcm(20))
            sink.drain()
        } finally {
            opening.open()
        }

        session.expectStopped("release")
        opening.assertOpenedInTime()
    }

    private fun pcm(sample: Short) = ShortArray(MutedPlayback.FrameSamples) { sample }

    private fun session(
        output: TestOutput,
        onOpen: () -> Unit = {},
        onFailure: () -> Unit = {},
    ): Session = Session(output, onOpen, onFailure).also { sessions.add(it) }

    private class Session(private val output: TestOutput, onOpen: () -> Unit, onFailure: () -> Unit) {
        val sink = PlatformPlayback(onFailure = onFailure) {
            output.worker = Thread.currentThread()
            onOpen()
            output
        }

        fun closeAndJoin() {
            sink.close()
            if (output.worker != null) awaitTermination()
        }

        fun expectStopped(vararg finalCalls: String) {
            awaitTermination()
            assertEquals(finalCalls.toList(), output.events.toList())
        }

        private fun awaitTermination() {
            val worker = checkNotNull(output.worker)
            worker.join(SECONDS.toMillis(5))
            assertFalse("Playback worker did not terminate", worker.isAlive)
        }
    }

    private class Gate {
        private val entered = CountDownLatch(1)
        private val proceed = CountDownLatch(1)
        private var timedOut = false

        fun block() {
            entered.countDown()
            if (!proceed.await(5, SECONDS)) timedOut = true
        }

        fun awaitEntry() {
            assertTrue("Worker did not enter the platform call", entered.await(5, SECONDS))
        }

        fun open() = proceed.countDown()

        fun assertOpenedInTime() {
            assertFalse("Producer waited for a blocked platform call", timedOut)
        }
    }

    private class TestOutput(
        private val onCheckInitialized: () -> Unit = {},
        private val writeResult: (Int) -> Int = { it },
        private val onPlay: () -> Unit = {},
        private val onDiscard: () -> Unit = {},
        private val onRelease: () -> Unit = {},
    ) : PlatformPlaybackOutput {
        @Volatile
        var worker: Thread? = null
        val events = LinkedBlockingQueue<String>()

        fun expect(vararg expected: String) {
            expected.forEach { assertEquals(it, events.poll(5, SECONDS)) }
        }

        private fun record(event: String) {
            check(Thread.currentThread() === worker)
            events.add(event)
        }

        override fun checkInitialized() = onCheckInitialized()

        override fun play() {
            record("play")
            onPlay()
        }

        override fun write(pcm: ShortArray, offset: Int, count: Int): Int {
            record("write:${pcm.first()}:$offset:$count")
            return writeResult(count)
        }

        override fun discard() {
            record("discard")
            onDiscard()
        }

        override fun release() {
            record("release")
            onRelease()
        }
    }

    private class ListenOnlyVoice : VoicePort {
        var incoming: ShortArray? = null

        override fun takeVoice(): ShortArray? = incoming.also { incoming = null }
        override fun sendVoice(pcm: ShortArray): Boolean = error("Unexpected transmit")
        override fun beginTalk(): Boolean = error("Unexpected talk")
        override fun endTalk() = Unit
    }
}
