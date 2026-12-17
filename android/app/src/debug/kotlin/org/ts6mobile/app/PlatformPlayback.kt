package org.ts6mobile.app

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack

internal interface PlatformPlaybackOutput {
    fun play()
    fun write(pcm: ShortArray, offset: Int, count: Int): Int
    fun discard()
    fun release()
}

/**
 * Playback for one muted session. One owning worker calls [drain] regularly and once more
 * after [close]. Only that worker touches AudioTrack. A [flush] fences queued frames immediately
 * and the worker pauses and discards platform buffers before playing a newer epoch.
 */
internal class PlatformPlayback(
    private val openOutput: () -> PlatformPlaybackOutput = ::openAudioTrack,
) : PlaybackSink, AutoCloseable {
    private class Frame(val epoch: Long, val pcm: ShortArray) {
        var offset = 0
    }

    private val lock = Any()
    private var epoch = 0L
    private var pending: Frame? = null
    private var closed = false

    // Only the draining worker touches these fields.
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

    override fun flush(epoch: Long) {
        synchronized(lock) {
            if (closed || epoch <= this.epoch) return
            this.epoch = epoch
            pending = null
        }
    }

    override fun close() {
        synchronized(lock) {
            closed = true
            pending = null
        }
    }

    /** Worker only. Do at most one nonblocking write and retain any unwritten samples. */
    fun drain() {
        try {
            applyControl()
            writeFrame()
            // A platform call can overlap a producer's flush or close.
            applyControl()
        } catch (_: RuntimeException) {
            close()
            releaseOutput()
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

        val target = output ?: openOutput().also { output = it }
        if (!isCurrent(frame)) return
        if (!playing) {
            playing = true
            target.play()
        }
        if (!isCurrent(frame)) return

        val remaining = frame.pcm.size - frame.offset
        val written = target.write(frame.pcm, frame.offset, remaining)
        if (written !in 0..remaining) {
            close()
            return
        }
        frame.offset += written
        if (frame.offset == frame.pcm.size) active = null
    }

    private fun isCurrent(frame: Frame): Boolean = synchronized(lock) {
        !closed && epoch == frame.epoch
    }

    private fun applyControl() {
        val requestedEpoch = synchronized(lock) { if (closed) null else epoch }
        if (requestedEpoch == null) {
            releaseOutput()
            return
        }
        if (requestedEpoch == outputEpoch) return
        active = null
        outputEpoch = requestedEpoch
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
    val track = AudioTrack.Builder()
        .setAudioAttributes(
            AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                .build(),
        )
        .setAudioFormat(
            AudioFormat.Builder()
                .setSampleRate(SampleRate)
                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .build(),
        )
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
