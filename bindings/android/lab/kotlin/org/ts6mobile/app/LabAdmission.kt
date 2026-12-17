package org.ts6mobile.app

import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.newLocalInput

/** Use with one retained SerializedAdmission. The supplier transfers a fresh, owned array per open. */
internal class LabAdmission private constructor(
    private val recordForAttempt: () -> ByteArray?,
    private val open: (ByteArray) -> Handle?,
) : SerializedAdmission.Factory {
    constructor(recordForAttempt: () -> ByteArray?) : this(
        recordForAttempt,
        { record -> openNativeMuted(record) },
    )

    override fun openMuted(): SerializedAdmission.Attempt? {
        val record = recordForAttempt() ?: return null
        val handle = try {
            bindingCall { open(record) }
        } finally {
            record.fill(0)
        }
        return handle?.let(::LabAttempt)
    }

    internal class Handle(val attempt: AttemptInterface, val destroy: () -> Unit)

    companion object {
        private fun openNativeMuted(record: ByteArray): Handle? {
            val input = newLocalInput(record.size) ?: return null
            var handle: Handle? = null
            try {
                for (index in record.indices) {
                    if (!input.appendByte(index, record[index])) return null
                }
                handle = input.openMuted()?.let { Handle(it, it::destroy) }
                return handle
            } finally {
                try {
                    input.destroy()
                } catch (failure: Throwable) {
                    // The factory still owns any opened attempt. Wipe before waiting for it.
                    record.fill(0)
                    handle?.let {
                        val attempt = LabAttempt(it)
                        try {
                            attempt.requestStop()
                        } finally {
                            attempt.awaitEnd()
                        }
                    }
                    throw failure
                }
            }
        }

        fun forTest(
            recordForAttempt: () -> ByteArray?,
            open: (ByteArray) -> Handle?,
        ): LabAdmission = LabAdmission(recordForAttempt, open)
    }

    private class LabAttempt(private val handle: Handle) : SerializedAdmission.Attempt {
        private val stopGate = ReentrantLock()
        private var stopClosed = false
        private var stopCallSucceeded = false

        override fun awaitReady(): LiveSessionState? =
            bindingCall { handle.attempt.awaitReady() }?.toLiveState()

        override fun awaitEnd(): CloseResult {
            var result = CloseResult.UNVERIFIED_RELEASE
            try {
                val end: End? = bindingCall { handle.attempt.awaitEnd() }
                result = when (end) {
                    End.STOPPED -> CloseResult.STOPPED
                    End.FAILED -> CloseResult.FAILED
                    null, End.UNVERIFIED_RELEASE -> CloseResult.UNVERIFIED_RELEASE
                }
                return result
            } finally {
                try {
                    // Wait on the worker for any in-flight stop, then fence new stops.
                    stopGate.withLock {
                        stopClosed = true
                        if (result == CloseResult.UNVERIFIED_RELEASE && !stopCallSucceeded) {
                            sendStopLocked()
                        }
                    }
                } finally {
                    bindingCall(handle.destroy)
                }
            }
        }

        override fun requestStop() {
            // Only a stop or retirement holds this gate. Neither native wait holds it.
            if (!stopGate.tryLock()) return
            try {
                if (stopClosed) return
                stopClosed = true
                sendStopLocked()
            } finally {
                stopGate.unlock()
            }
        }

        private fun sendStopLocked() {
            try {
                bindingCall { handle.attempt.requestStop() }
                stopCallSucceeded = true
            } catch (_: Exception) {
                // SerializedAdmission still requires the typed end and successful disposal.
            }
        }
    }
}

private fun MutedSnapshot.toLiveState(): LiveSessionState? = MutedRoster(
    rooms = rooms.map { MutedRoster.Room(it.id, it.parent, it.name) },
    members = members.map { MutedRoster.Member(it.id, it.channel, it.name) },
    local = local,
    channel = channel,
    muted = muted,
).toLiveSessionState()

// A binding load failure must follow SerializedAdmission's exception path.
private inline fun <T> bindingCall(call: () -> T): T = try {
    call()
} catch (_: LinkageError) {
    throw IllegalStateException("Lab binding unavailable")
}
