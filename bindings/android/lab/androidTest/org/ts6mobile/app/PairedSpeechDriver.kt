package org.ts6mobile.app

import android.content.Context
import android.os.Looper
import android.os.SystemClock.elapsedRealtime
import java.nio.ByteBuffer
import java.nio.ByteOrder.LITTLE_ENDIAN
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicBoolean
import org.ts6mobile.app.PairedSpeechFiles.Exchange
import uniffi.windows_compat.Attempt
import uniffi.windows_compat.End
import uniffi.windows_compat.newLocalInput

private const val SpeechSha256 = "12d21d21d75c3b5726cc2bfafccbc191a5094d62b4389c1acc369491924f927e"
private const val AttemptLimit = 90_000L
private const val CleanupReserve = 5_000L
private const val PcmSize = MutedPlayback.FrameSamples * 2

/** Entry point for one explicitly selected run in a disposable app process. */
internal object PairedSpeechDriver {
    enum class Outcome {
        VERIFIED_AND_STOPPED,
        WRONG_THREAD, ALREADY_USED, INPUT, STARTUP, OPEN, PROOF, POLICY, READY, GO, PUMP,
        RELEASE, RESTORE, REPORT, FINISH, CLEANUP, TIMEOUT, INTERRUPTED,
    }

    private val claimed = AtomicBoolean()

    fun run(context: Context): Outcome {
        if (Looper.myLooper() == Looper.getMainLooper()) return Outcome.WRONG_THREAD
        if (!claimed.compareAndSet(false, true)) return Outcome.ALREADY_USED

        val deadline = elapsedRealtime() + AttemptLimit
        val activeUntil = deadline - CleanupReserve
        val files = try {
            PairedSpeechFiles(context.noBackupFilesDir.toPath(), activeUntil)
        } catch (_: Exception) {
            return Outcome.INPUT
        }
        if (Thread.currentThread().isInterrupted) {
            return if (files.cleanup()) Outcome.INTERRUPTED else Outcome.CLEANUP
        }

        val run = SpeechRun(files)
        val task = FutureTask { run.drive() }
        val wakeStopper = CountDownLatch(1)
        // The latch publishes the cancellation decision to the already-started stopper.
        var stopRequested = false
        val stop = FutureTask {
            wakeStopper.await()
            !stopRequested || run.stopAndScrub()
        }

        // A failed start on either path leaves no worker able to open an attempt.
        if (!startThread(stop, "paired-speech-stop")) return startupFailure(files)
        try {
            if (!startThread(task, "paired-speech-worker")) return startupFailure(files)

            var interrupted = false
            try {
                return task.get((activeUntil - elapsedRealtime()).coerceAtLeast(0), MILLISECONDS)
            } catch (_: TimeoutException) {
                // Stop remains available while the worker is blocked in Rust.
            } catch (_: InterruptedException) {
                interrupted = true
            } catch (_: ExecutionException) {
                return Outcome.CLEANUP
            }

            files.cancel()
            stopRequested = true
            wakeStopper.countDown()
            try {
                // Both waits use the same deadline. The worker retains exclusive disposal ownership.
                for (pending in listOf(task, stop)) {
                    while (true) {
                        try {
                            pending.get((deadline - elapsedRealtime()).coerceAtLeast(0), MILLISECONDS)
                            break
                        } catch (_: InterruptedException) {
                            interrupted = true
                        }
                    }
                }
                val outcome = task.get()
                return when {
                    !stop.get() || outcome == Outcome.CLEANUP -> Outcome.CLEANUP
                    interrupted -> Outcome.INTERRUPTED
                    outcome == Outcome.VERIFIED_AND_STOPPED -> outcome
                    else -> Outcome.TIMEOUT
                }
            } catch (_: TimeoutException) {
                return Outcome.CLEANUP
            } catch (_: ExecutionException) {
                return Outcome.CLEANUP
            } finally {
                if (interrupted) Thread.currentThread().interrupt()
            }
        } finally {
            // Release the unused stopper on normal completion or failed worker startup.
            wakeStopper.countDown()
        }
    }

    private fun startupFailure(files: PairedSpeechFiles): Outcome =
        if (files.cleanup()) Outcome.STARTUP else Outcome.CLEANUP

    private fun startThread(task: Runnable, name: String): Boolean = try {
        Thread(task, name).apply { isDaemon = true }.start()
        true
    } catch (_: RuntimeException) {
        false
    } catch (_: OutOfMemoryError) {
        false
    }

    private class SpeechRun(private val files: PairedSpeechFiles) {
        // The observer may use this gate to stop, but only the worker waits for End or destroys.
        private val stopGate = Any()
        private var attempt: Attempt? = null
        private var pump: LabVoicePump? = null
        private var stopResult: Boolean? = null

        fun drive(): Outcome {
            var phase = Outcome.INPUT
            var speech: LabSpeech? = null
            val retired: Boolean
            val scrubbed: Boolean
            try {
                files.checkActive()
                check(files.isFresh())
                val staged = files.takeSpeech()
                val current = try {
                    check(hasStagedSpeechDigest(staged))
                    val prepared = checkNotNull(LabSpeech.fromStagedPair(staged.copyOf()))
                    speech = prepared
                    val owner = files.takeOwner()
                    phase = Outcome.OPEN
                    val opened = try { open(owner, staged) } finally { owner.fill(0) }
                    synchronized(stopGate) {
                        files.checkActive()
                        pump = LabVoicePump(true, prepared, NativeSpeechPort(opened, files))
                    }
                    opened
                } finally {
                    staged.fill(0)
                }

                phase = Outcome.PROOF
                exchangeDigest(Exchange.PROOF, current.awaitVoiceProof()) { local, peer ->
                    !local.contentEquals(peer) && current.bindVoiceProof(peer)
                }
                phase = Outcome.POLICY
                exchangeDigest(Exchange.POLICY, current.awaitVoicePolicy()) { local, agreed ->
                    local.contentEquals(agreed) && current.agreeVoicePolicy(agreed)
                }
                phase = Outcome.READY
                check(current.awaitVoiceReady())
                val preparedPump = checkNotNull(pump)
                phase = Outcome.GO
                files.exchange(Exchange.GO)
                phase = Outcome.PUMP
                check(files.activeVoiceCall { current.authorizeVoice() })
                check(preparedPump.run() == LabVoicePump.Result.PEER_MATCHED)

                phase = Outcome.RELEASE
                check(current.awaitVoiceRelease())
                phase = Outcome.RESTORE
                files.exchange(Exchange.RESTORE)
                check(current.restoreVoiceMute())
                phase = Outcome.REPORT
                check(validSpeechReport(current.awaitVoiceReport()))
                phase = Outcome.FINISH
                files.exchange(Exchange.FINISH)
                phase = Outcome.VERIFIED_AND_STOPPED
            } catch (_: InterruptedException) {
                phase = Outcome.INTERRUPTED
            } catch (_: Exception) {
                // The current phase is the only diagnostic returned.
            } catch (_: LinkageError) {
                // Generated bindings may be unavailable in a mismatched lab package.
            } finally {
                retired = try {
                    retire(speech)
                } finally {
                    scrubbed = files.cleanup()
                }
            }
            return if (retired && scrubbed) phase else Outcome.CLEANUP
        }

        private fun retire(speech: LabSpeech?): Boolean {
            val stopped = stop()
            speech?.close()
            val current = attempt ?: return stopped
            val destroyed: Boolean
            val ended = try {
                cleanupCall { check(current.awaitEnd() == End.STOPPED) }
            } finally {
                destroyed = cleanupCall(current::destroy)
            }
            return stopped && ended && destroyed
        }

        private fun open(owner: ByteArray, staged: ByteArray): Attempt {
            val input = checkNotNull(newLocalInput(owner.size))
            try {
                for (index in owner.indices) check(input.appendByte(index, owner[index]))
                owner.fill(0)
                files.checkActive()
                val opened = checkNotNull(input.openPairedSpeech(staged))
                synchronized(stopGate) { attempt = opened }
                return opened
            } finally {
                input.destroy()
            }
        }

        private fun exchangeDigest(
            exchange: Exchange,
            digest: ByteArray?,
            accept: (ByteArray, ByteArray) -> Boolean,
        ) {
            val local = checkNotNull(digest)
            try {
                val reply = files.exchange(exchange, local)
                try { check(accept(local, reply)) } finally { reply.fill(0) }
            } finally {
                local.fill(0)
            }
        }

        fun stopAndScrub(): Boolean {
            val scrubbed: Boolean
            val stopped = try {
                stop()
            } finally {
                scrubbed = files.cleanup()
            }
            return stopped && scrubbed
        }

        private fun stop(): Boolean = synchronized(stopGate) {
            val current = attempt ?: return@synchronized true
            stopResult?.let { return@synchronized it }
            val nativeStopped = cleanupCall(current::requestStop)
            val pumpStopped = cleanupCall { pump?.stop() }
            (nativeStopped && pumpStopped).also { stopResult = it }
        }
    }

    private class NativeSpeechPort(
        private val attempt: Attempt,
        private val files: PairedSpeechFiles,
    ) : VoicePort {
        private val began = AtomicBoolean()

        override fun beginTalk(): Boolean = files.activeVoiceCall {
            began.set(true)
            attempt.beginTalk()
        }

        override fun sendVoice(pcm: ShortArray): Boolean {
            val bytes = encodeSpeechPcm(pcm)
            return try {
                files.activeVoiceCall { attempt.sendVoice(bytes) }
            } finally {
                bytes.fill(0)
            }
        }

        override fun takeVoice(): ShortArray? = attempt.takeVoice()?.let(::decodeSpeechPcm)

        override fun endTalk() {
            // The pump first resets local mute. Ending a fresh Rust port would cancel the pair.
            if (began.get()) attempt.endTalk()
        }
    }
}

/** A blocked native call may outlive the driver deadline. Release must always remain available. */
internal inline fun PairedSpeechFiles.activeVoiceCall(call: () -> Boolean): Boolean {
    checkActive()
    val result = call()
    checkActive()
    return result
}

internal fun hasStagedSpeechDigest(staged: ByteArray): Boolean {
    if (staged.size != PairedSpeechFiles.SpeechSize) return false
    val digest = MessageDigest.getInstance("SHA-256").digest(staged)
    return try {
        digest.indices.all { index ->
            (digest[index].toInt() and 0xff) == SpeechSha256.substring(2 * index, 2 * index + 2).toInt(16)
        }
    } finally {
        digest.fill(0)
    }
}

internal fun validSpeechReport(report: List<Int>?): Boolean {
    if (report?.size != 3) return false
    val (sent, expected, matched) = report
    return sent == 228 && expected == 227 && matched in 216..expected
}

internal fun encodeSpeechPcm(pcm: ShortArray): ByteArray {
    check(pcm.size == MutedPlayback.FrameSamples)
    val bytes = ByteBuffer.allocate(PcmSize).order(LITTLE_ENDIAN)
    bytes.asShortBuffer().put(pcm)
    return bytes.array()
}

internal fun decodeSpeechPcm(bytes: ByteArray): ShortArray = try {
    check(bytes.size == PcmSize)
    ShortArray(MutedPlayback.FrameSamples).also {
        ByteBuffer.wrap(bytes).order(LITTLE_ENDIAN).asShortBuffer().get(it)
    }
} finally {
    bytes.fill(0)
}

private inline fun cleanupCall(action: () -> Unit): Boolean = try {
    action()
    true
} catch (_: Exception) {
    false
} catch (_: LinkageError) {
    false
}
