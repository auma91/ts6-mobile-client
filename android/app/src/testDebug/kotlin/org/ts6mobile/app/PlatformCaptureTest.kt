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
        val worker = runOnThread { f.capture.pumpFrame() }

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
    fun closeOrCancelReturnsWhileStartIsPendingAndWorkerDisposesWithoutReading() {
        for (retire in listOf(PlatformCapture::requestClose, PlatformCapture::cancel)) {
            val f = Fixture()
            val starting = CountDownLatch(1)
            val finishStart = CountDownLatch(1)
            f.record.duringStart = {
                starting.countDown()
                assertTrue(finishStart.await(5, SECONDS))
            }
            f.record.duringStop = { assertFalse(f.voice.gateOpen) }
            assertTrue(f.capture.press())
            val worker = runOnThread { f.capture.pumpFrame() }

            try {
                assertTrue(starting.await(5, SECONDS))
                assertTrue(f.voice.gateOpen)
                runOnThread { retire(f.capture) }.get(2, SECONDS)
                assertFalse(f.voice.gateOpen)
                assertFalse(worker.isDone)
                assertEquals(0, f.record.stops)
                assertEquals(0, f.record.releases)
            } finally {
                finishStart.countDown()
                worker.get(5, SECONDS)
            }

            f.capture.pumpFrame()
            f.capture.closeOnWorker()
            assertEquals(1, f.opens)
            assertEquals(1, f.record.starts)
            assertEquals(0, f.record.reads)
            assertEquals(1, f.record.stops)
            assertEquals(1, f.record.releases)
            assertTrue(f.voice.sent.isEmpty())
        }
    }

    @Test(timeout = 15000)
    fun failedControlStopBeforeRecorderAccessDefersRelease() =
        failedControlStopWaitsForRead(beforeRecorderAccess = true)

    @Test(timeout = 15000)
    fun failedControlStopDuringReadWaitsForReadToReturn() =
        failedControlStopWaitsForRead(beforeRecorderAccess = false)

    private fun failedControlStopWaitsForRead(beforeRecorderAccess: Boolean) {
        for (retire in listOf(PlatformCapture::cancel, PlatformCapture::requestClose)) {
            val f = Fixture()
            val paused = CountDownLatch(1)
            val finishRead = CountDownLatch(1)
            val pauseRead: () -> Unit = {
                paused.countDown()
                assertTrue(finishRead.await(5, SECONDS))
            }
            if (beforeRecorderAccess) f.record.beforeRead = pauseRead else f.record.duringRead = pauseRead
            f.record.failStop = true
            f.record.duringStop = { assertFalse(f.voice.gateOpen) }
            assertTrue(f.capture.press())
            val worker = runOnThread {
                val workerThread = Thread.currentThread()
                f.record.duringRelease = { assertEquals(workerThread, Thread.currentThread()) }
                f.capture.pumpFrame()
            }

            try {
                assertTrue(paused.await(5, SECONDS))
                runOnThread { retire(f.capture) }.get(2, SECONDS)
                assertFalse(f.voice.gateOpen)
                assertEquals(if (beforeRecorderAccess) 0 else 1, f.record.reads)
                assertEquals(0, f.record.releases)
            } finally {
                finishRead.countDown()
                worker.get(5, SECONDS)
            }

            assertFalse(f.capture.press())
            assertEquals(1, f.record.releases)
            f.capture.pumpFrame()
            f.capture.closeOnWorker()
            f.capture.closeOnWorker()
            assertEquals(1, f.playbackCloses)
            assertEquals(1, f.opens)
            assertEquals(1, f.record.starts)
            assertEquals(1, f.record.reads)
            assertEquals(1, f.record.stops)
            assertEquals(1, f.record.releases)
            assertArrayEquals(pcm(0), f.record.buffer)
            assertTrue(f.voice.sent.isEmpty())
        }
    }

    private fun runOnThread(action: () -> Unit): FutureTask<Unit> =
        FutureTask<Unit> { action() }.also { task ->
            Thread(task).apply { isDaemon = true }.start()
        }

    private class Fixture {
        val voice = Voice()
        val sink = BufferedPlaybackSink()
        val playback = MutedPlayback(voice, sink)
        val record = Record()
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
                record
            },
        )
    }

    private class Voice : VoicePort {
        var allowBegin = true
        @Volatile
        var gateOpen = false
        val incoming = ArrayDeque<ShortArray>()
        val sent = mutableListOf<ShortArray>()
        override fun beginTalk(): Boolean {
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
        var failStop = false
        var duringStart: () -> Unit = {}
        var beforeRead: () -> Unit = {}
        var duringRead: () -> Unit = {}
        var duringStop: () -> Unit = {}
        var duringRelease: () -> Unit = {}

        override fun start() {
            starts++
            duringStart()
        }
        override fun read(samples: ShortArray, offset: Int, count: Int): Int {
            beforeRead()
            assertEquals(0, releases)
            reads++
            buffer = samples
            val result = minOf(this.count, count)
            if (result > 0) samples.fill(value, offset, offset + result)
            duringRead()
            assertEquals(0, releases)
            return result
        }
        override fun stop() {
            assertEquals(0, stops)
            assertEquals(0, releases)
            stops++
            duringStop()
            check(!failStop)
        }
        override fun release() {
            assertEquals(0, releases)
            releases++
            duringRelease()
        }
    }

    private fun pcm(value: Short) = ShortArray(MutedPlayback.FrameSamples) { value }
}
