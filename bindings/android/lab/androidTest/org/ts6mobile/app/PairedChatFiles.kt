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

private const val ProofSize = 32
private const val MaxRecord = 1280
internal const val ChatExternalWait = 25_000L

/** The host creates this exchange directory once and never recreates it after cleanup. */
internal class PairedChatFiles(private val noBackup: Path, private val activeUntil: Long) {
    private val root = noBackup.resolve("paired-chat")
    private val record = root.resolve("owner.bin")
    private val proof = root.resolve("proof.bin")
    private val peer = root.resolve("peer.bin")
    private val ready = root.resolve("ready")
    private val go = root.resolve("go")
    private val received = root.resolve("received")
    private val finish = root.resolve("finish")
    private val staging = root.resolve(".paired-chat.tmp")
    private val hostStaging = root.resolve("host.tmp")
    private val exchangeFiles = listOf(record, proof, peer, ready, go, received, finish, staging, hostStaging)
    private var recordTaken = false
    private val closed = AtomicBoolean()

    fun cancel() { closed.set(true) }

    fun isFresh(): Boolean = isActive() && hasExchangeDirectory() && Files.isRegularFile(record, NOFOLLOW_LINKS) &&
        Files.newDirectoryStream(root).use { entries -> entries.all { it == record } }

    @Synchronized
    fun takeRecord(): ByteArray? {
        if (recordTaken || !isActive()) return null
        recordTaken = true
        return consume(record, 1, MaxRecord)
    }

    fun exchangeProof(local: ByteArray, cancelled: () -> Boolean): ByteArray? {
        if (local.size != ProofSize || cancelled() || !isActive()) return null
        check(hasExchangeDirectory()) { "Paired directory unavailable" }
        val until = chatExternalDeadline(activeUntil)
        check(!exists(peer) && !exists(go) && !exists(finish)) { "Unexpected paired signal" }
        if (!publish(proof, local)) return null
        var peerBytes: ByteArray? = null
        var transferred = false
        try {
            if (!waitForChatSignal(until, { cancelled() || !isActive() }) { hasExchangeDirectory() && exists(peer) }) return null
            val bytes = consume(peer, ProofSize, ProofSize) ?: return null
            peerBytes = bytes
            if (cancelled() || !isActive() || elapsedRealtime() >= until) return null
            transferred = true
            return bytes
        } finally {
            if (!transferred) {
                peerBytes?.fill(0)
                discardProof()
            }
        }
    }

    fun awaitGo(cancelled: () -> Boolean): Boolean {
        if (cancelled() || !isActive()) return false
        check(hasExchangeDirectory()) { "Paired directory unavailable" }
        val until = chatExternalDeadline(activeUntil)
        check(!exists(go) && !exists(finish)) { "Unexpected paired signal" }
        if (!publish(ready, ByteArray(0))) return false
        // The host publishes go after both peers have reported readiness.
        return waitForChatSignal(until, { cancelled() || !isActive() }) {
            requireNoEarlyFinish()
            consume(go, 0, 0) != null
        }
    }

    fun requireNoEarlyFinish() = check(isActive() && hasExchangeDirectory() && !exists(finish)) {
        "Unexpected paired signal"
    }

    fun publishReceived() {
        requireNoEarlyFinish()
        check(publish(received, ByteArray(0))) { "Paired exchange closed" }
    }

    fun takeFinish(): Boolean = consume(finish, 0, 0) != null

    fun cleanup(): Boolean {
        cancel()
        val interrupted = Thread.interrupted()
        return try { removeExchangeDirectory() } finally {
            if (interrupted) Thread.currentThread().interrupt()
        }
    }

    @Synchronized
    private fun removeExchangeDirectory(): Boolean {
        var clean = true
        repeat(3) {
            try {
                if (!Files.isDirectory(noBackup, NOFOLLOW_LINKS)) return false
                if (!Files.readAttributes(root, BasicFileAttributes::class.java, NOFOLLOW_LINKS).isDirectory) {
                    return false
                }
                for (path in exchangeFiles) {
                    try { deleteFile(path) } catch (_: Exception) { clean = false }
                }
                Files.delete(root)
                return clean
            } catch (_: DirectoryNotEmptyException) {
                // A host rename may have landed during the sweep. Retry known paths only.
            } catch (_: NoSuchFileException) {
                return clean
            } catch (_: Exception) {
                return false
            }
        }
        return false
    }

    @Synchronized
    private fun publish(path: Path, content: ByteArray): Boolean {
        if (!isActive()) return false
        check(hasExchangeDirectory()) { "Paired directory unavailable" }
        check(!exists(path)) { "Unexpected paired signal" }
        try {
            Files.write(staging, content, WRITE, CREATE_NEW, NOFOLLOW_LINKS)
            if (!isActive()) return false
            Files.move(staging, path, ATOMIC_MOVE)
        } finally {
            deleteFile(staging)
        }
        return true
    }

    @Synchronized
    private fun consume(path: Path, minimum: Int, maximum: Int): ByteArray? {
        if (!isActive() || !hasExchangeDirectory() || !exists(path)) return null
        var bytes: ByteArray? = null
        var transferred = false
        try {
            try {
                check(Files.isRegularFile(path, NOFOLLOW_LINKS)) { "Invalid paired input" }
                FileChannel.open(path, READ, NOFOLLOW_LINKS).use { channel ->
                    val size = channel.size()
                    check(size in minimum.toLong()..maximum.toLong()) { "Invalid paired input" }
                    val buffer = ByteBuffer.wrap(ByteArray(size.toInt()).also { bytes = it })
                    while (buffer.hasRemaining()) check(channel.read(buffer) > 0) { "Incomplete paired read" }
                    check(channel.size() == size) { "Changed paired input" }
                }
            } finally {
                deleteFile(path)
            }
            if (!isActive()) return null
            transferred = true
            return bytes
        } finally {
            if (!transferred) bytes?.fill(0)
        }
    }

    @Synchronized
    private fun discardProof() {
        if (hasExchangeDirectory()) {
            try { deleteFile(peer) } finally { deleteFile(proof) }
        }
    }

    private fun isActive() = !closed.get() && !Thread.currentThread().isInterrupted && elapsedRealtime() < activeUntil

    private fun hasExchangeDirectory() = Files.isDirectory(noBackup, NOFOLLOW_LINKS) &&
        Files.isDirectory(root, NOFOLLOW_LINKS)

    private fun exists(path: Path) = Files.exists(path, NOFOLLOW_LINKS)

    private fun deleteFile(path: Path) {
        check(!Files.isDirectory(path, NOFOLLOW_LINKS)) { "Unexpected paired entry" }
        try {
            if (path == record && Files.isRegularFile(path, NOFOLLOW_LINKS)) wipeRecord(path)
        } finally {
            Files.deleteIfExists(path)
        }
    }

    private fun wipeRecord(path: Path) {
        var interrupted = Thread.interrupted()
        try {
            repeat(2) { attempt ->
                try {
                    FileChannel.open(path, WRITE, NOFOLLOW_LINKS).use { channel ->
                        val zeros = ByteBuffer.allocate(minOf(channel.size(), MaxRecord.toLong()).toInt())
                        while (zeros.hasRemaining()) check(channel.write(zeros) > 0) { "Incomplete paired wipe" }
                        channel.force(true)
                    }
                    return
                } catch (failure: ClosedByInterruptException) {
                    interrupted = true
                    Thread.interrupted()
                    if (attempt == 1) throw failure
                }
            }
        } finally {
            if (interrupted) Thread.currentThread().interrupt()
        }
    }
}

internal fun chatExternalDeadline(activeUntil: Long) = minOf(activeUntil, elapsedRealtime() + ChatExternalWait)

internal fun waitForChatSignal(until: Long, cancelled: () -> Boolean, ready: () -> Boolean): Boolean {
    while (!cancelled() && elapsedRealtime() < until) {
        if (Thread.currentThread().isInterrupted) throw InterruptedException()
        if (ready()) return !cancelled() && elapsedRealtime() < until
        val remaining = until - elapsedRealtime()
        if (remaining > 0) Thread.sleep(minOf(40L, remaining))
    }
    return false
}
