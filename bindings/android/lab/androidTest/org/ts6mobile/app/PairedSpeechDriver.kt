package org.ts6mobile.app

import android.content.Context
import android.os.Looper
import android.os.SystemClock.elapsedRealtime
import java.nio.ByteBuffer
import java.nio.ByteOrder.LITTLE_ENDIAN
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.nio.file.StandardOpenOption.READ
import java.nio.file.StandardOpenOption.WRITE
import java.security.MessageDigest
import java.util.concurrent.ExecutionException
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicBoolean
import org.ts6mobile.app.PairedSpeechFiles.Exchange
import uniffi.windows_compat.Attempt
import uniffi.windows_compat.End
import uniffi.windows_compat.newLocalInput

private const val OwnerSizeLimit = 1280
private const val SpeechSize = 871_592
private const val SpeechSha256 = "12d21d21d75c3b5726cc2bfafccbc191a5094d62b4389c1acc369491924f927e"
private const val DigestSize = 32
private const val ExternalWait = 25_000L
private const val AttemptLimit = 90_000L
private const val CleanupReserve = 5_000L
private const val SignalPoll = 5L
private const val PcmSize = MutedPlayback.FrameSamples * 2

/** Entry point for one explicitly selected run in a disposable app process. */
internal object PairedSpeechDriver {
    enum class Outcome {
        VERIFIED_AND_STOPPED,
        WRONG_THREAD, ALREADY_USED, INPUT, OPEN, PROOF, POLICY, READY, GO, PUMP,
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
        if (Thread.currentThread().isInterrupted) files.cancel()
        val run = SpeechRun(files)
        val task = FutureTask { run.drive() }
        Thread(task, "paired-speech-worker").apply { isDaemon = true }.start()

        var interrupted = false
        try {
            return task.get((activeUntil - elapsedRealtime()).coerceAtLeast(0), MILLISECONDS)
        } catch (_: TimeoutException) {
            // The observer can stop the attempt even while its consumer is blocked in Rust.
        } catch (_: InterruptedException) {
            interrupted = true
        } catch (_: ExecutionException) {
            return Outcome.CLEANUP
        }

        files.cancel()
        val stop = FutureTask { run.stopAndScrub() }
        Thread(stop, "paired-speech-stop").apply { isDaemon = true }.start()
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
        } catch (_: TimeoutException) {
            return Outcome.CLEANUP
        } catch (_: ExecutionException) {
            return Outcome.CLEANUP
        } finally {
            if (interrupted) Thread.currentThread().interrupt()
        }
        val outcome = task.get()
        return when {
            !stop.get() || outcome == Outcome.CLEANUP -> Outcome.CLEANUP
            interrupted -> Outcome.INTERRUPTED
            outcome == Outcome.VERIFIED_AND_STOPPED -> outcome
            else -> Outcome.TIMEOUT
        }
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
                        pump = LabVoicePump(true, prepared, NativeSpeechPort(opened))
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
                files.checkActive()
                check(current.authorizeVoice())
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
            val stopped = stop()
            return files.cleanup() && stopped
        }

        private fun stop(): Boolean = synchronized(stopGate) {
            val current = attempt ?: return@synchronized true
            stopResult?.let { return@synchronized it }
            val nativeStopped = cleanupCall(current::requestStop)
            val pumpStopped = cleanupCall { pump?.stop() }
            (nativeStopped && pumpStopped).also { stopResult = it }
        }
    }

    private class NativeSpeechPort(private val attempt: Attempt) : VoicePort {
        private val began = AtomicBoolean()

        override fun beginTalk(): Boolean {
            began.set(true)
            return attempt.beginTalk()
        }

        override fun sendVoice(pcm: ShortArray): Boolean {
            val bytes = encodeSpeechPcm(pcm)
            return try { attempt.sendVoice(bytes) } finally { bytes.fill(0) }
        }

        override fun takeVoice(): ShortArray? = attempt.takeVoice()?.let(::decodeSpeechPcm)

        override fun endTalk() {
            // The pump first resets local mute. Ending a fresh Rust port would cancel the pair.
            if (began.get()) attempt.endTalk()
        }
    }
}

internal fun hasStagedSpeechDigest(staged: ByteArray): Boolean {
    if (staged.size != SpeechSize) return false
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

/** The host publishes replies atomically in the app's private no-backup directory. */
internal class PairedSpeechFiles(private val root: Path, private val activeUntil: Long) {
    enum class Exchange(val request: String, val reply: String, val size: Int) {
        PROOF("proof.bin", "peer.bin", DigestSize),
        POLICY("policy.bin", "agreed.bin", DigestSize),
        GO("ready", "go", 0),
        RESTORE("released", "restore", 0),
        FINISH("received", "finish", 0),
    }

    private val owner = root.resolve("owner.bin")
    private val speech = root.resolve("speech.bin")
    private val staging = root.resolve(".paired-speech.tmp")
    private val cancelled = AtomicBoolean()

    fun cancel() { cancelled.set(true) }

    fun checkActive() {
        if (Thread.currentThread().isInterrupted) throw InterruptedException()
        check(!cancelled.get() && elapsedRealtime() < activeUntil)
    }

    fun isFresh(): Boolean = Files.isDirectory(root, NOFOLLOW_LINKS) &&
        Files.isRegularFile(owner, NOFOLLOW_LINKS) && Files.isRegularFile(speech, NOFOLLOW_LINKS) &&
        Files.newDirectoryStream(root).use { entries ->
            entries.all { it == owner || it == speech }
        }

    @Synchronized
    fun takeOwner(): ByteArray = consume(owner, 1, OwnerSizeLimit, OwnerSizeLimit)

    @Synchronized
    fun takeSpeech(): ByteArray = consume(speech, SpeechSize, SpeechSize, SpeechSize)

    fun exchange(exchange: Exchange, content: ByteArray = ByteArray(0)): ByteArray {
        val until = minOf(activeUntil, elapsedRealtime() + ExternalWait)
        publish(exchange, content)
        while (true) {
            checkActive()
            val remaining = until - elapsedRealtime()
            check(remaining > 0)
            takeReply(exchange)?.let {
                if (!cancelled.get() && elapsedRealtime() < until) return it
                it.fill(0)
                error("Paired wait expired")
            }
            Thread.sleep(minOf(SignalPoll, remaining))
        }
    }

    @Synchronized
    private fun publish(exchange: Exchange, content: ByteArray) {
        checkActive()
        check(content.size == exchange.size)
        checkNoEarlyReplies(exchange.ordinal)
        val request = root.resolve(exchange.request)
        check(!Files.exists(request, NOFOLLOW_LINKS))
        try {
            Files.write(staging, content, CREATE_NEW, WRITE, NOFOLLOW_LINKS)
            Files.move(staging, request, ATOMIC_MOVE)
        } finally {
            remove(staging)
        }
    }

    @Synchronized
    private fun takeReply(exchange: Exchange): ByteArray? {
        checkActive()
        checkNoEarlyReplies(exchange.ordinal + 1)
        val reply = root.resolve(exchange.reply)
        return if (Files.exists(reply, NOFOLLOW_LINKS)) consume(reply, exchange.size, exchange.size) else null
    }

    private fun checkNoEarlyReplies(start: Int) {
        check(Exchange.entries.drop(start).none { Files.exists(root.resolve(it.reply), NOFOLLOW_LINKS) })
    }

    @Synchronized
    fun cleanup(): Boolean {
        cancel()
        if (!Files.isDirectory(root, NOFOLLOW_LINKS)) return false
        var clean = cleanupCall { remove(owner, OwnerSizeLimit) }
        clean = cleanupCall { remove(speech, SpeechSize) } && clean
        clean = cleanupCall { remove(staging) } && clean
        for (exchange in Exchange.entries) {
            clean = cleanupCall { remove(root.resolve(exchange.request)) } && clean
            clean = cleanupCall { remove(root.resolve(exchange.reply)) } && clean
        }
        return clean
    }

    private fun consume(path: Path, minimum: Int, maximum: Int, wipe: Int = 0): ByteArray {
        checkActive()
        var bytes: ByteArray? = null
        try {
            try {
                check(Files.isRegularFile(path, NOFOLLOW_LINKS))
                FileChannel.open(path, READ, NOFOLLOW_LINKS).use { channel ->
                    val size = channel.size()
                    check(size in minimum.toLong()..maximum.toLong())
                    val buffer = ByteBuffer.wrap(ByteArray(size.toInt()).also { bytes = it })
                    while (buffer.hasRemaining()) check(channel.read(buffer) > 0)
                    check(channel.size() == size)
                }
            } finally {
                remove(path, wipe)
            }
            return checkNotNull(bytes)
        } catch (failure: Exception) {
            bytes?.fill(0)
            throw failure
        }
    }

    private fun remove(path: Path, wipe: Int = 0) {
        check(!Files.isDirectory(path, NOFOLLOW_LINKS))
        try {
            if (wipe > 0 && Files.isRegularFile(path, NOFOLLOW_LINKS)) {
                FileChannel.open(path, WRITE, NOFOLLOW_LINKS).use { channel ->
                    var remaining = minOf(channel.size(), wipe.toLong()).toInt()
                    val zeros = ByteBuffer.allocate(minOf(remaining, 8192))
                    while (remaining > 0) {
                        zeros.clear()
                        zeros.limit(minOf(remaining, zeros.capacity()))
                        while (zeros.hasRemaining()) check(channel.write(zeros) > 0)
                        remaining -= zeros.limit()
                    }
                }
            }
        } finally {
            Files.deleteIfExists(path)
        }
    }
}
