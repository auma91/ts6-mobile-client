package org.ts6mobile.app

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * One opt-in lab attempt. Takes ownership of staged speech and borrows a dedicated VoicePort
 * whose receive side contains only the isolated peer's PCM. The owner retires the port.
 */
internal class LabVoicePump(
    private val enabled: Boolean,
    private val speech: LabSpeech,
    voice: VoicePort,
    private val time: Time = MonotonicTime,
) {
    enum class Result { PEER_MATCHED, PEER_UNMATCHED, DISABLED, STOPPED, TIMED_OUT, REFUSED, FAILED, USED }

    /** Monotonic time and a bounded wait that also ends when the stop latch is signaled. */
    interface Time {
        fun nowNanos(): Long
        fun awaitNanos(nanos: Long, stopped: CountDownLatch)
    }

    private val claimed = AtomicBoolean()
    private val stopped = CountDownLatch(1)
    private var startedAt = 0L // Worker only.
    private val sink = BufferedPlaybackSink()
    private val guardedVoice = object : VoicePort by voice {
        override fun takeVoice(): ShortArray? = voice.takeVoice()?.also { frame ->
            if (frame.size != MutedPlayback.FrameSamples) {
                frame.fill(0)
                error("Malformed inbound PCM")
            }
        }

        override fun beginTalk(): Boolean = canTransmit() && voice.beginTalk()

        override fun sendVoice(pcm: ShortArray): Boolean = canTransmit() && voice.sendVoice(pcm)
    }
    private val playback = MutedPlayback(guardedVoice, sink)
    private val isStopped: Boolean get() = stopped.count == 0L

    private fun elapsedNanos(): Long = time.nowNanos() - startedAt

    private fun canTransmit(): Boolean = !isStopped && elapsedNanos() < TimeoutNanos

    /** Run on a worker. The result describes local PCM only. */
    fun run(): Result {
        if (isStopped) return Result.STOPPED
        if (!claimed.compareAndSet(false, true)) return Result.USED
        val result = try {
            when {
                isStopped -> Result.STOPPED
                enabled -> pump()
                else -> Result.DISABLED
            }
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            Result.STOPPED
        } catch (_: Exception) {
            Result.FAILED
        } finally {
            closeResources()
        }
        // Publish only after cleanup. A stop that won this race takes precedence over any score.
        return if (isStopped) Result.STOPPED else result
    }

    /** Cancel from any thread and synchronously close the transmit gate. */
    fun stop() {
        stopped.countDown()
        closeResources()
    }

    private fun closeResources() {
        try {
            if (enabled) playback.close()
        } finally {
            speech.close()
        }
    }

    private fun pump(): Result {
        startedAt = time.nowNanos()
        playback.release()
        if (!playback.press()) return Result.FAILED

        var sending = true
        var nextFrame: ShortArray? = null
        var received = 0
        var wakeAt = 0L
        val receiveLimit = speech.receiveTickLimit
        try {
            while (sending || received < receiveLimit) {
                if (isStopped) return Result.STOPPED
                val now = elapsedNanos()
                if (now >= TimeoutNanos) return Result.TIMED_OUT
                if (now < wakeAt) {
                    time.awaitNanos(minOf(wakeAt, TimeoutNanos) - now, stopped)
                    continue
                }

                var generated: ShortArray? = null
                try {
                    playback.pumpFrame {
                        if (!canTransmit()) return@pumpFrame null
                        generated = nextFrame ?: speech.nextFrame()
                        // Look ahead only under PTT so EOF releases the gate on the last send.
                        nextFrame = if (generated != null) speech.nextFrame() else null
                        generated
                    }
                } finally {
                    generated?.fill(0)
                }

                val inbound = sink.take()
                try {
                    if (isStopped) return Result.STOPPED
                    if (elapsedNanos() >= TimeoutNanos) return Result.TIMED_OUT
                    if (sending) {
                        if (playback.talkState != MutedPlayback.TalkState.TALKING) return Result.REFUSED
                        if (generated == null) return Result.FAILED
                        if (nextFrame == null) {
                            playback.release()
                            sending = false
                        }
                    }
                    if (received < receiveLimit) {
                        // VoicePort supplies sequential PCM. Only an empty poll is a silent slot.
                        if (!speech.receiveTick(inbound)) return Result.FAILED
                        received++
                    }
                } finally {
                    inbound?.fill(0)
                }

                // Skip elapsed wake deadlines and leave time after a late wake or stalled tick.
                val finished = elapsedNanos()
                if (finished >= TimeoutNanos) return Result.TIMED_OUT
                val nextDeadline = (now / FrameNanos + 1) * FrameNanos
                wakeAt = maxOf(nextDeadline, finished + MinimumTickGapNanos)
            }
            val matched = speech.finish()
            if (elapsedNanos() >= TimeoutNanos) return Result.TIMED_OUT
            return if (matched) Result.PEER_MATCHED else Result.PEER_UNMATCHED
        } finally {
            nextFrame?.fill(0)
        }
    }

    private object MonotonicTime : Time {
        override fun nowNanos(): Long = System.nanoTime()

        override fun awaitNanos(nanos: Long, stopped: CountDownLatch) {
            stopped.await(nanos, TimeUnit.NANOSECONDS)
        }
    }

    private companion object {
        const val FrameNanos = MutedPlayback.FrameMillis * 1_000_000L
        const val MinimumTickGapNanos = 15_000_000L
        // Either staged phrase can last 10 s, with another 200 ms of receive alignment.
        const val TimeoutNanos = 12_000_000_000L
    }
}
