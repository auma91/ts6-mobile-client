package org.ts6mobile.app

import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.openLocalMuted

/** Use with one retained SerializedAdmission. The supplier transfers a fresh, owned array per open. */
internal class LabAdmission private constructor(
    private val recordForAttempt: () -> ByteArray?,
    private val open: (ByteArray) -> Handle?,
) : SerializedAdmission.Factory {
    constructor(recordForAttempt: () -> ByteArray?) : this(
        recordForAttempt,
        { record -> openLocalMuted(record)?.let { Handle(it, it::destroy) } },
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
        fun forTest(
            recordForAttempt: () -> ByteArray?,
            open: (ByteArray) -> Handle?,
        ): LabAdmission = LabAdmission(recordForAttempt, open)
    }

    private class LabAttempt(private val handle: Handle) : SerializedAdmission.Attempt {
        private val stopGate = ReentrantLock()
        private var stopClosed = false

        override fun awaitReady(): LiveSessionState? =
            bindingCall { handle.attempt.awaitReady() }?.toLiveState()

        override fun awaitEnd(): CloseResult {
            val end = try {
                bindingCall { handle.attempt.awaitEnd() }
            } finally {
                // Wait on the worker for any stop already in flight, then fence new stops.
                stopGate.withLock { stopClosed = true }
                bindingCall(handle.destroy)
            }
            return when (end) {
                End.STOPPED -> CloseResult.STOPPED
                End.FAILED -> CloseResult.FAILED
                End.UNVERIFIED_RELEASE -> CloseResult.UNVERIFIED_RELEASE
            }
        }

        override fun requestStop() {
            // Only a stop or retirement holds this gate. Neither native wait holds it.
            if (!stopGate.tryLock()) return
            try {
                if (stopClosed) return
                stopClosed = true
                bindingCall { handle.attempt.requestStop() }
            } catch (_: Exception) {
                // SerializedAdmission still requires the typed end and successful disposal.
            } finally {
                stopGate.unlock()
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
