package org.ts6mobile.app

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack

/** Owns the voice controller and Android playout for one debug attempt. */
internal class AndroidPlayback(
    voice: VoicePort,
    openOutput: () -> PlatformPlaybackOutput = ::openAudioTrack,
) : AutoCloseable {
    private val output = PlatformPlayback(::onOutputFailure, openOutput)

    /** PTT and focus events call the controller synchronously. */
    val playback = MutedPlayback(voice, output)

    @Volatile
    private var closeRequested = false

    @Volatile
    var onTerminalOutputFailure: () -> Unit = {}

    /**
     * Drive once per [MutedPlayback.FrameMillis] on the caller's voice worker.
     * If another adapter drives the same controller, pass its tick as [pump].
     */
    fun pumpFrame(pump: () -> Unit = { playback.pumpFrame() }) {
        if (closeRequested) return
        try {
            pump()
        } catch (failure: Throwable) {
            close()
            throw failure
        }
        // An empty receive tick can still advance a partially written frame.
        if (!closeRequested) output.drain()
    }

    private fun onOutputFailure() {
        try {
            onTerminalOutputFailure()
        } finally {
            playback.close()
        }
    }

    /** Retire the transmit gate synchronously and wake the output worker for cleanup. */
    override fun close() {
        closeRequested = true
        try {
            playback.close()
        } finally {
            output.close()
        }
    }
}

private const val PlaybackSampleRate = 48_000

private fun openAudioTrack(): PlatformPlaybackOutput {
    val minimumBytes = AudioTrack.getMinBufferSize(
        PlaybackSampleRate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT,
    )
    check(minimumBytes > 0)
    val attributes = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
        .build()
    val format = AudioFormat.Builder()
        .setSampleRate(PlaybackSampleRate)
        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
        .build()
    val track = AudioTrack.Builder()
        .setAudioAttributes(attributes)
        .setAudioFormat(format)
        .setTransferMode(AudioTrack.MODE_STREAM)
        .setBufferSizeInBytes(maxOf(minimumBytes, 2 * MutedPlayback.FrameSamples * Short.SIZE_BYTES))
        .build()

    return object : PlatformPlaybackOutput {
        override fun checkInitialized() {
            check(track.state == AudioTrack.STATE_INITIALIZED) {
                "Playback track failed to initialize"
            }
        }

        override fun play() {
            track.play()
            check(track.playState == AudioTrack.PLAYSTATE_PLAYING)
        }

        override fun write(pcm: ShortArray, offset: Int, count: Int): Int =
            track.write(pcm, offset, count, AudioTrack.WRITE_NON_BLOCKING)

        override fun discard() {
            track.pause()
            track.flush()
        }

        override fun release() = track.release()
    }
}
