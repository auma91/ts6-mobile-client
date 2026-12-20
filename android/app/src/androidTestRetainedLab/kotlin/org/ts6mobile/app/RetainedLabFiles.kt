package org.ts6mobile.app

import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants.O_CLOEXEC
import android.system.OsConstants.O_CREAT
import android.system.OsConstants.O_EXCL
import android.system.OsConstants.O_NOFOLLOW
import android.system.OsConstants.O_NONBLOCK
import android.system.OsConstants.O_RDONLY
import android.system.OsConstants.O_WRONLY
import android.system.OsConstants.S_IRUSR
import android.system.OsConstants.S_ISDIR
import android.system.OsConstants.S_ISREG
import android.system.OsConstants.S_IWUSR
import java.io.IOException
import java.io.InterruptedIOException
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path

private const val MaxRecord = 1280
private val RequiredFrame = "emulator-host-only-v1\nmuted-native-owner-v1\n".encodeToByteArray()

internal fun isRetainedLabRunNonce(nonce: String?): Boolean =
    nonce != null && nonce.length == 32 && nonce.all { it in '0'..'9' || it in 'a'..'f' }

/** Each admission gets one chance to consume its own file. The caller owns any returned array. */
internal class RetainedLabFiles private constructor(
    private val directory: Path,
    private val matchesDirectory: () -> Boolean,
    private val removeDirectoryOnClose: Boolean,
) : AutoCloseable {
    private val inputs = listOf(directory.resolve("retained-first.bin"), directory.resolve("retained-rejoin.bin"))
    private var next = 0
    private var ownershipEnded = false

    companion object {
        fun forSyntheticFixture(directory: Path) = RetainedLabFiles(
            directory,
            { Files.isDirectory(directory, NOFOLLOW_LINKS) },
            removeDirectoryOnClose = false,
        )

        fun claim(
            noBackup: Path,
            nonce: String?,
            cancelled: () -> Boolean = { Thread.currentThread().isInterrupted },
        ): RetainedLabFiles? {
            if (!isRetainedLabRunNonce(nonce) || cancelled()) return null
            val parent = directoryIdentity(noBackup) ?: return null
            val directory = noBackup.resolve("retained-$nonce")
            val run = directoryIdentity(directory) ?: return null
            val matchesDirectory = { directoryIdentity(noBackup) == parent && directoryIdentity(directory) == run }
            val files = RetainedLabFiles(directory, matchesDirectory, removeDirectoryOnClose = true)
            if (!matchesDirectory()) return null
            val marker = try {
                // Keep the reservation even when the claimed directory is removed or replaced.
                Os.open(
                    noBackup.resolve(".retained-$nonce.claimed").toString(),
                    O_WRONLY or O_CREAT or O_EXCL or O_NOFOLLOW or O_CLOEXEC,
                    S_IRUSR or S_IWUSR,
                )
            } catch (_: ErrnoException) {
                return null
            }

            var handedOff = false
            try {
                Os.close(marker)
                if (cancelled() || !files.hasDirectory()) return null
                handedOff = true
                return files
            } catch (_: ErrnoException) {
                return null
            } finally {
                if (!handedOff) files.close()
            }
        }

        private fun directoryIdentity(path: Path): Pair<Long, Long>? = try {
            val stat = Os.lstat(path.toString())
            if (S_ISDIR(stat.st_mode)) stat.st_dev to stat.st_ino else null
        } catch (_: ErrnoException) {
            null
        }
    }

    @Synchronized
    fun takeRecord(): ByteArray? {
        if (next == inputs.size) return null
        val path = inputs[next++]
        var record: ByteArray? = null
        var transferred = false
        try {
            if (Thread.currentThread().isInterrupted || !hasDirectory()) return null
            if (!Files.isRegularFile(path, NOFOLLOW_LINKS)) return null

            // A replaced entry must not cause a blocking open or follow a symlink.
            val fd = Os.open(path.toString(), O_RDONLY or O_CLOEXEC or O_NOFOLLOW or O_NONBLOCK, 0)
            try {
                val opened = Os.fstat(fd)
                if (!S_ISREG(opened.st_mode) || opened.st_size !in 1L..MaxRecord.toLong()) return null
                val bytes = ByteArray(opened.st_size.toInt()).also { record = it }
                var offset = 0
                while (offset < bytes.size) {
                    if (Thread.currentThread().isInterrupted) return null
                    val count = Os.read(fd, bytes, offset, bytes.size - offset)
                    if (count <= 0) return null
                    offset += count
                }
                if (bytes.size <= RequiredFrame.size || !RequiredFrame.indices.all { bytes[it] == RequiredFrame[it] }) {
                    return null
                }
                if (!hasDirectory()) return null
                val current = Os.lstat(path.toString())
                if (current.st_dev != opened.st_dev || current.st_ino != opened.st_ino ||
                    current.st_size != opened.st_size
                ) return null
                Files.delete(path)
            } finally {
                Os.close(fd)
            }
            if (Thread.currentThread().isInterrupted) return null
            transferred = true
            return record
        } catch (_: InterruptedIOException) {
            Thread.currentThread().interrupt()
            return null
        } catch (_: IOException) {
            return null
        } catch (_: ErrnoException) {
            return null
        } finally {
            if (!transferred) {
                record?.fill(0)
                close()
            }
        }
    }

    @Synchronized
    override fun close() {
        next = inputs.size
        val interrupted = Thread.interrupted()
        try {
            var clean = true
            for (path in inputs) {
                if (!hasDirectory()) break
                if (!remove(path)) clean = false
            }
            if (removeDirectoryOnClose && hasDirectory()) {
                ownershipEnded = remove(directory)
                if (!ownershipEnded) clean = false
            }
            check(clean) { "Retained lab input cleanup failed" }
        } finally {
            if (interrupted) Thread.currentThread().interrupt()
        }
    }

    private fun hasDirectory(): Boolean {
        if (ownershipEnded) return false
        if (matchesDirectory()) return true
        ownershipEnded = removeDirectoryOnClose
        return false
    }

    private fun remove(path: Path): Boolean = try {
        Files.deleteIfExists(path)
        true
    } catch (_: Exception) {
        false
    }
}
