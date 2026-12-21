package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PlatformCaptureTest {
    @Test
    fun focusLossDuringOpenRecoversListeningOnlyOnMatchingGain() {
        val f = Fixture()
        var loss: MutedPlayback.FocusLossToken? = null
        f.duringOpen = {
            loss = f.capture.onFocusLost()
            assertEquals(0, f.record.releases)
        }
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        f.capture.pumpFrame()

        assertEquals(1, f.opens)
        assertEquals(0, f.record.starts)
        assertEquals(0, f.record.reads)
        assertEquals(0, f.record.stops)
        assertEquals(1, f.record.releases)
        assertTrue(f.voice.sent.isEmpty())

        val current = requireNotNull(f.capture.onFocusLost())
        f.capture.onFocusGained(requireNotNull(loss))
        assertFalse(f.capture.press())
        f.voice.incoming.add(pcm(-10))
        f.capture.pumpFrame()
        assertNull(f.sink.take())

        f.voice.incoming.add(pcm(-20))
        f.capture.onFocusGained(current)
        f.capture.pumpFrame()
        assertNull(f.sink.take())
        f.voice.incoming.add(pcm(30))
        f.capture.pumpFrame()
        assertArrayEquals(pcm(30), f.sink.take())
        assertEquals(MutedPlayback.TalkState.MUTED, f.playback.talkState)
        assertEquals(1, f.voice.begins)
        assertEquals(1, f.opens)
        assertTrue(f.voice.sent.isEmpty())

        f.duringOpen = {}
        f.records.add(Record(value = 17))
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        assertArrayEquals(pcm(17), f.voice.sent.single())
        f.capture.closeOnWorker()
    }

    @Test(timeout = 15000)
    fun closeDuringFinalPermissionCheckPreventsStartAndReopen() {
        val f = Fixture()
        val beforeStart = CountDownLatch(1)
        val finishPermissionCheck = CountDownLatch(1)
        f.duringOpen = {
            f.beforePermissionCheck = {
                beforeStart.countDown()
                assertTrue(finishPermissionCheck.await(5, SECONDS))
            }
        }
        assertTrue(f.capture.press())
        val worker = FutureTask<Unit> { f.capture.pumpFrame() }
        Thread(worker).apply { isDaemon = true }.start()

        try {
            assertTrue(beforeStart.await(5, SECONDS))
            f.capture.requestClose()
            assertFalse(f.voice.gateOpen)
            assertFalse(f.capture.press())
            assertNull(f.capture.onFocusLost())
            assertEquals(1, f.playbackCloses)
            assertEquals(0, f.record.releases)
        } finally {
            finishPermissionCheck.countDown()
            worker.get(5, SECONDS)
        }

        f.capture.pumpFrame()
        f.capture.closeOnWorker()
        assertEquals(1, f.playbackCloses)
        assertEquals(1, f.opens)
        assertEquals(0, f.record.starts)
        assertEquals(0, f.record.reads)
        assertEquals(0, f.record.stops)
        assertEquals(1, f.record.releases)
        assertTrue(f.voice.sent.isEmpty())
    }

    @Test(timeout = 15000)
    fun controlStopUnblocksPendingReadAndWorkerReleasesAfterItReturns() {
        val retireActions = listOf<(PlatformCapture) -> Unit>(
            PlatformCapture::release,
            PlatformCapture::cancel,
            { it.onFocusLost() },
            PlatformCapture::requestClose,
        )
        for (retire in retireActions) {
            val f = Fixture()
            val reading = CountDownLatch(1)
            val stopped = CountDownLatch(1)
            val finishRead = CountDownLatch(1)
            f.record.duringRead = {
                reading.countDown()
                assertTrue(stopped.await(5, SECONDS))
                assertTrue(finishRead.await(5, SECONDS))
            }
            f.record.duringStop = {
                assertFalse(f.voice.gateOpen)
                stopped.countDown()
            }
            assertTrue(f.capture.press())
            val worker = FutureTask<Unit> { f.capture.pumpFrame() }
            val workerThread = Thread(worker).apply {
                isDaemon = true
                start()
            }

            try {
                assertTrue(reading.await(5, SECONDS))
                retire(f.capture)
                assertTrue(stopped.await(5, SECONDS))
                assertEquals(1, f.record.stops)
                assertEquals(0, f.record.releases)
                assertFalse(worker.isDone)
            } finally {
                finishRead.countDown()
                worker.get(5, SECONDS)
            }

            f.capture.pumpFrame()
            f.capture.closeOnWorker()
            assertEquals(1, f.opens)
            assertEquals(1, f.record.stops)
            assertEquals(1, f.record.releases)
            assertEquals(workerThread, f.record.releasedBy)
            assertArrayEquals(pcm(0), f.record.buffer)
            assertTrue(f.voice.sent.isEmpty())
        }
    }

    private class Fixture {
        val voice = Voice()
        val sink = BufferedPlaybackSink()
        val playback = MutedPlayback(voice, sink)
        val record = Record()
        val records = ArrayDeque<PlatformCaptureRecord>().apply { add(record) }
        var permission = true
        var opens = 0
        var playbackCloses = 0
        var beforePermissionCheck: () -> Unit = {}
        var duringOpen: () -> Unit = {}
        val capture = PlatformCapture(
            playback,
            hasMicPermission = {
                beforePermissionCheck()
                permission
            },
            closePlayback = {
                playbackCloses++
                playback.close()
            },
            openRecord = {
                opens++
                duringOpen()
                records.removeFirst()
            },
        )
    }

    private class Voice : VoicePort {
        var allowBegin = true
        var begins = 0
        @Volatile
        var gateOpen = false
        val incoming = ArrayDeque<ShortArray>()
        val sent = mutableListOf<ShortArray>()
        override fun beginTalk(): Boolean {
            begins++
            gateOpen = allowBegin
            return allowBegin
        }
        override fun takeVoice(): ShortArray? = incoming.pollFirst()
        override fun sendVoice(pcm: ShortArray): Boolean {
            check(gateOpen)
            sent.add(pcm.copyOf())
            return true
        }
        override fun endTalk() {
            gateOpen = false
        }
    }

    private class Record(var value: Short = 9) : PlatformCaptureRecord {
        var buffer: ShortArray? = null
        var count = MutedPlayback.FrameSamples
        var starts = 0
        var reads = 0
        var stops = 0
        var releases = 0
        var releasedBy: Thread? = null
        var failStart = false
        var failStop = false
        var duringRead: () -> Unit = {}
        var duringStop: () -> Unit = {}

        override fun start() {
            starts++
            check(!failStart)
        }
        override fun read(samples: ShortArray, offset: Int, count: Int): Int {
            reads++
            buffer = samples
            val result = minOf(this.count, count)
            if (result > 0) samples.fill(value, offset, offset + result)
            duringRead()
            return result
        }
        override fun stop() {
            check(stops == 0 && releases == 0)
            stops++
            duringStop()
            check(!failStop)
        }
        override fun release() {
            check(releases == 0)
            releases++
            releasedBy = Thread.currentThread()
        }
    }

    private fun pcm(value: Short) = ShortArray(MutedPlayback.FrameSamples) { value }
}
