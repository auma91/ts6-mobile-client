package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidVoiceIOTest {
    @Test(timeout = 15000)
    fun oneTickHandlesBothDirectionsAndOnlyMatchingFocusGainRecoversListening() {
        val f = Fixture()
        try {
            f.permission = false
            assertFalse(f.io.press())
            f.voice.incoming.add(pcm(10))
            f.io.pumpFrame()
            f.output.expect("play", "write:10")
            assertEquals(1, f.voice.polls)
            assertEquals(0, f.records.size)
            assertEquals(0, f.voice.begins)

            f.permission = true
            assertTrue(f.io.press())
            f.voice.incoming.add(pcm(20))
            f.io.pumpFrame()
            f.output.expect("write:20")
            assertEquals(2, f.voice.polls)
            assertEquals(1, f.records.single().reads)
            assertEquals(listOf(1.toShort()), f.voice.sent)

            val stale = requireNotNull(f.io.onFocusLost())
            assertFalse(f.voice.gateOpen)
            f.output.expect("discard")
            val current = requireNotNull(f.io.onFocusLost())
            f.io.onFocusGained(stale)
            assertFalse(f.io.press())
            f.voice.incoming.add(pcm(-10))
            f.io.pumpFrame()
            assertEquals(1, f.records.single().releases)
            assertEquals(3, f.voice.polls)

            f.voice.incoming.add(pcm(-20))
            f.io.onFocusGained(current)
            f.io.pumpFrame()
            assertTrue(f.voice.incoming.isEmpty())
            f.voice.incoming.add(pcm(30))
            f.io.pumpFrame()
            f.output.expect("play", "write:30")
            assertEquals(1, f.voice.begins)
            assertEquals(1, f.records.size)
            assertEquals(listOf(1.toShort()), f.voice.sent)

            assertTrue(f.io.press())
            f.io.pumpFrame()
            assertEquals(listOf(1.toShort(), 2.toShort()), f.voice.sent)
            f.io.requestClose()
            assertFalse(f.voice.gateOpen)
            assertFalse(f.io.press())
            f.output.expect("discard", "release")
        } finally {
            f.io.closeOnWorker()
        }
        assertEquals(listOf(1, 1), f.records.map { it.releases })
    }

    @Test
    fun releaseCancelAndMuteKeepCaptureRetiredUntilAnotherPress() {
        val f = Fixture()
        try {
            for ((index, retire) in listOf(f.io::release, f.io::cancel, f.io::mute).withIndex()) {
                assertTrue(f.io.press())
                f.io.pumpFrame()
                assertTrue(f.voice.gateOpen)
                retire()
                assertFalse(f.voice.gateOpen)
                f.io.pumpFrame()
                assertEquals(index + 1, f.records.size)
                assertEquals(index + 1, f.voice.sent.size)
                assertEquals(1, f.records.last().releases)
            }
        } finally {
            f.io.closeOnWorker()
        }
    }

    @Test(timeout = 15000)
    fun closeRequestInterruptsPendingReadOffControlAndWorkerReleasesAfterRead() {
        val readStarted = CountDownLatch(1)
        val stopped = CountDownLatch(1)
        val finishRead = CountDownLatch(1)
        val retiringThread = Thread.currentThread()
        val f = Fixture(
            duringRead = {
                readStarted.countDown()
                assertTrue(stopped.await(5, SECONDS))
                assertTrue(finishRead.await(5, SECONDS))
            },
            duringStop = {
                assertFalse(retiringThread === Thread.currentThread())
                stopped.countDown()
            },
        )
        assertTrue(f.io.press())
        val worker = FutureTask<Unit> {
            try {
                f.io.pumpFrame()
                f.io.pumpFrame()
            } finally {
                f.io.closeOnWorker()
            }
        }
        Thread(worker).apply { isDaemon = true }.start()

        try {
            assertTrue(readStarted.await(5, SECONDS))
            assertTrue(f.voice.gateOpen)
            f.io.requestClose()
            assertFalse(f.voice.gateOpen)
            assertFalse(f.io.press())
            assertTrue(stopped.await(5, SECONDS))
            val stopper = requireNotNull(f.records.single().stoppedBy)
            stopper.join(SECONDS.toMillis(5))
            assertFalse(stopper.isAlive)
            assertFalse(worker.isDone)
            assertEquals(1, f.records.single().stops)
            assertEquals(0, f.records.single().releases)
        } finally {
            finishRead.countDown()
            worker.get(5, SECONDS)
        }
        assertTrue(f.voice.sent.isEmpty())
        val record = f.records.single()
        assertEquals(1, record.stops)
        assertEquals(1, record.releases)
    }

    @Test(timeout = 15000)
    fun terminalOutputFailureRetiresPressBeforeRecorderConstructionReturns() {
        val pressReady = CountDownLatch(1)
        val opening = CountDownLatch(1)
        val finishOpen = CountDownLatch(1)
        val failWrite = CountDownLatch(1)
        val f = Fixture(
            duringOpen = {
                opening.countDown()
                assertTrue(finishOpen.await(10, SECONDS))
            },
            writeResult = {
                assertTrue(failWrite.await(10, SECONDS))
                -6
            },
        )
        f.voice.incoming.add(pcm(30))
        val worker = FutureTask<Unit> {
            try {
                f.io.pumpFrame()
                assertTrue(pressReady.await(5, SECONDS))
                f.io.pumpFrame()
                f.io.pumpFrame()
            } finally {
                f.io.closeOnWorker()
            }
        }
        Thread(worker).apply { isDaemon = true }.start()

        try {
            f.output.expect("play", "write:30")
            assertTrue(f.io.press())
            pressReady.countDown()
            assertTrue(opening.await(5, SECONDS))
            assertTrue(f.voice.gateOpen)

            failWrite.countDown()
            f.output.expect("discard", "release")
            assertFalse(f.voice.gateOpen)
            assertFalse(f.io.press())
            assertFalse(worker.isDone)
            assertEquals(0, f.records.single().releases)
        } finally {
            pressReady.countDown()
            failWrite.countDown()
            finishOpen.countDown()
            worker.get(5, SECONDS)
        }

        assertFalse(f.io.press())
        assertTrue(f.voice.sent.isEmpty())
        val record = f.records.single()
        assertEquals(0, record.starts)
        assertEquals(0, record.reads)
        assertEquals(0, record.stops)
        assertEquals(1, record.releases)
    }

    private class Fixture(
        duringRead: () -> Unit = {},
        duringStop: () -> Unit = {},
        duringOpen: () -> Unit = {},
        writeResult: (Int) -> Int = { it },
    ) {
        val voice = TestVoice()
        val output = TestOutput(writeResult)
        val records = mutableListOf<TestRecord>()
        var permission = true
        val io = AndroidVoiceIO(
            voice,
            hasMicPermission = { permission },
            openRecord = {
                TestRecord((records.size + 1).toShort(), duringRead, duringStop).also {
                    records.add(it)
                    duringOpen()
                }
            },
            openOutput = { output },
        )
    }

    private class TestVoice : VoicePort {
        val incoming = ArrayDeque<ShortArray>()
        val sent = mutableListOf<Short>()
        var polls = 0
        var begins = 0
        @Volatile
        var gateOpen = false

        override fun takeVoice(): ShortArray? {
            polls++
            return incoming.pollFirst()
        }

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

    private class TestRecord(
        private val sample: Short,
        private val duringRead: () -> Unit,
        private val duringStop: () -> Unit,
    ) : PlatformCaptureRecord {
        private val worker = Thread.currentThread()
        var starts = 0
        var reads = 0
        var stops = 0
        var releases = 0
        var stoppedBy: Thread? = null

        override fun start(commitStart: () -> Boolean) {
            if (commitStart()) starts++
        }

        override fun read(samples: ShortArray, offset: Int, count: Int): Int {
            reads++
            samples.fill(sample, offset, offset + count)
            duringRead()
            return count
        }

        override fun stop() {
            stops++
            stoppedBy = Thread.currentThread()
            duringStop()
        }

        override fun release() {
            assertEquals(worker, Thread.currentThread())
            releases++
        }
    }

    private class TestOutput(private val writeResult: (Int) -> Int) : PlatformPlaybackOutput {
        private val events = LinkedBlockingQueue<String>()

        fun expect(vararg expected: String) {
            expected.forEach { assertEquals(it, events.poll(5, SECONDS)) }
        }

        override fun play() { events.add("play") }
        override fun discard() { events.add("discard") }
        override fun release() { events.add("release") }

        override fun write(pcm: ShortArray, offset: Int, count: Int): Int {
            events.add("write:${pcm[offset]}")
            return writeResult(count)
        }
    }

    private fun pcm(sample: Short) = ShortArray(MutedPlayback.FrameSamples) { sample }
}
