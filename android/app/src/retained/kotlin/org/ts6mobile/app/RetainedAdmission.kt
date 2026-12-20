package org.ts6mobile.app

import java.util.Collections
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.app.SerializedAdmission.RosterUpdate
import uniffi.windows_compat.End
import uniffi.windows_compat.RetainedAttemptInterface
import uniffi.windows_compat.newLocalInput

/** The supplier transfers a fresh, owned array each time. Keep one port for the application lifetime. */
internal class RetainedAdmission(
    private val recordForAttempt: () -> ByteArray?,
    private val newInput: (Int) -> Input? = ::newRetainedInput,
) {
    val port = SerializedAdmission.retained(::openMuted)

    interface Input {
        fun appendByte(index: Int, value: Byte): Boolean
        fun openRetained(): Handle?
        fun destroy()
    }

    class Handle(val attempt: RetainedAttemptInterface, val destroy: () -> Unit)

    fun openMuted(): SerializedAdmission.RetainedAttempt? {
        val record = recordForAttempt() ?: return null
        var input: Input? = null
        var attempt: Attempt? = null
        try {
            try {
                val ownedInput = bindingCall { newInput(record.size) } ?: return null
                input = ownedInput
                for (index in record.indices) {
                    if (!bindingCall { ownedInput.appendByte(index, record[index]) }) return null
                }
                attempt = bindingCall { ownedInput.openRetained() }?.let(::Attempt)
            } finally {
                record.fill(0)
                input?.let { bindingCall(it::destroy) }
            }
        } catch (failure: Throwable) {
            // The factory still owns an attempt if releasing its input failed.
            attempt?.let {
                try {
                    it.requestStop()
                } finally {
                    it.awaitEnd()
                }
            }
            throw failure
        }
        return attempt
    }

    private class Attempt(private val handle: Handle) : SerializedAdmission.RetainedAttempt {
        private val ending = AtomicBoolean()
        @Volatile
        private var closeResult = CloseResult.UNVERIFIED_RELEASE
        private val stopGate = ReentrantLock()
        private var stopClosed = false
        private var stopCallSucceeded = false
        private var stopCalls = 0

        override fun nextRoster(): RosterUpdate? {
            if (ending.get()) return null
            val update = bindingCall { handle.attempt.awaitNext() } ?: return null
            val snapshot = update.snapshot
            return RosterUpdate(
                update.revision,
                MutedRoster(
                    rooms = Collections.unmodifiableList(snapshot.rooms.map {
                        MutedRoster.Room(it.id, it.parent, it.name)
                    }),
                    members = Collections.unmodifiableList(snapshot.members.map {
                        MutedRoster.Member(it.id, it.channel, it.name)
                    }),
                    local = snapshot.local,
                    channel = snapshot.channel,
                    muted = snapshot.muted,
                ),
            )
        }

        override fun requestStop() {
            if (!stopGate.tryLock()) return
            try {
                if (stopClosed) return
                val firstStop = stopCalls == 0
                sendStopLocked()
                // Closing the UI admission forwards Stop once. Retry a failed first call here.
                if (firstStop) sendStopLocked()
            } finally {
                stopGate.unlock()
            }
        }

        override fun awaitEnd(): CloseResult {
            if (!ending.compareAndSet(false, true)) return closeResult
            var result = CloseResult.UNVERIFIED_RELEASE
            try {
                result = when (bindingCall<End?> { handle.attempt.awaitEnd() }) {
                    End.STOPPED -> CloseResult.STOPPED
                    End.FAILED -> CloseResult.FAILED
                    null, End.UNVERIFIED_RELEASE -> CloseResult.UNVERIFIED_RELEASE
                }
            } catch (_: Exception) {
                // A missing End cannot confirm release.
            } finally {
                try {
                    // Neither native wait holds the gate. Retirement fences and drains stop before disposal.
                    stopGate.withLock {
                        stopClosed = true
                        if (result == CloseResult.UNVERIFIED_RELEASE) sendStopLocked()
                    }
                } finally {
                    try {
                        bindingCall(handle.destroy)
                        closeResult = result
                    } catch (_: Exception) {
                        // Disposal must also succeed before admission can reopen.
                    }
                }
            }
            return closeResult
        }

        private fun sendStopLocked() {
            // Share the final attempt between a later Stop and unverified retirement.
            if (stopCallSucceeded || stopCalls >= 3) return
            stopCalls++
            try {
                bindingCall { handle.attempt.requestStop() }
                stopCallSucceeded = true
            } catch (_: Exception) {
                // Keep the stop path nonthrowing. The worker still awaits End.
            }
        }
    }
}

private fun newRetainedInput(length: Int): RetainedAdmission.Input? {
    val input = newLocalInput(length) ?: return null
    return object : RetainedAdmission.Input {
        override fun appendByte(index: Int, value: Byte) = input.appendByte(index, value)
        override fun openRetained() = input.openRetained()?.let { RetainedAdmission.Handle(it, it::destroy) }
        override fun destroy() = input.destroy()
    }
}

private inline fun <T> bindingCall(call: () -> T): T = try {
    call()
} catch (_: LinkageError) {
    throw IllegalStateException("Retained binding unavailable")
}
