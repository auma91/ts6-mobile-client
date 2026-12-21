package org.ts6mobile.app

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import androidx.annotation.RequiresPermission

internal interface PlatformCaptureRecord {
    fun start()
    /** Read available samples without waiting for more data, stop, or release. */
    fun read(samples: ShortArray, offset: Int, count: Int): Int
    // Control stop may overlap a read. Release waits for the worker and any in-flight stop.
    fun stop()
    fun release()
}

/**
 * Mic source for one debug voice attempt. Route all PTT and exit events through this adapter
 * once installed. Drive [pumpFrame] on the existing voice worker every [MutedPlayback.FrameMillis].
 * Use [requestClose] on teardown and [closeOnWorker] in the worker's finally block.
 */
internal class PlatformCapture(
    private val playback: MutedPlayback,
    private val hasMicPermission: () -> Boolean,
    private val closePlayback: () -> Unit = playback::close,
    private val openRecord: () -> PlatformCaptureRecord,
) {
    private class Press(var armed: Boolean = false)

    private enum class Phase { OPEN, STARTING, START_FINISHED, STOPPING, STOP_FINISHED, RELEASE_CLAIMED }

    // Lifecycle claims are guarded by gate. Platform calls run after leaving it.
    private class Recording(val press: Press, val resource: PlatformCaptureRecord) {
        var phase = Phase.OPEN

        fun claimStop(): Boolean {
            if (phase != Phase.START_FINISHED) return false
            phase = Phase.STOPPING
            return true
        }
    }

    private val gate = Any()
    private var currentPress: Press? = null
    private var stopsInProgress = 0
    private var closeRequested = false

    // The worker keeps the recording attached until it has finished using the resource.
    private var recording: Recording? = null
    // PCM stays on the worker, including while a control event is stopping the recorder.
    private val partial = ShortArray(MutedPlayback.FrameSamples)
    private var filled = 0

    /** Call only for a fresh PTT down event. Android permission must already be granted. */
    fun press(): Boolean {
        val press = synchronized(gate) {
            if (closeRequested || stopsInProgress != 0 || currentPress != null) return false
            Press().also { currentPress = it }
        }
        val granted = permissionGranted()
        return synchronized(gate) {
            if (currentPress !== press) return@synchronized false
            if (!granted || !playback.press()) {
                currentPress = null
                return@synchronized false
            }
            press.armed = true
            true
        }
    }

    fun release() {
        stop { playback.release() }
    }

    /** Use for gesture cancellation, mute, interruption or permission loss. */
    fun cancel() {
        stop { playback.cancel() }
    }

    /** Return the controller's loss token, or null if teardown has already begun. */
    fun onFocusLost(): MutedPlayback.FocusLossToken? = stop { playback.onFocusLost() }

    fun onFocusGained(token: MutedPlayback.FocusLossToken) {
        synchronized(gate) {
            if (!closeRequested) playback.onFocusGained(token)
        }
    }

    fun requestClose() {
        stop(closing = true, action = closePlayback)
    }

    fun pumpFrame() {
        val press = synchronized(gate) { currentPress?.takeIf { it.armed } }
        var frame: ShortArray? = null
        try {
            discardRetiredRecording()
            playback.pumpFrame {
                press?.let(::readFrame).also { frame = it }
            }
        } finally {
            // VoicePort must copy any PCM it retains beyond sendVoice.
            frame?.fill(0)
            when (playback.talkState) {
                MutedPlayback.TalkState.MUTED -> synchronized(gate) {
                    currentPress = currentPress?.takeUnless { it === press }
                }
                MutedPlayback.TalkState.CLOSED -> synchronized(gate) {
                    closeRequested = true
                    currentPress = null
                }
                else -> Unit
            }
            discardRetiredRecording()
        }
    }

    fun closeOnWorker() {
        try {
            requestClose()
        } finally {
            disposeRecording()
        }
    }

    /** Playback seals its own gate. The capture worker disposes of any recorder. */
    fun retireOnOutputFailure() {
        synchronized(gate) {
            currentPress = null
            closeRequested = true
        }
    }

    private fun readFrame(press: Press): ShortArray? {
        try {
            val active = recording ?: openAndStart(press) ?: return null
            if (!canCapture(press)) return null
            val remaining = partial.size - filled
            val count = active.resource.read(partial, filled, remaining)
            if (!canCapture(press)) return null
            when {
                count !in 0..remaining -> stop(press) { playback.release() }
                count == 0 -> clearPartial() // Drop a partial across an empty tick.
                else -> {
                    filled += count
                    if (filled != partial.size) return null
                    val frame = synchronized(gate) {
                        if (currentPress === press) partial.copyOf() else null
                    }
                    clearPartial()
                    return frame
                }
            }
        } catch (_: RuntimeException) {
            stop(press) { playback.release() }
        }
        return null
    }

    private fun openAndStart(press: Press): Recording? {
        if (!canCapture(press)) return null
        val opened = Recording(press, openRecord())
        synchronized(gate) { recording = opened }
        if (!canCapture(press)) return null
        synchronized(gate) {
            if (currentPress !== press) return null
            opened.phase = Phase.STARTING
        }
        try {
            opened.resource.start()
        } finally {
            // A failed start can also leave a recorder that needs stopping.
            synchronized(gate) { opened.phase = Phase.START_FINISHED }
        }
        return opened
    }

    private fun permissionGranted(): Boolean = try {
        hasMicPermission()
    } catch (_: RuntimeException) {
        false
    }

    private fun isCurrent(press: Press): Boolean = synchronized(gate) { currentPress === press }

    private fun canCapture(press: Press): Boolean {
        if (!isCurrent(press)) return false
        if (!permissionGranted()) {
            stop(press) { playback.cancel() }
            return false
        }
        return isCurrent(press)
    }

    private inline fun <T> stop(
        expected: Press? = null,
        closing: Boolean = false,
        action: () -> T,
    ): T? {
        val retired = synchronized(gate) {
            if (closeRequested || (expected != null && currentPress !== expected)) return null
            currentPress = null
            if (closing) closeRequested = true
            stopsInProgress++
            recording?.takeIf { it.claimStop() }
        }
        return try {
            action()
        } finally {
            try {
                // The playback gate is retired now, even if the voice worker is still reading.
                if (retired != null) stopRecording(retired)
            } finally {
                synchronized(gate) { stopsInProgress-- }
            }
        }
    }

    private fun discardRetiredRecording() {
        val active = recording ?: return
        if (!isCurrent(active.press)) disposeRecording()
    }

    private fun clearPartial() {
        partial.fill(0)
        filled = 0
    }

    private fun disposeRecording() {
        val retired = recording ?: return
        clearPartial()
        val stopHere = synchronized(gate) {
            recording = null
            when (retired.phase) {
                Phase.START_FINISHED -> retired.claimStop()
                Phase.OPEN, Phase.STOP_FINISHED -> {
                    retired.phase = Phase.RELEASE_CLAIMED
                    false
                }
                else -> return // An in-flight stop owns release, or already claimed it.
            }
        }
        if (stopHere) stopRecording(retired) else releaseRecording(retired)
    }

    private fun stopRecording(retired: Recording) {
        try {
            retired.resource.stop()
        } catch (_: RuntimeException) {
            requestClose()
        } finally {
            val releaseHere = synchronized(gate) {
                val detached = recording !== retired
                retired.phase = if (detached) Phase.RELEASE_CLAIMED else Phase.STOP_FINISHED
                detached
            }
            if (releaseHere) releaseRecording(retired)
        }
    }

    private fun releaseRecording(retired: Recording) {
        try {
            retired.resource.release()
        } catch (_: RuntimeException) {
            // A failed teardown leaves capture closed for this attempt.
            requestClose()
        }
    }

    companion object {
        @RequiresPermission(Manifest.permission.RECORD_AUDIO)
        fun forAndroid(
            context: Context,
            playback: MutedPlayback,
            closePlayback: () -> Unit = playback::close,
        ): PlatformCapture {
            val appContext = context.applicationContext
            return PlatformCapture(
                playback,
                hasMicPermission = {
                    appContext.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
                },
                closePlayback = closePlayback,
                openRecord = { openAndroidRecord(appContext) },
            )
        }
    }
}

@RequiresPermission(Manifest.permission.RECORD_AUDIO)
private fun openAndroidRecord(context: Context): PlatformCaptureRecord {
    val sampleRate = 48_000
    val mono = AudioFormat.CHANNEL_IN_MONO
    val pcm16 = AudioFormat.ENCODING_PCM_16BIT
    val minimum = AudioRecord.getMinBufferSize(sampleRate, mono, pcm16)
    check(minimum > 0)
    if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
        throw SecurityException()
    }
    val record = AudioRecord(
        MediaRecorder.AudioSource.MIC, sampleRate, mono, pcm16,
        maxOf(minimum, MutedPlayback.FrameSamples * Short.SIZE_BYTES),
    )
    return object : PlatformCaptureRecord {
        override fun start() {
            check(record.state == AudioRecord.STATE_INITIALIZED)
            record.startRecording()
            check(record.recordingState == AudioRecord.RECORDSTATE_RECORDING)
        }

        override fun read(samples: ShortArray, offset: Int, count: Int): Int =
            record.read(samples, offset, count, AudioRecord.READ_NON_BLOCKING)

        override fun stop() {
            if (record.recordingState == AudioRecord.RECORDSTATE_RECORDING) record.stop()
        }

        override fun release() = record.release()
    }
}
