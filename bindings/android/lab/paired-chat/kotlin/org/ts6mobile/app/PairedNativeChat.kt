package org.ts6mobile.app

import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveSessionState
import uniffi.windows_compat.AttemptInterface

/**
 * One explicitly started lab attempt. Use a fresh epoch and one request ID. Use [current]
 * as the LabChannelChat projection source and [close] for its retirement callback. The
 * caller refreshes the UI from current() and explicitly polls the transcript after sending.
 *
 * The record supplier transfers an owned array. The proof exchange borrows the local proof
 * for the call and transfers an owned peer array. Both opaque proofs are exactly 32 bytes.
 * The ready callback reports Android ready on entry and returns true only after Windows also
 * reports ready. Both callbacks run off UI and must return promptly when cancelled.
 *
 * ChannelChat calls sendChannel on its worker. The dedicated owner performs the native
 * waits. Close fences publication immediately and wakes a stop worker started before admission.
 * onRetired runs off UI after disposal. If worker startup fails before native open, start
 * reports FAILED on its caller. An unverified release forbids another attempt.
 */
internal class PairedNativeChat private constructor(
    private val epoch: LiveChatEpoch,
    private val requestId: LiveChatRequestId,
    recordForAttempt: () -> ByteArray?,
    private val exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
    private val awaitBothReady: (isCancelled: () -> Boolean) -> Boolean,
    onRetired: (CloseResult) -> Unit,
    open: (ByteArray, (AttemptInterface, () -> Unit) -> Unit) -> Unit,
    newThread: (Runnable, String) -> Thread = ::Thread,
) : ChannelTextPort, AutoCloseable {
    constructor(
        epoch: LiveChatEpoch,
        requestId: LiveChatRequestId,
        recordForAttempt: () -> ByteArray?,
        exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
        awaitBothReady: (isCancelled: () -> Boolean) -> Boolean,
        onRetired: (CloseResult) -> Unit,
    ) : this(epoch, requestId, recordForAttempt, exchangePairProof, awaitBothReady, onRetired, ::openPairedNativeChat)

    internal class Handle(val attempt: AttemptInterface, val destroy: () -> Unit)

    private enum class Reply { Pending, Verified, Uncertain, Taken }
    private enum class NativeOutcome { Ended, Verified, Unexpected }

    private val lock = Any()
    private val lifetime = PairedChatLifetime(lock, recordForAttempt, open, onRetired, newThread)
    private var projection = disconnected()
    private var accepted = false
    private var reply = Reply.Pending

    fun start() = lifetime.start(::runAttempt, ::withdrawAfterEnd)

    fun current(): LabChannelChat.Current = synchronized(lock) { projection }

    override fun sendChannel(text: String): Boolean {
        if (text != AndroidChallenge) return false
        return lifetime.send(
            claim = claim@{
                val admission = projection.admission ?: return@claim false
                if (admission.requestId == null) return@claim false
                projection = projection.copy(admission = admission.copy(requestId = null))
                true
            },
            request = { native ->
                val sent = pairedChatBindingResult { native.requestChat(AndroidChallenge) }
                    ?: throw IllegalStateException("Paired chat send outcome uncertain")
                synchronized(lock) { accepted = sent && !lifetime.isCancelled() }
                sent
            },
        )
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

    override fun close() = lifetime.close {
        projection = disconnected()
        reply = Reply.Taken
    }

    private fun runAttempt(native: AttemptInterface): Boolean {
        val ready = preparePairedChat(native, epoch, requestId, exchangePairProof, lifetime::isCancelled)
            ?: return false
        if (lifetime.isCancelled() || !awaitBothReady(lifetime::isCancelled)) return false
        // The native receiver or permission can retire during the host wait.
        if (lifetime.isCancelled() || !native.chatGrantIsCurrent()) return false
        synchronized(lock) {
            if (lifetime.isCancelled()) return false
            projection = ready
        }
        return awaitOutcome(native)
    }

    private fun awaitOutcome(native: AttemptInterface): Boolean {
        // Native can end or revoke the grant before Kotlin starts a send.
        val outcome = pairedChatBindingResult {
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

    private fun withdrawAfterEnd() {
        projection = disconnected()
        if (accepted && reply != Reply.Taken) reply = Reply.Uncertain
    }

    companion object {
        private const val AndroidChallenge = "TS6 native Android check"
        private const val WindowsReply = "TS6 native Windows reply"

        private fun disconnected() = LabChannelChat.Current(
            LiveSessionState(LinkPhase.Disconnected), false, null,
        )

        fun forTest(
            epoch: LiveChatEpoch,
            requestId: LiveChatRequestId,
            recordForAttempt: () -> ByteArray?,
            exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
            awaitBothReady: (isCancelled: () -> Boolean) -> Boolean,
            onRetired: (CloseResult) -> Unit,
            open: (ByteArray, (Handle) -> Unit) -> Unit,
            newThread: (Runnable, String) -> Thread = ::Thread,
        ) = PairedNativeChat(
            epoch, requestId, recordForAttempt, exchangePairProof, awaitBothReady, onRetired,
            { record, attach -> open(record) { attach(it.attempt, it.destroy) } },
            newThread,
        )
    }
}
