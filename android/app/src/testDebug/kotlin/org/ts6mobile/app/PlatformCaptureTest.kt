package org.ts6mobile.app

import java.util.ArrayDeque
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
    fun focusLossDuringOpenReleasesWithoutStartingOrReading() {
        val f = Fixture()
        f.duringOpen = {
            f.capture.onFocusLost()
            assertEquals(0, f.record.releases)
        }
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        f.capture.pumpFrame()

        assertEquals(1, f.opens)
        assertEquals(0, f.record.starts)
        assertEquals(0, f.record.reads)
        assertEquals(1, f.record.releases)
        assertTrue(f.voice.sent.isEmpty())
        f.capture.closeOnWorker()
    }

    @Test
    fun releaseOrCancelDuringReadDropsOldFrameAndKeepsNewPress() {
        for (retire in listOf(PlatformCapture::release, PlatformCapture::cancel)) {
            val f = Fixture()
            val fresh = Record(value = -12)
            f.records.add(fresh)
            f.record.duringRead = {
                retire(f.capture)
                assertEquals(0, f.record.stops)
                assertEquals(0, f.record.releases)
                assertTrue(f.capture.press())
            }

            assertTrue(f.capture.press())
            f.capture.pumpFrame()
            assertTrue(f.voice.sent.isEmpty())
            assertEquals(1, f.record.stops)
            assertEquals(1, f.record.releases)
            assertArrayEquals(pcm(0), f.record.buffer)
            assertEquals(0, fresh.starts)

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

    @Test
    fun workerTeardownWipesPartialAndStillReleasesWhenStopFails() {
        val f = Fixture()
        f.record.count = 400
        f.record.failStop = true
        assertTrue(f.capture.press())
        f.capture.pumpFrame()
        f.capture.requestClose()
        assertFalse(f.capture.press())
        assertEquals(0, f.record.stops)
        assertEquals(0, f.record.releases)

        f.capture.closeOnWorker()
        f.capture.closeOnWorker()
        assertEquals(1, f.record.stops)
        assertEquals(1, f.record.releases)
        assertArrayEquals(pcm(0), f.record.buffer)
        assertTrue(f.voice.sent.isEmpty())
    }

    private class Fixture {
        val voice = Voice()
        val record = Record()
        val records = ArrayDeque<PlatformCaptureRecord>().apply { add(record) }
        var permission = true
        var opens = 0
        var duringOpen: () -> Unit = {}
        val capture = PlatformCapture(MutedPlayback(voice, BufferedPlaybackSink()), { permission }) {
            opens++
            duringOpen()
            records.removeFirst()
        }
    }

    private class Voice : VoicePort {
        var allowBegin = true
        var begins = 0
        val sent = mutableListOf<ShortArray>()
        override fun beginTalk(): Boolean {
            begins++
            return allowBegin
        }
        override fun takeVoice(): ShortArray? = null
        override fun sendVoice(pcm: ShortArray): Boolean {
            sent.add(pcm.copyOf())
            return true
        }
        override fun endTalk() = Unit
    }

    private class Record(var value: Short = 9) : PlatformCaptureRecord {
        var buffer: ShortArray? = null
        var count = MutedPlayback.FrameSamples
        var starts = 0
        var reads = 0
        var stops = 0
        var releases = 0
        var failStart = false
        var failStop = false
        var duringRead: () -> Unit = {}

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
            stops++
            check(!failStop)
        }
        override fun release() {
            releases++
        }
    }

    private fun pcm(value: Short) = ShortArray(MutedPlayback.FrameSamples) { value }
}
