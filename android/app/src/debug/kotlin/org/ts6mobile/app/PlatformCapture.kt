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
    fun read(samples: ShortArray, offset: Int, count: Int): Int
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
    private val openRecord: () -> PlatformCaptureRecord,
) {
    private class Press(var armed: Boolean = false)
    private class Recording(val press: Press, val resource: PlatformCaptureRecord)
    private enum class Stop { Release, Cancel, FocusLost, Close }

    private val gate = Any()
    private var currentPress: Press? = null
    private var stopsInProgress = 0
    private var closeRequested = false

    // Worker only. Control events retire the press without waiting for platform I/O.
    private var recording: Recording? = null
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

    fun release() = stop(Stop.Release)

    /** Use for gesture cancellation, mute, interruption or permission loss. */
    fun cancel() = stop(Stop.Cancel)
    fun onFocusLost() = stop(Stop.FocusLost)
    fun requestClose() = stop(Stop.Close)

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

    private fun readFrame(press: Press): ShortArray? {
        try {
            val resource = recording?.resource ?: run {
                if (!canCapture(press)) return null
                val opened = openRecord()
                recording = Recording(press, opened)
                if (!canCapture(press)) return null
                opened.start()
                opened
            }
            if (!canCapture(press)) return null
            val remaining = partial.size - filled
            val count = resource.read(partial, filled, remaining)
            if (!canCapture(press)) return null
            when {
                count !in 0..remaining -> stop(Stop.Release, press)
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
            stop(Stop.Release, press)
        }
        return null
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
            stop(Stop.Cancel, press)
            return false
        }
        return isCurrent(press)
    }

    private fun stop(reason: Stop, expected: Press? = null) {
        synchronized(gate) {
            if (closeRequested || (expected != null && currentPress !== expected)) return
            currentPress = null
            if (reason == Stop.Close) closeRequested = true
            stopsInProgress++
        }
        try {
            when (reason) {
                Stop.Release -> playback.release()
                Stop.Cancel -> playback.cancel()
                Stop.FocusLost -> playback.onFocusLost()
                Stop.Close -> playback.close()
            }
        } finally {
            synchronized(gate) { stopsInProgress-- }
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
        val resource = recording?.resource ?: return
        recording = null
        clearPartial()
        try {
            try {
                resource.stop()
            } finally {
                resource.release()
            }
        } catch (_: RuntimeException) {
            // A failed teardown leaves capture closed for this attempt.
            requestClose()
        }
    }

    companion object {
        @RequiresPermission(Manifest.permission.RECORD_AUDIO)
        fun forAndroid(context: Context, playback: MutedPlayback): PlatformCapture {
            val appContext = context.applicationContext
            return PlatformCapture(
                playback,
                hasMicPermission = {
                    appContext.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
                },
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
