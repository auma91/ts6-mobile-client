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

/**
 * Debug voice controller for one attempt, initially muted. UI controls can run from any thread.
 * The caller drives [pumpFrame] off the UI thread once per [FrameMillis], and stops pumping on
 * session teardown. There is no timer, catch-up or send queue here.
 */
internal class MutedPlayback(
    private val voice: VoicePort,
    private val playback: PlaybackSink,
) : AutoCloseable {
    enum class TalkState { MUTED, STARTING, TALKING, STOPPING, CLOSED }

    private class Press(var authorized: Boolean = false)

    private class Tick(val press: Press?, val playbackEpoch: Long)

    private val lock = Any()
    private var currentPress: Press? = null
    private var playbackEpoch = 0L
    private var stopsInProgress = 0
    private var pumping = false
    private var closeRequested = false
    private var closed = false

    val talkState: TalkState
        get() = synchronized(lock) {
            val press = currentPress
            when {
                closed -> TalkState.CLOSED
                closeRequested || (press == null && stopsInProgress != 0) -> TalkState.STOPPING
                press == null -> TalkState.MUTED
                press.authorized -> TalkState.TALKING
                else -> TalkState.STARTING
            }
        }

    /** Queue a fresh user press locally. The worker performs authorization. */
    fun press(): Boolean = synchronized(lock) {
        if (closeRequested || currentPress != null) return@synchronized false
        currentPress = Press()
        true
    }

    fun release() = stopTalk()
    fun cancel() = stopTalk(discardPlayback = true)
    fun onFocusLost() = cancel()
    fun onInterrupted() = cancel()
    override fun close() = stopTalk(discardPlayback = true, closeSession = true)

    /**
     * One off-UI tick. Generate fresh synthetic PCM only for an authorized press.
     * Return null from [generate] to skip transmission this tick. Malformed frames are dropped.
     */
    fun pumpFrame(generate: () -> ShortArray? = { null }) {
        val tick = synchronized(lock) {
            if (closeRequested || pumping || stopsInProgress != 0) return
            pumping = true
            Tick(currentPress, playbackEpoch)
        }
        try {
            val received = voice.takeVoice()
            if (received != null && received.size == FrameSamples) {
                playback.offer(tick.playbackEpoch, received)
            }
            tick.press?.let { pumpTalk(it, generate) }
        } catch (failure: Throwable) {
            close()
            throw failure
        } finally {
            synchronized(lock) { pumping = false }
        }
    }

    private fun pumpTalk(press: Press, generate: () -> ShortArray?) {
        if (!isCurrent(press)) return
        if (!press.authorized) {
            val allowed = voice.beginTalk()
            val accepted = synchronized(lock) {
                press.authorized = allowed && currentPress === press
                press.authorized
            }
            if (!accepted) {
                // A begin that finishes after release may have reopened the port.
                // This tick still owns the worker, so it can mute before any newer begin.
                stopTalk(expected = press)
                return
            }
        }

        if (!isCurrent(press)) return
        val pcm = generate() ?: return
        if (pcm.size == FrameSamples && isCurrent(press) && !voice.sendVoice(pcm)) {
            stopTalk(expected = press)
        }
    }

    private fun isCurrent(press: Press): Boolean = synchronized(lock) {
        currentPress === press && stopsInProgress == 0
    }

    private fun stopTalk(
        expected: Press? = null,
        discardPlayback: Boolean = false,
        closeSession: Boolean = false,
    ) {
        val nextEpoch = synchronized(lock) {
            if (expected == null || currentPress === expected) currentPress = null
            stopsInProgress++
            if (closeSession) closeRequested = true
            if (discardPlayback) ++playbackEpoch else null
        }
        try {
            if (nextEpoch != null) playback.flush(nextEpoch)
        } finally {
            try {
                voice.endTalk()
            } finally {
                synchronized(lock) { stopsInProgress-- }
            }
        }
        // Local admission stays retired while playout and the port finish stopping.
        if (closeSession) synchronized(lock) { closed = true }
    }

    companion object {
        const val FrameSamples = 960
        const val FrameMillis = 20
    }
}
