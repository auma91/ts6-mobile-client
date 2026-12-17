package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.FutureTask
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.atomic.AtomicReference
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class PlatformPlaybackTest {
    private val output = TestOutput()
    private val inlineWorker = Executor { it.run() }
    private val sink = PlatformPlayback(inlineWorker) { output }

    @After
    fun closePlayback() {
        sink.close()
    }

    @Test
    fun retainsOnePendingFrameAndResumesPartialWritesAtTheSampleOffset() {
        val samples = MutedPlayback.FrameSamples
        output.writeResult = { 320 }
        sink.offer(0, pcm(-500))
        assertTrue(output.events.isEmpty())
        sink.drain()

        sink.offer(0, pcm(100))
        sink.offer(0, pcm(200))
        sink.offer(1, pcm(300))
        sink.offer(0, ShortArray(samples - 1))
        output.writeResult = { 0 }
        sink.drain()
        output.writeResult = { it }
        sink.drain()
        sink.drain()
        sink.drain()

        assertEquals(
            listOf(
                "play", "write:-500:0:960", "write:-500:320:640",
                "write:-500:320:640", "write:200:0:960",
            ),
            output.events,
        )
    }

    @Test
    fun cancelAndFocusLossDiscardThePartialFrameAndDropStaleOffers() {
        val voice = ListenOnlyVoice()
        val playback = MutedPlayback(voice, sink)
        val cancellations = listOf(MutedPlayback::cancel, MutedPlayback::onFocusLost)

        for ((index, cancel) in cancellations.withIndex()) {
            val epoch = index.toLong()
            voice.incoming = pcm(-100)
            playback.pumpFrame()
            output.writeResult = {
                sink.offer(epoch, pcm(-200))
                cancel(playback)
                sink.offer(epoch, pcm(-300))
                120
            }
            sink.drain()
            sink.drain()
        }

        assertEquals(
            listOf("play", "write:-100:0:960", "discard", "play", "write:-100:0:960", "discard"),
            output.events,
        )

        playback.onFocusGained()
        playback.pumpFrame()
        voice.incoming = pcm(500)
        playback.pumpFrame()
        sink.flush(1)
        sink.flush(2)
        output.writeResult = { it }
        sink.drain()

        assertEquals(listOf("play", "write:500:0:960"), output.events.takeLast(2))
        assertEquals(MutedPlayback.TalkState.MUTED, playback.talkState)
    }

    @Test
    fun flushAndCloseWakeIdleWorkerWithoutAnotherDrain() {
        val work = ArrayDeque<Runnable>()
        val sink = PlatformPlayback(Executor { work.add(it) }) { output }
        sink.offer(0, pcm(10))
        sink.drain()
        work.removeFirst().run()

        sink.flush(1)
        sink.offer(0, pcm(20))
        sink.offer(1, pcm(30))
        work.removeFirst().run()
        assertEquals(listOf("play", "write:10:0:960", "discard"), output.events)
        assertTrue(work.isEmpty())

        sink.drain()
        work.removeFirst().run()
        val beforeClose = listOf("play", "write:10:0:960", "discard", "play", "write:30:0:960")
        assertEquals(beforeClose, output.events)

        sink.offer(1, pcm(40))
        sink.close()
        sink.close()
        assertEquals(beforeClose, output.events)
        work.removeFirst().run()
        sink.drain()
        sink.drain()
        assertEquals(beforeClose + listOf("discard", "release"), output.events)
        assertTrue(work.isEmpty())
    }

    @Test(timeout = 10000)
    fun rejectedFlushReleasesWithoutAnotherDrainAndInvalidatesAnyQueuedTask() {
        for (queueBeforeRefusal in listOf(false, true)) {
            val refused = TestOutput()
            val caller = Thread.currentThread()
            val discarding = CountDownLatch(1)
            val finishDiscard = CountDownLatch(1)
            val released = CountDownLatch(1)
            refused.onDiscard = {
                check(Thread.currentThread() !== caller)
                discarding.countDown()
                check(finishDiscard.await(5, SECONDS))
            }
            refused.onRelease = { released.countDown() }
            val queued = ArrayDeque<Runnable>()
            var submissions = 0
            val sink = PlatformPlayback(Executor { task ->
                if (++submissions == 1) {
                    task.run()
                } else {
                    if (queueBeforeRefusal) queued.addLast(task)
                    throw RejectedExecutionException("Flush refused")
                }
            }) { refused }

            sink.offer(0, pcm(10))
            sink.drain()
            assertEquals(listOf("play", "write:10:0:960"), refused.events)
            try {
                sink.flush(1)
                assertTrue(discarding.await(5, SECONDS))
                queued.pollFirst()?.run()
                sink.close()
                sink.close()
                sink.offer(1, pcm(20))
                sink.flush(2)
                sink.offer(2, pcm(30))
            } finally {
                finishDiscard.countDown()
            }
            assertTrue(released.await(5, SECONDS))
            sink.drain()
            assertEquals(listOf("play", "write:10:0:960", "discard", "release"), refused.events)
            assertEquals(2, submissions)
        }
    }

    @Test(timeout = 10000)
    fun refusalAfterStartingFlushLetsTheRunningWorkerRelease() {
        val discarding = CountDownLatch(1)
        val finishDiscard = CountDownLatch(1)
        val discarder = AtomicReference<Thread>()
        val releaser = AtomicReference<Thread>()
        output.onDiscard = {
            discarder.set(Thread.currentThread())
            discarding.countDown()
            check(finishDiscard.await(5, SECONDS))
        }
        output.onRelease = { releaser.set(Thread.currentThread()) }
        var submissions = 0
        var flushTask: FutureTask<Unit>? = null
        val sink = PlatformPlayback(Executor { task ->
            if (++submissions == 1) {
                task.run()
            } else {
                val started = FutureTask<Unit> { task.run() }
                flushTask = started
                Thread(started).apply { isDaemon = true }.start()
                check(discarding.await(5, SECONDS))
                throw RejectedExecutionException("Flush refused after starting")
            }
        }) { output }

        sink.offer(0, pcm(10))
        sink.drain()
        try {
            sink.flush(1)
            sink.close()
            sink.offer(1, pcm(20))
            sink.drain()
            assertEquals(listOf("play", "write:10:0:960", "discard"), output.events)
        } finally {
            finishDiscard.countDown()
        }
        checkNotNull(flushTask).get(5, SECONDS)
        assertEquals(listOf("play", "write:10:0:960", "discard", "release"), output.events)
        assertSame(discarder.get(), releaser.get())
        assertEquals(2, submissions)
    }

    @Test
    fun flushDuringStartFencesTheFinalWrite() {
        output.onPlay = { sink.flush(1) }
        sink.offer(0, pcm(10))
        sink.drain()

        assertEquals(listOf("play", "discard"), output.events)
    }

    @Test
    fun negativeOrThrowingWritesRetireAndReleaseTheOutputExactlyOnce() {
        val failures = listOf<(Int) -> Int>({ -6 }, { error("Write failed") })
        for (failure in failures) {
            val failed = TestOutput()
            val sink = PlatformPlayback(inlineWorker) { failed }
            failed.writeResult = {
                sink.flush(1)
                failure(it)
            }
            sink.offer(0, pcm(10))
            sink.drain()

            sink.offer(0, pcm(20))
            sink.flush(1)
            sink.offer(1, pcm(30))
            sink.drain()
            sink.close()
            sink.drain()

            assertEquals(listOf("play", "write:10:0:960", "discard", "release"), failed.events)
        }
    }

    @Test
    fun discardFailureStillReleasesAndPreventsResuming() {
        sink.offer(0, pcm(10))
        sink.drain()
        output.onDiscard = { error("Discard failed") }

        sink.flush(1)
        sink.offer(1, pcm(20))
        sink.drain()
        sink.close()
        sink.drain()

        assertEquals(listOf("play", "write:10:0:960", "discard", "release"), output.events)
    }

    @Test(timeout = 10000)
    fun closeDuringTrackCreationDoesNotStartPlaybackAndReleasesOnlyOnTheWorker() {
        val opening = CountDownLatch(1)
        val finishOpening = CountDownLatch(1)
        val sink = PlatformPlayback(inlineWorker) {
            opening.countDown()
            check(finishOpening.await(5, SECONDS))
            output
        }
        sink.offer(0, pcm(10))
        val worker = FutureTask<Unit> {
            sink.drain()
            sink.drain()
        }
        Thread(worker).apply { isDaemon = true }.start()

        try {
            assertTrue(opening.await(5, SECONDS))
            sink.close()
            sink.close()
            sink.flush(1)
            sink.offer(1, pcm(20))
        } finally {
            finishOpening.countDown()
        }
        worker.get(5, SECONDS)

        assertEquals(listOf("release"), output.events)
    }

    private fun pcm(sample: Short) = ShortArray(MutedPlayback.FrameSamples) { sample }

    private class TestOutput : PlatformPlaybackOutput {
        val events = mutableListOf<String>()
        var writeResult: (Int) -> Int = { it }
        var onPlay: () -> Unit = {}
        var onDiscard: () -> Unit = {}
        var onRelease: () -> Unit = {}

        override fun play() {
            events.add("play")
            onPlay()
        }

        override fun write(pcm: ShortArray, offset: Int, count: Int): Int {
            events.add("write:${pcm.first()}:$offset:$count")
            return writeResult(count)
        }

        override fun discard() {
            events.add("discard")
            onDiscard()
        }

        override fun release() {
            events.add("release")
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
