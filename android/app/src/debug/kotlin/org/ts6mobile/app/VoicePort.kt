package org.ts6mobile.app

/** Voice for one admitted attempt. Frames are signed 16-bit mono PCM at 48 kHz. */
internal interface VoicePort {
    /** Worker only. Admit one frame while the gate is open. Copy PCM if retaining it. */
    fun sendVoice(pcm: ShortArray): Boolean

    /** Worker only. Poll one owned decoded frame without waiting, or return null. */
    fun takeVoice(): ShortArray?

    /** Worker only. Return true if transmission was authorized. */
    fun beginTalk(): Boolean

    /**
     * Any thread. Immediately close the port's transmit gate and discard queued outgoing PCM.
     * Must be nonthrowing, idempotent and safe during worker calls or after attempt retirement.
     * Send admission must observe this gate even when a send overlaps this call.
     */
    fun endTalk()
}

/**
 * Bounded in-memory playout for one attempt, starting at epoch zero.
 * Calls must be thread-safe, immediate, nonthrowing and free of callbacks.
 */
internal interface PlaybackSink {
    /** Accept ownership of one valid frame only if its epoch matches the sink's current epoch. */
    fun offer(epoch: Long, pcm: ShortArray)

    /** Atomically advance to a newer epoch and clear the buffer. Ignore older or equal epochs. */
    fun flush(epoch: Long)
}

/** A lab sink with one slot. A new frame replaces an unconsumed frame. */
internal class BufferedPlaybackSink : PlaybackSink {
    private var frame: ShortArray? = null
    private var currentEpoch = 0L

    @Synchronized
    override fun offer(epoch: Long, pcm: ShortArray) {
        if (epoch == currentEpoch) frame = pcm
    }

    @Synchronized
    fun take(): ShortArray? {
        val pcm = frame
        frame = null
        return pcm
    }

    @Synchronized
    override fun flush(epoch: Long) {
        if (epoch <= currentEpoch) return
        currentEpoch = epoch
        frame = null
    }
}
