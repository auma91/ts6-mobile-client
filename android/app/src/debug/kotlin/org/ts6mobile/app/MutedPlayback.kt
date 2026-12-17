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

    sealed interface FocusLossToken

    private class FocusLoss : FocusLossToken

    private class Press(var authorized: Boolean = false)

    private enum class Receive { READY, UNFOCUSED, DISCARDING }

    private class Tick(val press: Press?, val playbackEpoch: Long, val receive: Receive)

    private val lock = Any()
    private var currentPress: Press? = null
    private var playbackEpoch = 0L
    private var receive = Receive.READY
    private var pendingFocusLoss: FocusLossToken? = null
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
        if (closeRequested || currentPress != null || receive == Receive.UNFOCUSED) return false
        currentPress = Press()
        true
    }

    fun release() = stopTalk()
    fun cancel() = stopTalk(discardPlayback = true)
    /** Stop voice and return the token for this loss. */
    fun onFocusLost(): FocusLossToken {
        val token = FocusLoss()
        stopTalk(discardPlayback = true, focusLoss = token)
        return token
    }

    /** A matching gain re-arms listening at the next fresh receive boundary. Talking requires a new press. */
    fun onFocusGained(token: FocusLossToken): Unit = synchronized(lock) {
        if (pendingFocusLoss !== token) return
        pendingFocusLoss = null
        receive = Receive.DISCARDING
    }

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
            Tick(currentPress, playbackEpoch, receive)
        }
        try {
            pumpReceive(tick)
            tick.press?.let { pumpTalk(it, generate) }
        } catch (failure: Throwable) {
            close()
            throw failure
        } finally {
            synchronized(lock) { pumping = false }
        }
    }

    private fun pumpReceive(tick: Tick) {
        if (tick.receive == Receive.DISCARDING) {
            // VoicePort has no timestamps. An empty poll separates the old receive backlog.
            repeat(ReceiveRecoveryPolls) {
                if (voice.takeVoice() != null) return@repeat
                synchronized(lock) {
                    if (playbackEpoch == tick.playbackEpoch) receive = Receive.READY
                }
                return
            }
            return
        }
        val received = voice.takeVoice()
        if (tick.receive == Receive.READY && received?.size == FrameSamples) {
            playback.offer(tick.playbackEpoch, received)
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
        focusLoss: FocusLossToken? = null,
    ) {
        val nextEpoch = synchronized(lock) {
            if (expected == null || currentPress === expected) currentPress = null
            stopsInProgress++
            if (closeSession) {
                closeRequested = true
                pendingFocusLoss = null
            }
            if (focusLoss != null && !closeRequested) {
                pendingFocusLoss = focusLoss
                receive = Receive.UNFOCUSED
            }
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
        private const val ReceiveRecoveryPolls = 4
    }
}
