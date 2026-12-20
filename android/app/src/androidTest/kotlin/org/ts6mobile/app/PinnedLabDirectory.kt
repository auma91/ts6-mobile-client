package org.ts6mobile.app

import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants.ENOENT
import android.system.OsConstants.O_CLOEXEC
import android.system.OsConstants.O_NOFOLLOW
import android.system.OsConstants.O_NONBLOCK
import android.system.OsConstants.O_RDONLY
import android.system.OsConstants.S_ISDIR
import android.system.StructStat
import java.io.FileDescriptor
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths

/**
 * Directory-relative lab operations on caller-owned child names.
 * Serialize use and close, and close children before parents.
 */
internal class PinnedLabDirectory private constructor(
    private val descriptor: ParcelFileDescriptor,
    private val originalName: String,
    private val identity: StructStat,
) : AutoCloseable {
    private val anchor = "/proc/self/fd/${descriptor.fd}"
    private val closeLock = Any()
    private var closed = false

    fun isStillNamed(): Boolean {
        check(!closed)
        return lstat(originalName)?.let { S_ISDIR(it.st_mode) && identity.sameLabEntry(it) } == true
    }

    fun openDirectory(name: String): PinnedLabDirectory? = pin(childPath(name))

    fun entry(name: String): StructStat? = lstat(childPath(name))

    /** The caller closes the returned descriptor. The final component is never followed. */
    fun openFile(name: String, flags: Int, mode: Int = 0): FileDescriptor =
        Os.open(childPath(name), flags or O_NOFOLLOW or O_NONBLOCK or O_CLOEXEC, mode)

    /** Atomically renames a child within this pinned directory. */
    fun rename(source: String, destination: String) = Os.rename(childPath(source), childPath(destination))

    fun deleteIfExists(name: String, beforeDelete: () -> Unit = {}): Boolean {
        synchronized(closeLock) {
            check(!closed)
            requireChildName(name)
        }
        // The callback can close this pin or wait for another thread to close it.
        beforeDelete()
        return synchronized(closeLock) {
            Files.deleteIfExists(Paths.get(childPath(name)))
        }
    }

    override fun close() {
        synchronized(closeLock) {
            if (closed) return
            closed = true
            descriptor.close()
        }
    }

    private fun childPath(name: String): String {
        check(!closed)
        requireChildName(name)
        return "$anchor/$name"
    }

    private fun requireChildName(name: String) {
        require(name.isNotEmpty() && name != "." && name != ".." && '/' !in name && '\u0000' !in name)
    }

    companion object {
        fun pin(path: Path): PinnedLabDirectory? = if (path.isAbsolute) pin(path.toString()) else null

        private fun pin(path: String): PinnedLabDirectory? {
            val entry = lstat(path)?.takeIf { S_ISDIR(it.st_mode) } ?: return null
            val opened = Os.open(path, O_RDONLY or O_NOFOLLOW or O_NONBLOCK or O_CLOEXEC, 0)
            var descriptor: ParcelFileDescriptor? = null
            var handedOff = false
            try {
                try {
                    val current = Os.fstat(opened)
                    if (!S_ISDIR(current.st_mode) || !entry.sameLabEntry(current)) return null
                    descriptor = ParcelFileDescriptor.dup(opened)
                } finally {
                    Os.close(opened)
                }
                val directory = PinnedLabDirectory(checkNotNull(descriptor), path, entry)
                // Follow the proc descriptor symlink deliberately. A usable anchor must resolve
                // to the directory we opened; callers have no ordinary-path fallback.
                val anchored = Os.stat(directory.anchor)
                if (!S_ISDIR(anchored.st_mode) || !entry.sameLabEntry(anchored) || !directory.isStillNamed()) {
                    return null
                }
                handedOff = true
                return directory
            } finally {
                if (!handedOff) descriptor?.close()
            }
        }

        private fun lstat(path: String): StructStat? = try {
            Os.lstat(path)
        } catch (failure: ErrnoException) {
            if (failure.errno != ENOENT) throw failure
            null
        }
    }
}

internal fun StructStat.sameLabEntry(other: StructStat): Boolean = st_dev == other.st_dev && st_ino == other.st_ino
