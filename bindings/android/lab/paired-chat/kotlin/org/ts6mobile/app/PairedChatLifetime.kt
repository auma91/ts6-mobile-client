package org.ts6mobile.app

import java.util.concurrent.CompletableFuture
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import org.ts6mobile.app.NativeSessionPort.CloseResult
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.End
import uniffi.windows_compat.newLocalInput

/** Owns one native attempt. The caller shares [lock] for its projection and send grant. */
internal class PairedChatLifetime(
    private val lock: Any,
    private val recordForAttempt: () -> ByteArray?,
    private val open: (ByteArray, (AttemptInterface, () -> Unit) -> Unit) -> Unit,
    private val onRetired: (CloseResult) -> Unit,
    private val newThread: (Runnable, String) -> Thread = ::Thread,
) {
    private class Active(val attempt: AttemptInterface, val destroy: () -> Unit)

    private val sendGate = ReentrantLock()
    private val stopGate = ReentrantLock()
    private val startup = CompletableFuture<Boolean>()
    private val stopSignal = CompletableFuture<Unit>()
    private var started = false
    private var cancelled = false
    private var handle: Active? = null
    private var stopAttempted = false
    private var stopSucceeded = false
    private var stopClosed = false

    /**
     * Return true from [run] to join without requesting an extra stop.
     * [onEnded] withdraws the projection under [lock] after the native join.
     */
    fun start(run: (AttemptInterface) -> Boolean, onEnded: () -> Unit) {
        synchronized(lock) {
            if (started) return
            started = true
        }
        // Commit startup only after both workers have launched.
        val launched = try {
            newThread(Runnable { waitForStop() }, "paired-chat-stop").start()
            newThread(Runnable { if (startup.join()) runOwner(run, onEnded) }, "paired-chat-owner").start()
            true
        } catch (_: RuntimeException) {
            false
        } catch (_: OutOfMemoryError) {
            false
        }
        startup.complete(launched)
        if (!launched) {
            stopSignal.complete(Unit)
            pairedChatBindingResult { onRetired(CloseResult.FAILED) }
        }
    }

    /** [claim] consumes the caller's grant under the same lock that fences cancellation. */
    fun send(claim: () -> Boolean, request: (AttemptInterface) -> Boolean): Boolean {
        if (!sendGate.tryLock()) return false
        try {
            val native = synchronized(lock) {
                val active = handle ?: return false
                if (cancelled || !claim()) return false
                active.attempt
            }
            if (isCancelled()) return false
            return request(native)
        } finally {
            sendGate.unlock()
        }
    }

    /** [onCancelled] clears the caller's projection under [lock] before waking Stop. */
    fun close(onCancelled: () -> Unit) {
        try {
            synchronized(lock) {
                if (cancelled) return
                cancelled = true
                pairedChatBindingResult(onCancelled)
            }
        } finally {
            stopSignal.complete(Unit)
        }
    }

    private fun waitForStop() {
        stopSignal.join()
        val active = synchronized(lock) { if (cancelled) handle else null }
        if (active != null) requestNativeStop(active)
    }

    fun isCancelled(): Boolean = synchronized(lock) { cancelled }

    private fun runOwner(run: (AttemptInterface) -> Boolean, onEnded: () -> Unit) {
        var result = CloseResult.STOPPED
        var awaitNaturalEnd = false
        try {
            if (isCancelled()) return
            result = CloseResult.UNVERIFIED_RELEASE
            recordForAttempt()?.let { record ->
                try {
                    if (!isCancelled()) open(record) { attempt, destroy ->
                        val opened = Active(attempt, destroy)
                        val stop = synchronized(lock) {
                            handle = opened
                            cancelled
                        }
                        // The stop worker may have already exited before attachment.
                        if (stop) requestNativeStop(opened)
                    }
                } finally {
                    record.fill(0)
                }
            }
            result = CloseResult.FAILED
            val active = synchronized(lock) { handle } ?: return
            if (isCancelled()) return
            awaitNaturalEnd = run(active.attempt)
        } catch (_: Exception) {
            // Retire any attached attempt even when a harness callback fails.
        } catch (_: LinkageError) {
            // Treat missing bindings as an uncertain open or let the attached attempt retire.
        } finally {
            try {
                val active = synchronized(lock) { handle }
                if (active != null) {
                    if (!awaitNaturalEnd) requestNativeStop(active)
                    result = retire(active, onEnded)
                }
            } finally {
                stopSignal.complete(Unit)
            }
            pairedChatBindingResult { onRetired(result) }
        }
    }

    private fun requestNativeStop(active: Active) = stopGate.withLock {
        if (!stopClosed && !stopAttempted) sendStopLocked(active)
    }

    private fun sendStopLocked(active: Active) {
        stopAttempted = true
        stopSucceeded = pairedChatBindingResult { active.attempt.requestStop() } != null
    }

    private fun retire(active: Active, onEnded: () -> Unit): CloseResult {
        // A cancelled send may still be in flight. Stop uses a separate gate to wake it.
        val (end, withdrawn) = sendGate.withLock {
            val joined = pairedChatBindingResult { active.attempt.awaitEnd() }
            // Never release the send gate with a joined handle still visible.
            val cleared = synchronized(lock) {
                handle = null
                pairedChatBindingResult(onEnded) != null
            }
            joined to cleared
        }
        val result = when (end) {
            End.STOPPED -> CloseResult.STOPPED
            End.FAILED -> CloseResult.FAILED
            null, End.UNVERIFIED_RELEASE -> CloseResult.UNVERIFIED_RELEASE
        }
        stopGate.withLock {
            stopClosed = true
            if (result == CloseResult.UNVERIFIED_RELEASE && !stopSucceeded) sendStopLocked(active)
        }
        val destroyed = pairedChatBindingResult(active.destroy) != null
        return if (destroyed && withdrawn) result else CloseResult.UNVERIFIED_RELEASE
    }
}

internal fun openPairedNativeChat(
    record: ByteArray,
    attach: (AttemptInterface, () -> Unit) -> Unit,
) {
    val input = newLocalInput(record.size) ?: return
    try {
        for (index in record.indices) {
            if (!input.appendByte(index, record[index])) return
        }
        input.openPairedChat()?.let { attach(it, it::destroy) }
    } finally {
        record.fill(0)
        input.destroy()
    }
}

internal inline fun <T> pairedChatBindingResult(call: () -> T): T? = try {
    call()
} catch (_: Exception) {
    null
} catch (_: LinkageError) {
    null
}
