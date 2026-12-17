package org.ts6mobile.app

import android.os.SystemClock.elapsedRealtime
import java.nio.ByteBuffer
import java.nio.channels.ClosedByInterruptException
import java.nio.channels.FileChannel
import java.nio.file.DirectoryNotEmptyException
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.NoSuchFileException
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.nio.file.StandardOpenOption.READ
import java.nio.file.StandardOpenOption.WRITE
import java.nio.file.attribute.BasicFileAttributes
import java.util.concurrent.atomic.AtomicBoolean

private const val OwnerSizeLimit = 1280
private const val DigestSize = 32
private const val ExternalWait = 25_000L
private const val SignalPoll = 5L

/** The host creates the exchange directory once before launch and publishes replies inside it. */
internal class PairedSpeechFiles(
    private val noBackup: Path,
    private val activeUntil: Long,
    private val now: () -> Long = { elapsedRealtime() },
) {
    companion object {
        const val SpeechSize = 871_592
    }

    enum class Exchange(val request: String, val reply: String, val size: Int) {
        PROOF("proof.bin", "peer.bin", DigestSize),
        POLICY("policy.bin", "agreed.bin", DigestSize),
        GO("ready", "go", 0),
        RESTORE("released", "restore", 0),
        FINISH("received", "finish", 0),
    }

    private val root = noBackup.resolve("paired-speech")
    private val owner = root.resolve("owner.bin")
    private val speech = root.resolve("speech.bin")
    private val staging = root.resolve(".paired-speech.tmp")
    private val hostStaging = root.resolve("host.tmp")
    private val cancelled = AtomicBoolean()

    fun cancel() { cancelled.set(true) }

    fun checkActive() {
        if (Thread.currentThread().isInterrupted) throw InterruptedException()
        check(!cancelled.get() && now() < activeUntil)
    }

    @Synchronized
    fun isFresh(): Boolean = hasExchangeDirectory() &&
        Files.isRegularFile(owner, NOFOLLOW_LINKS) && Files.isRegularFile(speech, NOFOLLOW_LINKS) &&
        Files.newDirectoryStream(root).use { entries ->
            entries.all { it == owner || it == speech }
        }

    @Synchronized
    fun takeOwner(): ByteArray = consume(owner, 1, OwnerSizeLimit, OwnerSizeLimit)

    @Synchronized
    fun takeSpeech(): ByteArray = consume(speech, SpeechSize, SpeechSize, SpeechSize)

    fun exchange(exchange: Exchange, content: ByteArray = ByteArray(0)): ByteArray {
        val until = minOf(activeUntil, now() + ExternalWait)
        publish(exchange, content)
        while (true) {
            checkActive()
            val remaining = until - now()
            check(remaining > 0)
            takeReply(exchange)?.let {
                if (!cancelled.get() && now() < until) return it
                it.fill(0)
                error("Paired wait expired")
            }
            Thread.sleep(minOf(SignalPoll, remaining))
        }
    }

    @Synchronized
    private fun publish(exchange: Exchange, content: ByteArray) {
        checkActive()
        check(hasExchangeDirectory())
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
        check(hasExchangeDirectory())
        checkNoEarlyReplies(exchange.ordinal + 1)
        val reply = root.resolve(exchange.reply)
        return if (Files.exists(reply, NOFOLLOW_LINKS)) consume(reply, exchange.size, exchange.size) else null
    }

    private fun checkNoEarlyReplies(start: Int) {
        check(Exchange.entries.drop(start).none { Files.exists(root.resolve(it.reply), NOFOLLOW_LINKS) })
    }

    private fun hasExchangeDirectory(): Boolean =
        Files.isDirectory(noBackup, NOFOLLOW_LINKS) && Files.isDirectory(root, NOFOLLOW_LINKS)

    fun cleanup(): Boolean {
        cancel()
        val interrupted = Thread.interrupted()
        return try {
            scrubDirectory()
        } finally {
            if (interrupted) Thread.currentThread().interrupt()
        }
    }

    @Synchronized
    private fun scrubDirectory(): Boolean {
        var clean = true
        // One host reply can be in flight. Retry if it lands after a sweep.
        repeat(3) {
            try {
                if (!Files.isDirectory(noBackup, NOFOLLOW_LINKS)) return false
                if (!Files.readAttributes(root, BasicFileAttributes::class.java, NOFOLLOW_LINKS).isDirectory) {
                    return false
                }
            } catch (_: NoSuchFileException) {
                return clean
            } catch (_: Exception) {
                return false
            }

            clean = tryRemove(owner, OwnerSizeLimit) && clean
            clean = tryRemove(speech, SpeechSize) && clean
            clean = tryRemove(staging) && clean
            clean = tryRemove(hostStaging) && clean
            for (exchange in Exchange.entries) {
                clean = tryRemove(root.resolve(exchange.request)) && clean
                clean = tryRemove(root.resolve(exchange.reply)) && clean
            }
            try {
                Files.delete(root)
                // A late rename can no longer target this directory.
                return clean
            } catch (_: DirectoryNotEmptyException) {
                // A later sweep handles known entries only.
            } catch (_: NoSuchFileException) {
                return clean
            } catch (_: Exception) {
                return false
            }
        }
        return false
    }

    private fun tryRemove(path: Path, wipe: Int = 0): Boolean = try {
        remove(path, wipe)
        true
    } catch (_: Exception) {
        false
    }

    private fun consume(path: Path, minimum: Int, maximum: Int, wipe: Int = 0): ByteArray {
        checkActive()
        check(hasExchangeDirectory())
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
            checkActive()
            return checkNotNull(bytes)
        } catch (failure: Exception) {
            bytes?.fill(0)
            throw failure
        }
    }

    private fun remove(path: Path, wipe: Int = 0) {
        check(!Files.isDirectory(path, NOFOLLOW_LINKS))
        try {
            if (wipe > 0 && Files.isRegularFile(path, NOFOLLOW_LINKS)) wipeInput(path, wipe)
        } finally {
            Files.deleteIfExists(path)
        }
    }

    private fun wipeInput(path: Path, limit: Int) {
        // FileChannel closes on interrupt. Complete the wipe and restore the flag for the caller.
        var interrupted = Thread.interrupted()
        try {
            while (true) {
                try {
                    FileChannel.open(path, WRITE, NOFOLLOW_LINKS).use { channel ->
                        var remaining = minOf(channel.size(), limit.toLong()).toInt()
                        val zeros = ByteBuffer.allocate(minOf(remaining, 8192))
                        while (remaining > 0) {
                            zeros.clear()
                            zeros.limit(minOf(remaining, zeros.capacity()))
                            while (zeros.hasRemaining()) check(channel.write(zeros) > 0)
                            remaining -= zeros.limit()
                        }
                    }
                    return
                } catch (_: ClosedByInterruptException) {
                    interrupted = true
                    Thread.interrupted()
                }
            }
        } finally {
            if (interrupted) Thread.currentThread().interrupt()
        }
    }
}
