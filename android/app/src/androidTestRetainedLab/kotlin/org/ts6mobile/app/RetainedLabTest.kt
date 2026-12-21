package org.ts6mobile.app

import android.os.Looper
import android.util.Log
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.TimeUnit.NANOSECONDS
import java.util.concurrent.TimeoutException
import uniffi.windows_compat.End
import uniffi.windows_compat.RetainedAttemptInterface

// Disposal after a returned End permits file cleanup even when the SDK release is unverified.
internal enum class LabRetirement(val canCloseInputs: Boolean) {
    VERIFIED(true),
    DISPOSED(true),
    UNVERIFIED(false),
}

internal class RetainedLabCleanup {
    private var interrupted = false

    fun <T> step(block: () -> T): T {
        captureInterrupt()
        return try {
            block()
        } finally {
            captureInterrupt()
        }
    }

    fun <T> awaitUntil(completion: CompletableFuture<T>, deadline: Long): T? {
        check(Looper.myLooper() !== Looper.getMainLooper())
        captureInterrupt()
        try {
            while (true) {
                val remaining = deadline - System.nanoTime()
                if (remaining <= 0L) return completion.getNow(null)
                try {
                    return completion.get(remaining, NANOSECONDS)
                } catch (_: TimeoutException) {
                    return null
                } catch (_: InterruptedException) {
                    interrupted = true
                }
            }
        } finally {
            captureInterrupt()
        }
    }

    fun restoreInterrupt() {
        if (interrupted) Thread.currentThread().interrupt()
    }

    private fun captureInterrupt() {
        if (Thread.interrupted()) interrupted = true
    }
}
