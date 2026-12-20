package org.ts6mobile.app

import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants.O_CLOEXEC
import android.system.OsConstants.O_NOFOLLOW
import android.system.OsConstants.O_NONBLOCK
import android.system.OsConstants.O_RDONLY
import android.system.OsConstants.S_ISREG
import java.io.IOException
import java.io.InterruptedIOException
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path

private const val MaxRecord = 1280
private val RequiredFrame = "emulator-host-only-v1\nmuted-native-owner-v1\n".encodeToByteArray()

/** Each admission gets one chance to consume its own file. The caller owns any returned array. */
internal class RetainedLabFiles(private val noBackup: Path) : AutoCloseable {
    private val inputs = listOf(noBackup.resolve("retained-first.bin"), noBackup.resolve("retained-rejoin.bin"))
    private var next = 0

    @Synchronized
    fun takeRecord(): ByteArray? {
        if (next == inputs.size) return null
        val path = inputs[next++]
        var record: ByteArray? = null
        var transferred = false
        try {
            if (Thread.currentThread().isInterrupted || !Files.isDirectory(noBackup, NOFOLLOW_LINKS)) return null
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
                if (!Files.isDirectory(noBackup, NOFOLLOW_LINKS)) return null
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
        if (!Files.isDirectory(noBackup, NOFOLLOW_LINKS)) return
        var clean = true
        for (path in inputs) {
            try {
                Files.deleteIfExists(path)
            } catch (_: Exception) {
                clean = false
            }
        }
        check(clean) { "Retained lab input cleanup failed" }
    }
}
