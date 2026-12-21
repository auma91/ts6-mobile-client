package org.ts6mobile.app

import android.Manifest
import android.content.Context
import androidx.annotation.RequiresPermission

/** Duplex I/O for one debug voice attempt. The caller owns the voice worker and its cadence. */
internal class AndroidVoiceIO private constructor(
    private val output: AndroidPlayback,
    createCapture: (AndroidPlayback) -> PlatformCapture,
) {
    private val capture = createCapture(output)

    init {
        output.onTerminalOutputFailure = capture::retireOnOutputFailure
    }

    constructor(
        voice: VoicePort,
        hasMicPermission: () -> Boolean,
        openRecord: () -> PlatformCaptureRecord,
        openOutput: () -> PlatformPlaybackOutput,
    ) : this(AndroidPlayback(voice, openOutput), { output ->
        PlatformCapture(output.playback, hasMicPermission, output::close, openRecord)
    })

    fun press() = capture.press()
    fun release() = capture.release()
    fun cancel() = capture.cancel()
    fun mute() = capture.cancel()
    fun onFocusLost() = capture.onFocusLost()
    fun onFocusGained(token: MutedPlayback.FocusLossToken) = capture.onFocusGained(token)

    /** Run once per [MutedPlayback.FrameMillis] on the voice worker. */
    fun pumpFrame() = output.pumpFrame(capture::pumpFrame)

    /** Retire admission and wake playout without waiting for capture I/O. */
    fun requestClose() = capture.requestClose()

    /** Call in the voice worker's finally block, after any capture read has returned. */
    fun closeOnWorker() = capture.closeOnWorker()

    companion object {
        @RequiresPermission(Manifest.permission.RECORD_AUDIO)
        fun forAndroid(context: Context, voice: VoicePort): AndroidVoiceIO =
            AndroidVoiceIO(AndroidPlayback(voice)) { output ->
                PlatformCapture.forAndroid(context, output.playback, output::close)
            }
    }
}
