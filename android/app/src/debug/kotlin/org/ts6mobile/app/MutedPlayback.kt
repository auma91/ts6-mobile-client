package org.ts6mobile.app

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
