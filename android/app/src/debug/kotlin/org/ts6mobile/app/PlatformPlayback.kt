package org.ts6mobile.app

import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/** Platform operations are called only by the playback worker. */
internal interface PlatformPlaybackOutput {
    /** Validate startup after the worker has taken ownership for cleanup. */
    fun checkInitialized() = Unit

    fun play()

    /**
     * Write without blocking, including when the platform buffer is full.
     * Offsets, counts and successful return values are in samples. A negative value is an error.
     */
    fun write(pcm: ShortArray, offset: Int, count: Int): Int

    /** Pause playback and discard buffered samples. */
    fun discard()
    fun release()
}

/** One attempt's playout, driven by drain requests with independent flush and close wakeups. */
internal class PlatformPlayback(
    private val onFailure: () -> Unit,
    private val openOutput: () -> PlatformPlaybackOutput,
) : PlaybackSink, AutoCloseable {
    constructor(openOutput: () -> PlatformPlaybackOutput) : this({}, openOutput)

    private class Frame(val epoch: Long, val pcm: ShortArray) {
        var offset = 0
    }

    private val lock = ReentrantLock()
    private val wakeup = lock.newCondition()
    private var epoch = 0L
    private var pending: Frame? = null
    private var drainRequested = false
    private var closed = false

    // Owned by the worker.
    private var outputEpoch = 0L
    private var active: Frame? = null
    private var output: PlatformPlaybackOutput? = null
    private var playing = false

    init {
        Thread(::runWorker, "ts6-playback").apply {
            isDaemon = true
            start()
        }
    }

    override fun offer(epoch: Long, pcm: ShortArray) {
        if (pcm.size != MutedPlayback.FrameSamples) return
        lock.withLock {
            if (!closed && epoch == this.epoch) pending = Frame(epoch, pcm)
        }
    }

    override fun flush(epoch: Long): Unit = lock.withLock {
        if (closed || epoch <= this.epoch) return
        this.epoch = epoch
        pending = null
        wakeup.signal()
    }

    /** Request one nonblocking write. Requests coalesce while the worker is busy. */
    fun drain(): Unit = lock.withLock {
        if (closed) return
        drainRequested = true
        wakeup.signal()
    }

    /** Retire admission immediately. The worker finishes cleanup asynchronously. */
    override fun close(): Unit = lock.withLock {
        if (closed) return
        closed = true
        pending = null
        drainRequested = false
        wakeup.signal()
    }

    private fun awaitWork(): Long? = lock.withLock {
        // Check the state even if the signal arrived while the worker was outside this lock.
        while (!closed && epoch == outputEpoch && !drainRequested) {
            wakeup.awaitUninterruptibly()
        }
        if (closed) return null
        if (epoch == outputEpoch) drainRequested = false
        epoch
    }

    private fun runWorker() {
        try {
            while (true) {
                val requestedEpoch = awaitWork() ?: return
                if (requestedEpoch == outputEpoch) {
                    writeFrame()
                } else {
                    discardOutput(requestedEpoch)
                }
            }
        } catch (_: Throwable) {
            // Platform locks have unwound. The owner can seal transmit before output cleanup.
            onFailure()
        } finally {
            close()
            releaseOutput()
        }
    }

    private fun writeFrame() {
        val frame = lock.withLock {
            if (closed || epoch != outputEpoch) return
            active ?: pending?.also {
                pending = null
                active = it
            }
        } ?: return

        val target = output ?: openOutput().also {
            output = it
            it.checkInitialized()
        }
        if (!playing) {
            if (lock.withLock { closed || epoch != frame.epoch }) return
            // Cleanup must discard even if play throws after starting the output.
            playing = true
            target.play()
        }

        lock.withLock {
            // Serialize epoch/close with the final nonblocking platform write.
            if (closed || epoch != frame.epoch) return
            val remaining = frame.pcm.size - frame.offset
            val written = target.write(frame.pcm, frame.offset, remaining)
            check(written in 0..remaining)
            frame.offset += written
            if (frame.offset == frame.pcm.size) active = null
        }
    }

    private fun discardOutput(epoch: Long) {
        active = null
        outputEpoch = epoch
        if (playing) {
            playing = false
            output?.discard()
        }
    }

    private fun releaseOutput() {
        active = null
        val target = output ?: return
        output = null
        try {
            if (playing) target.discard()
        } catch (_: RuntimeException) {
            // Still release the output if pausing or flushing fails.
        } finally {
            playing = false
            try {
                target.release()
            } catch (_: RuntimeException) {
                // The output has already been detached.
            }
        }
    }
}
