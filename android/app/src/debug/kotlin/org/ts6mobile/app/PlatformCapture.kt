package org.ts6mobile.app

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import androidx.annotation.RequiresPermission

internal interface PlatformCaptureRecord {
    /** After preflight, call [commitStart] once. Enter platform start immediately if it returns true. */
    fun start(commitStart: () -> Boolean)
    /** Read available samples without waiting for more data, stop, or release. */
    fun read(samples: ShortArray, offset: Int, count: Int): Int
    // An off-control stop may interrupt a read. Release follows both operations.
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
        var reading = false
        var workerDone = false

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
    private var opening = false

    // Keep the recording attached until release finishes so a fresh press cannot overtake it.
    private var recording: Recording? = null
    // PCM stays on the worker, including while a control event is stopping the recorder.
    private val partial = ShortArray(MutedPlayback.FrameSamples)
    private var filled = 0

    /** Call only for a fresh PTT down event. Android permission must already be granted. */
    fun press(): Boolean {
        val press = synchronized(gate) {
            if (closeRequested || stopsInProgress != 0 || currentPress != null) return false
            if (opening || recording != null) return false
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
            stop(closing = true, interruptRead = false, action = closePlayback)
        } finally {
            disposeRecording()
        }
    }

    /** Seal the controller before handing off any pending recorder interruption. */
    fun retireOnOutputFailure() {
        stop(closing = true, action = playback::close)
    }

    private fun readFrame(press: Press): ShortArray? {
        try {
            val active = synchronized(gate) { recording } ?: openAndStart(press) ?: return null
            if (!canCapture(press)) return null
            val remaining = partial.size - filled
            synchronized(gate) {
                if (currentPress !== press || active.phase != Phase.START_FINISHED) return null
                active.reading = true
            }
            val count = try {
                active.resource.read(partial, filled, remaining)
            } finally {
                synchronized(gate) { active.reading = false }
            }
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
        synchronized(gate) {
            if (currentPress !== press) return null
            opening = true
        }
        val opened = try {
            Recording(press, openRecord()).also { synchronized(gate) { recording = it } }
        } finally {
            synchronized(gate) { opening = false }
        }
        if (!isCurrent(press)) return null
        try {
            opened.resource.start {
                if (!canCapture(press)) return@start false
                synchronized(gate) {
                    // Retirement and start commitment are ordered here. Once committed,
                    // the call can enter the platform even if retirement wins the next turn.
                    if (currentPress !== press || opened.phase != Phase.OPEN) return@synchronized false
                    opened.phase = Phase.STARTING
                    true
                }
            }
        } finally {
            // A failed start can also leave a recorder that needs stopping.
            synchronized(gate) {
                if (opened.phase == Phase.STARTING) opened.phase = Phase.START_FINISHED
            }
        }
        return synchronized(gate) { opened.takeIf { it.phase == Phase.START_FINISHED } }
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
        interruptRead: Boolean = true,
        action: () -> T,
    ): T? {
        val retired = synchronized(gate) {
            if (closeRequested || (expected != null && currentPress !== expected)) return null
            val press = currentPress
            currentPress = null
            if (closing) closeRequested = true
            stopsInProgress++
            recording?.takeIf { interruptRead && it.press === press && it.reading }
        }
        return try {
            action()
        } finally {
            synchronized(gate) { stopsInProgress-- }
            if (retired != null) interruptRecording(retired)
        }
    }

    private fun interruptRecording(retired: Recording) {
        try {
            Thread({
                // Claim only after dispatch. The capture worker may already have reclaimed it.
                if (synchronized(gate) { retired.claimStop() }) stopRecording(retired)
            }, "ts6-capture-stop").apply { isDaemon = true }.start()
        } catch (_: RuntimeException) {
            // Leave the retired recording available for capture-worker cleanup.
        }
    }

    private fun discardRetiredRecording() {
        val retired = synchronized(gate) {
            val active = recording ?: return
            stopsInProgress == 0 && currentPress !== active.press
        }
        if (retired) disposeRecording()
    }

    private fun clearPartial() {
        partial.fill(0)
        filled = 0
    }

    private fun disposeRecording() {
        val retired = synchronized(gate) { recording?.takeUnless { it.workerDone } } ?: return
        clearPartial()
        val stopHere = synchronized(gate) {
            retired.workerDone = true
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
                val release = retired.workerDone
                retired.phase = if (release) Phase.RELEASE_CLAIMED else Phase.STOP_FINISHED
                release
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
        } finally {
            synchronized(gate) { recording = null }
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
        override fun start(commitStart: () -> Boolean) {
            check(record.state == AudioRecord.STATE_INITIALIZED)
            if (!commitStart()) return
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
