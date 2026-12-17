package org.ts6mobile.app

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import java.util.concurrent.Executor
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadFactory
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit.MILLISECONDS

internal interface PlatformPlaybackOutput {
    fun play()

    /** Nonblocking, including when the platform buffer is full. */
    fun write(pcm: ShortArray, offset: Int, count: Int): Int
    fun discard()
    fun release()
}

/** One session's playout. The platform worker also wakes for flush and close without a drain. */
internal class PlatformPlayback(
    executor: Executor?,
    private val openOutput: () -> PlatformPlaybackOutput,
) : PlaybackSink, AutoCloseable {
    constructor(openOutput: () -> PlatformPlaybackOutput = ::openAudioTrack) : this(null, openOutput)

    private class Frame(val epoch: Long, val pcm: ShortArray) {
        var offset = 0
    }

    private class Work(val recovery: Boolean = false) {
        var claimed = false
    }

    private val ownedWorker = ThreadPoolExecutor(
        1, 1, 0, MILLISECONDS, LinkedBlockingQueue(),
        ThreadFactory { task -> Thread(task, "ts6-playback").apply { isDaemon = true } },
    )
    private val worker = executor ?: ownedWorker
    private val lock = Any()
    private var epoch = 0L
    private var pending: Frame? = null
    private var closed = false
    private var scheduled: Work? = null
    private var drainRequested = false

    // The claimed worker owns these fields. Refusal can inspect output when no task has claimed it.
    private var output: PlatformPlaybackOutput? = null
    private var outputEpoch = 0L
    private var playing = false
    private var active: Frame? = null

    override fun offer(epoch: Long, pcm: ShortArray) {
        if (pcm.size != MutedPlayback.FrameSamples) return
        synchronized(lock) {
            if (!closed && epoch == this.epoch) pending = Frame(epoch, pcm)
        }
    }

    override fun flush(epoch: Long): Unit = requestWork {
        if (closed || epoch <= this.epoch) return
        this.epoch = epoch
        pending = null
    }

    override fun close(): Unit = requestWork {
        if (closed) return
        closed = true
        pending = null
    }

    /** Request one nonblocking write. Requests coalesce if the platform worker is busy. */
    fun drain(): Unit = requestWork {
        if (closed) return
        drainRequested = true
    }

    private inline fun requestWork(update: () -> Unit) {
        val work = synchronized(lock) {
            update()
            if (scheduled != null) return
            Work().also { scheduled = it }
        }
        try {
            worker.execute { runScheduled(work) }
        } catch (_: RuntimeException) {
            schedulingFailed()
        }
    }

    private fun schedulingFailed() {
        val cleanup = synchronized(lock) {
            if (closed && scheduled == null) return
            closed = true
            pending = null
            val current = scheduled
            // A running task will observe closure. Replace a task that may only be queued.
            if (current != null && (current.claimed || current.recovery)) return
            if (output == null) {
                scheduled = null
                null
            } else {
                Work(recovery = true).also { scheduled = it }
            }
        }
        if (cleanup == null) {
            ownedWorker.shutdown()
        } else {
            // A live track already has an owned worker and its unbounded queue accepts cleanup.
            ownedWorker.execute { runScheduled(cleanup) }
        }
    }

    private fun runScheduled(work: Work) {
        synchronized(lock) {
            if (scheduled !== work || work.claimed) return
            work.claimed = true
        }
        runWorker()
    }

    private fun runWorker() {
        while (true) {
            val requestedEpoch = synchronized(lock) {
                if (closed) return@synchronized null
                if (epoch != outputEpoch) return@synchronized epoch
                if (!drainRequested) {
                    scheduled = null
                    return
                }
                drainRequested = false
                epoch
            }

            if (requestedEpoch == null) {
                releaseOutput()
                synchronized(lock) { scheduled = null }
                ownedWorker.shutdown()
                return
            }

            try {
                if (requestedEpoch == outputEpoch) writeFrame() else discardOutput(requestedEpoch)
            } catch (_: RuntimeException) {
                close()
            }
        }
    }

    private fun writeFrame() {
        val frame = synchronized(lock) {
            if (closed || epoch != outputEpoch) return
            active ?: pending?.also {
                pending = null
                active = it
            }
        } ?: return

        val target = output ?: run {
            // Have independent cleanup available before opening a track on a supplied executor.
            ownedWorker.prestartCoreThread()
            openOutput().also { output = it }
        }
        if (!playing) {
            if (synchronized(lock) { closed || epoch != frame.epoch }) return
            playing = true
            target.play()
        }

        synchronized(lock) {
            // Serialize the final admission and nonblocking native handoff with epoch changes.
            // Opening, starting, discarding and releasing a track run outside this lock.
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
        if (!playing) return
        playing = false
        output?.discard()
    }

    private fun releaseOutput() {
        active = null
        val target = output ?: return
        output = null
        try {
            if (playing) target.discard()
        } catch (_: RuntimeException) {
            // Release the track even if pausing or flushing failed.
        } finally {
            playing = false
            try {
                target.release()
            } catch (_: RuntimeException) {
                // The failed track has already been detached.
            }
        }
    }
}

private const val SampleRate = 48_000

private fun openAudioTrack(): PlatformPlaybackOutput {
    val minimumBytes = AudioTrack.getMinBufferSize(
        SampleRate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT,
    )
    check(minimumBytes > 0)
    val attributes = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
        .build()
    val format = AudioFormat.Builder()
        .setSampleRate(SampleRate)
        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
        .build()
    val track = AudioTrack.Builder()
        .setAudioAttributes(attributes)
        .setAudioFormat(format)
        .setTransferMode(AudioTrack.MODE_STREAM)
        .setBufferSizeInBytes(maxOf(minimumBytes, 2 * MutedPlayback.FrameSamples * Short.SIZE_BYTES))
        .build()

    if (track.state != AudioTrack.STATE_INITIALIZED) {
        track.release()
        error("Playback track failed to initialize")
    }

    return object : PlatformPlaybackOutput {
        override fun play() = track.play()
        override fun write(pcm: ShortArray, offset: Int, count: Int): Int =
            track.write(pcm, offset, count, AudioTrack.WRITE_NON_BLOCKING)

        override fun discard() {
            track.pause()
            track.flush()
        }

        override fun release() = track.release()
    }
}
