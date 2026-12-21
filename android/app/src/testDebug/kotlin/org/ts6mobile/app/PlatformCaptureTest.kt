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
    fun opensOnlyAfterPermissionAndPlaybackAuthorizeAFreshPress() {
        val f = Fixture()
        f.capture.pumpFrame()
        f.permission = false
        assertFalse(f.capture.press())
        f.permission = true
        f.capture.pumpFrame()
        assertEquals(0, f.voice.begins)
        assertEquals(0, f.opens)

        f.voice.allowBegin = false
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        f.voice.allowBegin = true
        f.capture.pumpFrame()
        assertEquals(1, f.voice.begins)
        assertEquals(0, f.opens)

        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        assertArrayEquals(pcm(9), f.voice.sent.single())
        f.capture.closeOnWorker()
    }

    @Test
    fun permissionLostBeforeOpeningRetiresTheQueuedPress() {
        val f = Fixture()
        assertTrue(f.capture.press())
        f.permission = false
        f.capture.pumpFrame()
        f.permission = true
        f.capture.pumpFrame()

        assertEquals(0, f.opens)
        assertTrue(f.voice.sent.isEmpty())
        f.capture.closeOnWorker()
    }

    @Test
    fun permissionRevokedDuringReadRequiresAnotherDownAfterRegain() {
        val f = Fixture()
        f.record.duringRead = { f.permission = false }
        assertTrue(f.capture.press())
        f.capture.pumpFrame()

        assertTrue(f.voice.sent.isEmpty())
        assertEquals(1, f.record.releases)
        assertArrayEquals(pcm(0), f.record.buffer)
        f.permission = true
        f.capture.pumpFrame()
        assertEquals(1, f.opens)

        f.records.add(Record())
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        assertEquals(2, f.opens)
        assertArrayEquals(pcm(9), f.voice.sent.single())
        f.capture.closeOnWorker()
    }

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
    fun retirementDuringRecorderPreflightPreventsStartCommit() {
        val retirements = listOf<(PlatformCapture) -> Unit>(
            PlatformCapture::cancel,
            PlatformCapture::requestClose,
            PlatformCapture::retireOnOutputFailure,
        )
        for (retire in retirements) {
            val f = Fixture()
            val preparing = CountDownLatch(1)
            val finishPreflight = CountDownLatch(1)
            f.record.beforeStart = {
                preparing.countDown()
                assertTrue(finishPreflight.await(5, SECONDS))
            }
            assertTrue(f.capture.press())
            val worker = runOnThread { f.capture.pumpFrame() }
            try {
                assertTrue(preparing.await(5, SECONDS))
                assertTrue(f.voice.gateOpen)
                runOnThread { retire(f.capture) }.get(2, SECONDS)
                assertFalse(f.voice.gateOpen)
                assertFalse(f.capture.press())
                assertEquals(0, f.record.releases)
            } finally {
                finishPreflight.countDown()
                worker.get(5, SECONDS)
            }
            f.capture.closeOnWorker()
            assertEquals(0, f.record.starts)
            assertEquals(0, f.record.reads)
            assertEquals(0, f.record.stops)
            assertEquals(1, f.record.releases)
            assertTrue(f.voice.sent.isEmpty())
        }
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
                assertFalse(f.capture.press())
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
    fun controlStopUnblocksPendingReadAndWorkerReleasesAfterItReturns() {
        val retireActions = listOf<(PlatformCapture) -> Unit>(
            PlatformCapture::release,
            PlatformCapture::cancel,
            { it.onFocusLost() },
            PlatformCapture::requestClose,
            PlatformCapture::retireOnOutputFailure,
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
                val stopper = requireNotNull(f.record.stoppedBy)
                assertFalse(stopper === Thread.currentThread())
                assertFalse(stopper === workerThread)
                stopper.awaitExit()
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
            val stopping = CountDownLatch(1)
            val pauseRead: () -> Unit = {
                paused.countDown()
                assertTrue(finishRead.await(5, SECONDS))
            }
            if (beforeRecorderAccess) f.record.beforeRead = pauseRead else f.record.duringRead = pauseRead
            f.record.failStop = true
            f.record.duringStop = {
                assertFalse(f.voice.gateOpen)
                stopping.countDown()
            }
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
                assertTrue(stopping.await(5, SECONDS))
                requireNotNull(f.record.stoppedBy).awaitExit()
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

    @Test(timeout = 15000)
    fun workerFinishesWhileControlStopOwnsRecorderAndReleaseFollowsStop() {
        val f = Fixture()
        val reading = CountDownLatch(1)
        val finishRead = CountDownLatch(1)
        val stopping = CountDownLatch(1)
        val finishStop = CountDownLatch(1)
        f.record.duringRead = {
            reading.countDown()
            assertTrue(finishRead.await(5, SECONDS))
        }
        f.record.duringStop = {
            stopping.countDown()
            assertTrue(finishStop.await(5, SECONDS))
        }
        assertTrue(f.capture.press())
        val worker = runOnThread { f.capture.pumpFrame() }
        assertTrue(reading.await(5, SECONDS))
        val control = runOnThread { f.capture.cancel() }
        try {
            assertTrue(stopping.await(5, SECONDS))
            control.get(2, SECONDS)
            assertFalse(f.capture.press())
            runOnThread { f.capture.requestClose() }.get(2, SECONDS)
            finishRead.countDown()
            worker.get(2, SECONDS)
            assertFalse(f.voice.gateOpen)
            assertEquals(0, f.record.releases)
            assertArrayEquals(pcm(0), f.record.buffer)
        } finally {
            finishRead.countDown()
            finishStop.countDown()
            control.get(5, SECONDS)
            requireNotNull(f.record.stoppedBy).awaitExit()
        }

        f.capture.closeOnWorker()
        assertEquals(1, f.record.stops)
        assertEquals(1, f.record.releases)
        assertTrue(f.voice.sent.isEmpty())
    }

    @Test
    fun stopFailureWithoutPendingReadClosesCaptureAndWorkerWipesAndReleases() {
        val f = Fixture()
        f.record.count = 400
        f.record.failStop = true
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        f.capture.cancel()
        assertFalse(f.capture.press())
        assertEquals(0, f.playbackCloses)
        assertEquals(0, f.record.stops)
        assertEquals(0, f.record.releases)

        f.capture.pumpFrame()
        assertEquals(1, f.playbackCloses)
        assertFalse(f.capture.press())
        f.capture.closeOnWorker()
        f.capture.closeOnWorker()
        assertEquals(1, f.record.stops)
        assertEquals(1, f.record.releases)
        assertArrayEquals(pcm(0), f.record.buffer)
        assertTrue(f.voice.sent.isEmpty())
    }

    @Test
    fun releaseOrCancelDuringReadDropsOldFrameAndRequiresFreshPressAfterCleanup() {
        for (retire in listOf(PlatformCapture::release, PlatformCapture::cancel)) {
            val f = Fixture()
            val fresh = Record(value = -12)
            f.records.add(fresh)
            val stopping = CountDownLatch(1)
            f.record.duringStop = { stopping.countDown() }
            f.record.duringRead = {
                retire(f.capture)
                assertTrue(stopping.await(5, SECONDS))
                requireNotNull(f.record.stoppedBy).awaitExit()
                assertEquals(1, f.record.stops)
                assertEquals(0, f.record.releases)
                assertFalse(f.capture.press())
            }

            assertTrue(f.capture.press())
            f.capture.pumpFrame()
            assertTrue(f.voice.sent.isEmpty())
            assertEquals(1, f.record.stops)
            assertEquals(1, f.record.releases)
            assertArrayEquals(pcm(0), f.record.buffer)
            assertEquals(0, fresh.starts)

            assertTrue(f.capture.press())
            f.capture.pumpFrame()
            assertArrayEquals(pcm(-12), f.voice.sent.single())
            assertArrayEquals(pcm(0), fresh.buffer)
            f.capture.closeOnWorker()
        }
    }

    @Test
    fun combinesShortReadsAndDiscardsPartialsOnAnEmptyReadOrNewPress() {
        val f = Fixture()
        f.record.count = 400
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        assertTrue(f.voice.sent.isEmpty())
        f.record.count = 0
        f.capture.pumpFrame()
        assertArrayEquals(pcm(0), f.record.buffer)

        f.record.count = 400
        f.capture.pumpFrame()
        assertTrue(f.voice.sent.isEmpty())
        f.record.value = -15
        f.record.count = 560
        f.capture.pumpFrame()
        assertArrayEquals(ShortArray(960) { if (it < 400) 9 else -15 }, f.voice.sent.single())

        f.record.count = 400
        f.capture.pumpFrame()
        f.capture.release()
        val fresh = Record(value = 27)
        f.records.add(fresh)
        assertFalse(f.capture.press())
        f.capture.pumpFrame()
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        assertEquals(1, f.record.releases)
        assertEquals(2, f.voice.sent.size)
        assertArrayEquals(pcm(27), f.voice.sent.last())
        f.capture.closeOnWorker()
    }

    @Test
    fun startFailureAndNegativeReadEachReleaseTheRecordWithoutRetry() {
        val f = Fixture()
        f.record.failStart = true
        val failedRead = Record().apply { count = -6 }
        f.records.add(failedRead)
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        f.capture.pumpFrame()
        assertEquals(1, f.opens)
        assertEquals(0, f.record.reads)
        assertEquals(1, f.record.stops)
        assertEquals(1, f.record.releases)

        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        f.capture.pumpFrame()
        assertEquals(2, f.opens)
        assertEquals(1, failedRead.reads)
        assertEquals(1, failedRead.stops)
        assertEquals(1, failedRead.releases)
        assertTrue(f.voice.sent.isEmpty())
        f.capture.closeOnWorker()
    }

    private fun runOnThread(action: () -> Unit): FutureTask<Unit> =
        FutureTask<Unit> { action() }.also { task ->
            Thread(task).apply { isDaemon = true }.start()
        }

    private fun Thread.awaitExit() {
        join(SECONDS.toMillis(5))
        assertFalse(isAlive)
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
        var stoppedBy: Thread? = null
        var releasedBy: Thread? = null
        var failStart = false
        var failStop = false
        var beforeStart: () -> Unit = {}
        var duringStart: () -> Unit = {}
        var beforeRead: () -> Unit = {}
        var duringRead: () -> Unit = {}
        var duringStop: () -> Unit = {}
        var duringRelease: () -> Unit = {}

        override fun start(commitStart: () -> Boolean) {
            beforeStart()
            if (!commitStart()) return
            starts++
            duringStart()
            check(!failStart)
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
            stoppedBy = Thread.currentThread()
            duringStop()
            check(!failStop)
        }
        override fun release() {
            assertEquals(0, releases)
            releases++
            releasedBy = Thread.currentThread()
            duringRelease()
        }
    }

    private fun pcm(value: Short) = ShortArray(MutedPlayback.FrameSamples) { value }
}
