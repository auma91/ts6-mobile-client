package org.ts6mobile.app

import java.util.concurrent.CompletableFuture
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.newLocalInput

/**
 * One explicitly started lab attempt. Use a fresh epoch and one request ID. Use [current]
 * as the LabChannelChat projection source and [close] for its retirement callback. The
 * caller refreshes the UI from current() and explicitly polls the transcript after sending.
 *
 * The record supplier transfers an owned array. The proof exchange borrows the local proof
 * for the call and transfers an owned peer array. Both opaque proofs are exactly 32 bytes.
 * The ready callback reports Android ready
 * on entry and returns true only after Windows also reports ready. Both callbacks run off UI
 * and must return promptly when their cancellation predicate becomes true.
 *
 * ChannelChat calls sendChannel on its worker. The dedicated owner performs the native
 * waits. Close fences publication immediately and wakes a stop worker started before admission.
 * onRetired runs off UI after disposal. If worker startup fails before native open, start
 * reports FAILED on its caller. An unverified release forbids another attempt.
 */
internal class PairedNativeChat private constructor(
    private val epoch: LiveChatEpoch,
    private val requestId: LiveChatRequestId,
    private val recordForAttempt: () -> ByteArray?,
    private val exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
    private val awaitBothReady: (isCancelled: () -> Boolean) -> Boolean,
    private val onRetired: (CloseResult) -> Unit,
    private val open: (ByteArray, (Handle) -> Unit) -> Unit,
    private val newThread: (Runnable, String) -> Thread = ::Thread,
) : ChannelTextPort, AutoCloseable {
    constructor(
        epoch: LiveChatEpoch,
        requestId: LiveChatRequestId,
        recordForAttempt: () -> ByteArray?,
        exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
        awaitBothReady: (isCancelled: () -> Boolean) -> Boolean,
        onRetired: (CloseResult) -> Unit,
    ) : this(epoch, requestId, recordForAttempt, exchangePairProof, awaitBothReady, onRetired, { record, attach -> openPaired(record, attach) })

    internal class Handle(val attempt: AttemptInterface, val destroy: () -> Unit)

    private enum class Reply { Pending, Verified, Uncertain, Taken }
    private enum class NativeOutcome { Ended, Verified, Unexpected }

    private val lock = Any()
    private val sendGate = ReentrantLock()
    private val stopGate = ReentrantLock()
    private val startup = CompletableFuture<Boolean>()
    private val stopSignal = CompletableFuture<Unit>()
    private var started = false
    private var cancelled = false
    private var handle: Handle? = null
    private var projection = disconnected()
    private var accepted = false
    private var reply = Reply.Pending
    private var stopAttempted = false
    private var stopSucceeded = false
    private var stopClosed = false

    fun start() {
        synchronized(lock) {
            if (started) return
            started = true
        }
        // Commit startup only after both workers have launched.
        val launched = try {
            newThread(Runnable { waitForStop() }, "paired-chat-stop").start()
            newThread(Runnable { if (startup.join()) runOwner() }, "paired-chat-owner").start()
            true
        } catch (_: RuntimeException) {
            false
        } catch (_: OutOfMemoryError) {
            false
        }
        startup.complete(launched)
        if (!launched) {
            stopSignal.complete(Unit)
            bindingResult { onRetired(CloseResult.FAILED) }
        }
    }

    fun current(): LabChannelChat.Current = synchronized(lock) { projection }

    override fun sendChannel(text: String): Boolean {
        if (text != AndroidChallenge || !sendGate.tryLock()) return false
        try {
            val native = synchronized(lock) {
                val admission = projection.admission ?: return false
                if (admission.requestId == null) return false
                val active = handle ?: return false
                projection = projection.copy(admission = admission.copy(requestId = null))
                active.attempt
            }
            if (isCancelled()) return false
            val sent = bindingResult { native.requestChat(AndroidChallenge) }
                ?: throw IllegalStateException("Paired chat send outcome uncertain")
            synchronized(lock) { accepted = sent && !cancelled }
            return sent
        } finally {
            sendGate.unlock()
        }
    }

    override fun takeChannel(): String? = synchronized(lock) {
        if (!accepted) return null
        when (reply) {
            Reply.Pending, Reply.Taken -> null
            Reply.Verified -> {
                reply = Reply.Taken
                WindowsReply
            }
            Reply.Uncertain -> {
                reply = Reply.Taken
                throw IllegalStateException("Paired chat receive outcome uncertain")
            }
        }
    }

    override fun close() {
        synchronized(lock) {
            if (cancelled) return
            cancelled = true
            projection = disconnected()
            reply = Reply.Taken
        }
        stopSignal.complete(Unit)
    }

    private fun waitForStop() {
        stopSignal.join()
        val active = synchronized(lock) { if (cancelled) handle else null }
        if (active != null) requestNativeStop(active)
    }

    private fun isCancelled(): Boolean = synchronized(lock) { cancelled }

    private fun runOwner() {
        var result = CloseResult.STOPPED
        var awaitNaturalEnd = false
        try {
            if (isCancelled()) return
            result = CloseResult.UNVERIFIED_RELEASE
            recordForAttempt()?.let { record ->
                try {
                    if (!isCancelled()) open(record) { opened ->
                        synchronized(lock) { handle = opened }
                    }
                } finally {
                    record.fill(0)
                }
            }
            result = CloseResult.FAILED
            val active = synchronized(lock) { handle } ?: return
            val ready = prepare(active.attempt) ?: return
            if (isCancelled() || !awaitBothReady(::isCancelled)) return
            synchronized(lock) {
                if (cancelled) return
                projection = ready
            }
            awaitNaturalEnd = awaitOutcome(active.attempt)
        } catch (_: Exception) {
            // Retire any attached attempt even when a harness callback fails.
        } catch (_: LinkageError) {
            // Treat missing bindings as an uncertain open or let the attached attempt retire.
        } finally {
            try {
                val active = synchronized(lock) { handle }
                if (active != null) {
                    if (!awaitNaturalEnd) requestNativeStop(active)
                    result = retire(active)
                }
            } finally {
                stopSignal.complete(Unit)
            }
            bindingResult { onRetired(result) }
        }
    }

    private fun prepare(native: AttemptInterface): LabChannelChat.Current? {
        if (isCancelled() || !bindProof(native) || isCancelled()) return null
        val ready = native.awaitChatReady() ?: return null
        if (isCancelled()) return null
        return project(ready.snapshot, ready.peer)
    }

    private fun bindProof(native: AttemptInterface): Boolean {
        val local = native.awaitPairProof() ?: return false
        try {
            if (local.size != PairProofBytes || isCancelled()) return false
            val peer = exchangePairProof(local, ::isCancelled) ?: return false
            try {
                return peer.size == PairProofBytes && !isCancelled() && native.bindPairProof(peer)
            } finally {
                peer.fill(0)
            }
        } finally {
            local.fill(0)
        }
    }

    private fun project(snapshot: MutedSnapshot, peer: Long): LabChannelChat.Current? {
        val session = MutedRoster(
            rooms = snapshot.rooms.map { MutedRoster.Room(it.id, it.parent, it.name) },
            members = snapshot.members.map { MutedRoster.Member(it.id, it.channel, it.name) },
            local = snapshot.local,
            channel = snapshot.channel,
            muted = snapshot.muted,
        ).toLiveSessionState() ?: return null
        val room = session.channels.singleOrNull { it.id == snapshot.channel } ?: return null
        if (room.members.size != 2 || room.members.none { !it.self && it.id == peer }) return null
        val placement = LabChannelChat.Placement(
            LiveChatScope(epoch, LiveChatChannel(room.id)),
            LabChannelChat.MemberHandle(snapshot.local),
            LabChannelChat.MemberHandle(peer),
        )
        return LabChannelChat.Current(session, true, LabChannelChat.Admission(placement, requestId))
    }

    private fun awaitOutcome(native: AttemptInterface): Boolean {
        // Native can end or revoke the grant before Kotlin starts a send.
        val outcome = bindingResult {
            when (native.awaitVerifiedChat()) {
                null -> NativeOutcome.Ended
                WindowsReply -> NativeOutcome.Verified
                else -> NativeOutcome.Unexpected
            }
        }
        synchronized(lock) {
            val admission = projection.admission ?: return true // Stop already signalled.
            val sendClaimed = admission.requestId == null
            val verified = outcome == NativeOutcome.Verified
            if (!sendClaimed || !verified) projection = disconnected()
            // The send may still be in flight. takeChannel also requires local acceptance.
            if (sendClaimed) reply = if (verified) Reply.Verified else Reply.Uncertain
            // An ended outcome needs only the native join. Invalid outcomes need Stop.
            return outcome == NativeOutcome.Ended || (sendClaimed && verified)
        }
    }

    private fun requestNativeStop(active: Handle) = stopGate.withLock {
        if (!stopClosed && !stopAttempted) sendStopLocked(active)
    }

    private fun sendStopLocked(active: Handle) {
        stopAttempted = true
        stopSucceeded = bindingResult { active.attempt.requestStop() } != null
    }

    private fun retire(active: Handle): CloseResult {
        // A cancelled send may still be in flight. Stop uses a separate gate to wake it.
        val end = sendGate.withLock {
            bindingResult { active.attempt.awaitEnd() }
        }
        synchronized(lock) {
            handle = null
            projection = disconnected()
            if (accepted && reply != Reply.Taken) reply = Reply.Uncertain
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
        val destroyed = bindingResult(active.destroy) != null
        return if (destroyed) result else CloseResult.UNVERIFIED_RELEASE
    }

    companion object {
        private const val PairProofBytes = 32
        private const val AndroidChallenge = "TS6 native Android check"
        private const val WindowsReply = "TS6 native Windows reply"

        private fun disconnected() = LabChannelChat.Current(
            LiveSessionState(LinkPhase.Disconnected), false, null,
        )

        private fun openPaired(record: ByteArray, attach: (Handle) -> Unit) {
            val input = newLocalInput(record.size) ?: return
            try {
                for (index in record.indices) {
                    if (!input.appendByte(index, record[index])) return
                }
                input.openPairedChat()?.let { attach(Handle(it, it::destroy)) }
            } finally {
                record.fill(0)
                input.destroy()
            }
        }

        fun forTest(
            epoch: LiveChatEpoch,
            requestId: LiveChatRequestId,
            recordForAttempt: () -> ByteArray?,
            exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
            awaitBothReady: (isCancelled: () -> Boolean) -> Boolean,
            onRetired: (CloseResult) -> Unit,
            open: (ByteArray, (Handle) -> Unit) -> Unit,
            newThread: (Runnable, String) -> Thread = ::Thread,
        ) = PairedNativeChat(epoch, requestId, recordForAttempt, exchangePairProof, awaitBothReady, onRetired, open, newThread)
    }
}

private inline fun <T> bindingResult(call: () -> T): T? = try {
    call()
} catch (_: Exception) {
    null
} catch (_: LinkageError) {
    null
}
