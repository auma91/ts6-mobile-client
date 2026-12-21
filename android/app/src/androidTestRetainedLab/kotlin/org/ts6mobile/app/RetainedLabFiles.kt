package org.ts6mobile.app

import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants.O_CREAT
import android.system.OsConstants.O_EXCL
import android.system.OsConstants.O_RDONLY
import android.system.OsConstants.O_WRONLY
import android.system.OsConstants.S_IRUSR
import android.system.OsConstants.S_ISREG
import android.system.OsConstants.S_IWUSR
import android.system.StructStat
import java.io.IOException
import java.io.InterruptedIOException
import java.nio.file.Path
import java.security.MessageDigest

private const val MaxRecord = 1280
private val RequiredFrame = "emulator-host-only-v1\nmuted-native-owner-v1\n".encodeToByteArray()

internal fun isRetainedLabRunNonce(nonce: String?): Boolean =
    nonce != null && nonce.length == 32 && nonce.all { it in '0'..'9' || it in 'a'..'f' }

/** Each admission gets one chance to consume its own file. The caller owns any returned array. */
internal class RetainedLabFiles private constructor(
    private val directory: PinnedLabDirectory?,
    private val root: PinnedLabDirectory?,
    private val beforeOperation: (InputOperation) -> Unit,
    private val syntheticExtraLinkAt: ((LinkCountCheck) -> Boolean)? = null,
    private val cancelled: () -> Boolean = { false },
) : AutoCloseable {
    internal enum class InputOperation { OPEN, CONSUME, CLEANUP }
    internal enum class LinkCountCheck { ENTRY, OPEN, BEFORE_UNLINK, AFTER_UNLINK }

    private val inputs = listOf("retained-first.bin", "retained-rejoin.bin")
    private var next = 0
    private var closed = false
    private var firstDestinationDigest: ByteArray? = null

    companion object {
        fun forSyntheticFixture(
            directory: Path,
            extraLinkAt: ((LinkCountCheck) -> Boolean)? = null,
            beforeOperation: (InputOperation) -> Unit = {},
        ) = RetainedLabFiles(pinRoot(directory), null, beforeOperation, extraLinkAt)

        fun claim(
            noBackup: Path,
            nonce: String?,
            beforeOperation: (InputOperation) -> Unit = {},
            cancelled: () -> Boolean = { Thread.currentThread().isInterrupted },
        ): RetainedLabFiles? {
            if (!isRetainedLabRunNonce(nonce) || cancelled()) return null
            val root = pinRoot(noBackup) ?: return null
            var run: PinnedLabDirectory? = null
            var owner: RetainedLabFiles? = null
            var handedOff = false
            var claimFailure: Throwable? = null
            try {
                val directory = root.openDirectory("retained-$nonce") ?: return null
                run = directory
                val files = RetainedLabFiles(directory, root, beforeOperation, cancelled = cancelled)
                if (!files.hasDirectory()) return null
                // Keep the reservation in the pinned root for the life of this install.
                val marker = root.openFile(".retained-$nonce.claimed", O_WRONLY or O_CREAT or O_EXCL, S_IRUSR or S_IWUSR)
                owner = files
                Os.close(marker)
                if (cancelled() || !files.hasDirectory()) return null
                handedOff = true
                return files
            } catch (_: IOException) {
                return null
            } catch (_: ErrnoException) {
                return null
            } catch (failure: Throwable) {
                claimFailure = failure
                throw failure
            } finally {
                if (!handedOff) {
                    var cleanupFailure = claimFailure
                    val claimedOwner = owner
                    if (claimedOwner != null) {
                        cleanupFailure = claimedOwner.closeKeepingFailure(claimFailure)
                    } else {
                        try {
                            cleanupFailure = captureCleanupFailure(cleanupFailure) { run?.close() }
                        } finally {
                            cleanupFailure = captureCleanupFailure(cleanupFailure) { root.close() }
                        }
                    }
                    if (claimFailure == null && cleanupFailure != null) throw cleanupFailure
                }
            }
        }

        private fun pinRoot(path: Path): PinnedLabDirectory? = try {
            PinnedLabDirectory.pin(path)
        } catch (_: IOException) {
            null
        } catch (_: ErrnoException) {
            null
        }
    }

    @Synchronized
    fun takeRecord(): ByteArray? {
        if (next == inputs.size) return null
        val rejoining = next != 0
        val name = inputs[next++]
        var record: ByteArray? = null
        var destinationDigest: ByteArray? = null
        var transferred = false
        var demandFailure: Throwable? = null
        try {
            val directory = directory ?: return null
            if (isCancelled() || !hasDirectory()) return null
            val entry = directory.entry(name) ?: return null
            if (!entry.isRecord(LinkCountCheck.ENTRY)) return null

            beforeOperation(InputOperation.OPEN)
            if (isCancelled()) return null
            val fd = directory.openFile(name, O_RDONLY)
            var readFailure: Throwable? = null
            try {
                val opened = Os.fstat(fd)
                if (!opened.isRecord(LinkCountCheck.OPEN) || !entry.sameLabEntry(opened) ||
                    entry.st_size != opened.st_size
                ) return null
                val bytes = ByteArray(opened.st_size.toInt()).also { record = it }
                var offset = 0
                while (offset < bytes.size) {
                    if (isCancelled()) return null
                    val count = Os.read(fd, bytes, offset, bytes.size - offset)
                    if (count <= 0) return null
                    offset += count
                }
                val digest = bytes.framedDestinationDigest() ?: return null
                destinationDigest = digest
                if (rejoining) {
                    val expected = firstDestinationDigest ?: return null
                    if (!MessageDigest.isEqual(expected, digest)) return null
                }
                if (!hasDirectory()) return null
                val current = directory.entry(name) ?: return null
                if (!current.isRecord(LinkCountCheck.BEFORE_UNLINK) || !opened.sameLabEntry(current) ||
                    current.st_size != opened.st_size
                ) return null
                val unlinked = directory.deleteIfExists(name) {
                    beforeOperation(InputOperation.CONSUME)
                    if (isCancelled()) throw IOException("Retained lab input consumption cancelled")
                }
                if (!unlinked) return null
                // A link created after the entry check still prevents transfer.
                val consumed = Os.fstat(fd)
                if (!consumed.hasLinkCount(0L, LinkCountCheck.AFTER_UNLINK) || consumed.st_size != opened.st_size ||
                    !hasDirectory()
                ) return null
            } catch (failure: Throwable) {
                readFailure = failure
                throw failure
            } finally {
                val primary = readFailure
                if (primary == null) Os.close(fd)
                else captureCleanupFailure(primary) { Os.close(fd) }
            }
            if (isCancelled() || closed) return null
            if (rejoining) {
                clearFirstDestinationDigest()
            } else {
                firstDestinationDigest = destinationDigest
                destinationDigest = null
            }
            transferred = true
            return record
        } catch (_: InterruptedIOException) {
            Thread.currentThread().interrupt()
            return null
        } catch (_: IOException) {
            return null
        } catch (_: ErrnoException) {
            return null
        } catch (failure: Throwable) {
            demandFailure = failure
            throw failure
        } finally {
            destinationDigest?.fill(0)
            if (!transferred) {
                record?.fill(0)
                val cleanupFailure = closeKeepingFailure(demandFailure)
                if (demandFailure == null && cleanupFailure != null) throw cleanupFailure
            }
        }
    }

    override fun close() {
        closeKeepingFailure(null)?.let { throw it }
    }

    @Synchronized
    private fun closeKeepingFailure(primary: Throwable?): Throwable? {
        if (closed) return primary
        closed = true
        next = inputs.size
        clearFirstDestinationDigest()
        val interrupted = Thread.interrupted()
        var firstFailure = primary

        fun attempt(operation: () -> Unit) {
            firstFailure = captureCleanupFailure(firstFailure, operation)
        }

        try {
            if (directory != null) {
                for (name in inputs) {
                    attempt { beforeOperation(InputOperation.CLEANUP) }
                    attempt { directory.deleteIfExists(name) }
                }
            }
        } finally {
            try {
                try {
                    attempt { directory?.close() }
                } finally {
                    attempt { root?.close() }
                }
            } finally {
                if (interrupted) Thread.currentThread().interrupt()
            }
        }
        return firstFailure
    }

    private fun clearFirstDestinationDigest() {
        firstDestinationDigest?.fill(0)
        firstDestinationDigest = null
    }

    private fun isCancelled(): Boolean = cancelled() || Thread.currentThread().isInterrupted

    private fun hasDirectory(): Boolean = root?.isStillNamed() != false && directory?.isStillNamed() == true

    private fun StructStat.isRecord(check: LinkCountCheck): Boolean =
        S_ISREG(st_mode) && st_size in 1L..MaxRecord.toLong() && hasLinkCount(1L, check)

    // The fixture can model an extra link only after the real count matches.
    private fun StructStat.hasLinkCount(expected: Long, check: LinkCountCheck): Boolean =
        st_nlink == expected && syntheticExtraLinkAt?.invoke(check) != true
}

private fun ByteArray.framedDestinationDigest(): ByteArray? {
    if (size <= RequiredFrame.size || !RequiredFrame.indices.all { this[it] == RequiredFrame[it] }) return null
    // Find the UID, room and port terminators. Native input validates the fields.
    var end = RequiredFrame.size
    repeat(3) {
        while (end < size && this[end] != '\n'.code.toByte()) end++
        if (end == size) return null
        end++
    }
    val digest = MessageDigest.getInstance("SHA-256")
    digest.update(this, RequiredFrame.size, end - RequiredFrame.size)
    return digest.digest()
}

private inline fun captureCleanupFailure(first: Throwable?, operation: () -> Unit): Throwable? {
    try {
        operation()
    } catch (failure: Throwable) {
        if (first === failure) return first
        val reported = when (failure) {
            is IOException, is ErrnoException -> IllegalStateException("Retained lab input cleanup failed")
            else -> failure
        }
        if (first == null) return reported
        first.addSuppressed(reported)
    }
    return first
}
