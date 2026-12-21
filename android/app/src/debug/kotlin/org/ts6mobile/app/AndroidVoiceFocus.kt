package org.ts6mobile.app

import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager

/** Focus for one debug voice attempt. Attach to fresh I/O before starting its worker. */
internal class AndroidVoiceFocus(
    private val io: AndroidVoiceIO,
    private val createRequest: ((Int) -> Unit) -> Request,
) {
    interface Request {
        fun request(): Int
        fun abandon()
    }

    private class Attempt {
        var owned: Request? = null
        var interrupted = false
        var retired = false
    }

    private val lock = Any()
    private var lossToken: MutedPlayback.FocusLossToken? = checkNotNull(io.onFocusLost())
    private var current: Attempt? = null
    private var closed = false
    // Gain cannot recover listening until the mute has published its loss token.
    private var muting = false
    private var onWorkerPermanentLoss: (() -> Unit)? = null

    /** Bind before requesting focus. The worker retires owned focus and abandons it on exit. */
    fun bindWorker(onPermanentLoss: () -> Unit) {
        synchronized(lock) {
            check(!closed && current == null && onWorkerPermanentLoss == null)
            onWorkerPermanentLoss = onPermanentLoss
        }
    }

    /** Call for an explicit voice action. PTT down, up and cancel still go through [AndroidVoiceIO]. */
    fun requestFocus(): Boolean {
        val attempt = synchronized(lock) {
            if (closed) return false
            current?.let { return it.owned != null && !it.interrupted }
            Attempt().also { current = it }
        }

        // The platform call may overlap a callback or Stop. Keep this attempt reserved until
        // its result is either adopted or cleaned up, without holding the lock across that call.
        var issued: Request? = null
        val result = try {
            val request = createRequest { onFocusChange(attempt, it) }
            if (synchronized(lock) { closed || attempt.retired }) {
                AudioManager.AUDIOFOCUS_REQUEST_FAILED
            } else {
                issued = request
                request.request()
            }
        } catch (_: RuntimeException) {
            AudioManager.AUDIOFOCUS_REQUEST_FAILED
        }

        synchronized(lock) {
            if (!closed && !attempt.retired && result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
                attempt.owned = checkNotNull(issued)
                if (!attempt.interrupted) recoverListening()
                return !attempt.interrupted
            }
            attempt.retired = true
        }
        // Abandon even a failed call to remove its listener and cancel any unexpected late grant.
        retire(attempt, issued)
        return false
    }

    /** Stop audio admission immediately. The worker's finally block handles platform cleanup. */
    fun requestClose() {
        synchronized(lock) {
            if (closed) return
            closed = true
        }
        io.requestClose()
    }

    /** Use in the voice worker's finally block, including when the worker exits on its own. */
    fun closeOnWorker() {
        try {
            requestClose()
            io.closeOnWorker()
        } finally {
            val abandoned = synchronized(lock) {
                val attempt = current ?: return@synchronized null
                val owned = attempt.owned ?: return@synchronized null
                attempt.owned = null
                attempt to owned
            }
            abandoned?.let { (attempt, request) -> retire(attempt, request) }
        }
    }

    private fun onFocusChange(attempt: Attempt, change: Int) {
        var retireWorker: (() -> Unit)? = null
        var mute = false
        synchronized<Unit>(lock) {
            if (closed || current !== attempt || attempt.retired) return
            when (change) {
                AudioManager.AUDIOFOCUS_GAIN -> {
                    attempt.interrupted = false
                    if (attempt.owned != null) recoverListening()
                }
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT,
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK,
                AudioManager.AUDIOFOCUS_LOSS -> {
                    attempt.interrupted = true
                    if (change == AudioManager.AUDIOFOCUS_LOSS) {
                        attempt.retired = true
                        if (attempt.owned != null) retireWorker = onWorkerPermanentLoss
                    }
                    if (!muting) {
                        muting = true
                        mute = true
                    }
                }
                else -> Unit
            }
        }
        // Revoke transmit before flushing playout. The worker still owns its focus request.
        retireWorker?.invoke()
        if (mute) muteOutput()
    }

    private fun muteOutput() {
        var token: MutedPlayback.FocusLossToken? = null
        try {
            token = io.onFocusLost()
        } finally {
            val abandoned = synchronized(lock) {
                lossToken = token
                muting = false
                val active = current ?: return@synchronized null
                val owned = active.owned ?: return@synchronized null
                if (active.retired && onWorkerPermanentLoss == null) {
                    active.owned = null
                    active to owned
                } else {
                    if (!closed && !active.retired && !active.interrupted) recoverListening()
                    null
                }
            }
            abandoned?.let { (attempt, request) -> retire(attempt, request) }
        }
    }

    private fun recoverListening() {
        if (muting) return
        lossToken?.let(io::onFocusGained)
        lossToken = null
    }

    private fun retire(attempt: Attempt, request: Request?) {
        try {
            request?.abandon()
        } catch (_: RuntimeException) {
            // Audio is gated and callbacks are already retired even if Android rejects cleanup.
        } finally {
            synchronized(lock) {
                check(current === attempt)
                current = null
            }
        }
    }

    companion object {
        // The Android app's minimum SDK is 26.
        fun forAndroid(audioManager: AudioManager, io: AndroidVoiceIO) = AndroidVoiceFocus(io) { onChange ->
            val focusRequest = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build(),
                )
                .setAcceptsDelayedFocusGain(false)
                .setWillPauseWhenDucked(true)
                .setOnAudioFocusChangeListener { onChange(it) }
                .build()
            object : Request {
                override fun request() = audioManager.requestAudioFocus(focusRequest)

                override fun abandon() {
                    audioManager.abandonAudioFocusRequest(focusRequest)
                }
            }
        }
    }
}
