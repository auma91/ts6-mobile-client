package org.ts6mobile.app

import java.util.concurrent.atomic.AtomicBoolean
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSession

/**
 * Chat side of one opt-in retained interactive admission. Adapt calls from the same wrapper
 * that supplies the retained attempt to its roster reader. Retained admission owns Stop and End.
 *
 * Call setup, take and send on the serial foreign worker supplied to InteractiveChannelChat.
 * Evidence lookup, revision lookup and chat revocation must be nonblocking on any thread.
 */
internal class RetainedChatOwner(
    override val session: LiveChatSession,
    override val scope: LiveChatScope,
    private val calls: NativeCalls,
    private val retainedEvidence: () -> Evidence?,
) : InteractiveChannelChat.VerifiedInteractiveSender {
    interface NativeCalls {
        /** Transfers ownership of the returned proof bytes. */
        fun awaitPairProof(): ByteArray?
        /** Borrows the proof for this call. */
        fun bindPairProof(peer: ByteArray): Boolean
        fun awaitChatReady(): Boolean
        fun currentChatRevision(): ULong?

        /** Native work is gated on the bound chat route when it submits or dequeues. */
        fun sendChannel(text: String): SendResult
        fun takeChannel(): TakeResult

        /** Independently revokes the native chat gate, including during blocked calls. */
        fun revokeChat()
    }

    enum class SendResult { Accepted, Denied, Uncertain, Unavailable }

    sealed interface TakeResult {
        data class Message(val text: String) : TakeResult
        object Empty : TakeResult
        object Unavailable : TakeResult
    }

    /**
     * One stable retained snapshot from its issuing connection. The peer handle must identify the
     * verified proof counterpart.
     * Send access must describe the effective permission for this scope's channel.
     */
    data class Evidence(
        val session: LiveChatSession,
        val scope: LiveChatScope,
        val revision: ULong,
        val roster: MutedRoster,
        val actualSettledChannel: LiveChatChannel?,
        val verifiedPeerId: Long?,
        val sendAccess: TextAccess = TextAccess.Unknown,
    )

    private data class RoomPair(
        val room: MutedRoster.Room,
        val self: MutedRoster.Member,
        val peer: MutedRoster.Member,
    )

    private data class Grant(val revision: ULong, val pair: RoomPair)

    private val setupStarted = AtomicBoolean()
    private val revoked = AtomicBoolean()
    @Volatile
    private var grant: Grant? = null

    override val channelName: String get() = grant?.pair?.room?.name.orEmpty()
    override val localName: String get() = grant?.pair?.self?.name.orEmpty()
    override val remoteName: String get() = grant?.pair?.peer?.name.orEmpty()

    /**
     * Attempt setup once. The private relay borrows the local proof for the callback and
     * transfers ownership of its returned peer proof. Both buffers are cleared after binding.
     */
    fun setup(relay: (ByteArray) -> ByteArray?): Boolean {
        if (!setupStarted.compareAndSet(false, true) || revoked.get()) return false
        var granted = false
        try {
            if (!bindProof(relay) || revoked.get() || !calls.awaitChatReady() || revoked.get()) return false
            val evidence = retainedEvidence() ?: return false
            val pair = matchingPair(evidence) ?: return false
            if (calls.currentChatRevision() != evidence.revision || revoked.get()) return false
            grant = Grant(evidence.revision, pair)
            granted = !revoked.get()
            return granted
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            return false
        } finally {
            if (!granted) revokeChat()
        }
    }

    private fun bindProof(relay: (ByteArray) -> ByteArray?): Boolean {
        val local = calls.awaitPairProof() ?: return false
        try {
            if (local.size != ProofBytes || revoked.get()) return false
            val peer = relay(local) ?: return false
            try {
                return peer.size == ProofBytes && !revoked.get() && calls.bindPairProof(peer)
            } finally {
                peer.fill(0)
            }
        } finally {
            local.fill(0)
        }
    }

    fun revokeChat() {
        if (revoked.compareAndSet(false, true)) calls.revokeChat()
    }

    override fun textDestination(scope: LiveChatScope, target: LiveChatChannel): TextDestination? {
        if (scope != this.scope || target != scope.channel || revoked.get()) return null
        val active = grant ?: return null
        val evidence = retainedEvidence()
        val pair = evidence?.let(::matchingPair)
        if (evidence == null || evidence.revision != active.revision || pair == null ||
            pair.self.id != active.pair.self.id || pair.peer.id != active.pair.peer.id ||
            calls.currentChatRevision() != active.revision
        ) {
            revokeChat()
            return null
        }
        if (revoked.get()) return null
        return TextDestination(target, target, TextAccess.Allowed, evidence.sendAccess)
    }

    override fun takeChannel(scope: LiveChatScope, target: LiveChatChannel): String? {
        checkNotNull(textDestination(scope, target))
        val message = when (val result = calls.takeChannel()) {
            is TakeResult.Message -> result.text
            TakeResult.Empty -> null
            TakeResult.Unavailable -> unavailable()
        }
        checkNotNull(textDestination(scope, target))
        return message
    }

    override fun sendChannel(scope: LiveChatScope, target: LiveChatChannel, text: String): Boolean {
        if (checkNotNull(textDestination(scope, target)).sendAccess != TextAccess.Allowed) return false
        val accepted = when (calls.sendChannel(text)) {
            SendResult.Accepted -> true
            SendResult.Denied -> false
            SendResult.Uncertain -> {
                val destination = try {
                    textDestination(scope, target)
                } catch (failure: Exception) {
                    if (failure is InterruptedException) Thread.currentThread().interrupt()
                    null
                }
                if (destination == null) {
                    try {
                        revokeChat()
                    } catch (failure: Exception) {
                        // Revocation closes the local gate before native cleanup.
                        if (failure is InterruptedException) Thread.currentThread().interrupt()
                    }
                    throw InteractiveChannelChat.RevokedSendUncertain()
                }
                error("Retained chat send outcome uncertain")
            }
            SendResult.Unavailable -> unavailable()
        }
        checkNotNull(textDestination(scope, target))
        return accepted
    }

    private fun unavailable(): Nothing {
        revokeChat()
        error("Retained chat unavailable")
    }

    private fun matchingPair(evidence: Evidence): RoomPair? {
        val roster = evidence.roster
        val channel = scope.channel.value
        val peerId = evidence.verifiedPeerId ?: return null
        if (evidence.session !== session || evidence.scope != scope || evidence.actualSettledChannel != scope.channel ||
            roster.channel != channel || roster.local <= 0 || peerId <= 0 || peerId == roster.local
        ) return null

        val room = roster.rooms.singleOrNull { it.id == channel } ?: return null
        val self = roster.members.singleOrNull { it.id == roster.local } ?: return null
        val peer = roster.members.singleOrNull { it.id == peerId } ?: return null
        if (self.channel != channel || peer.channel != channel ||
            roster.members.count { it.channel == channel } != 2
        ) return null

        return RoomPair(room, self, peer)
    }

    private companion object {
        const val ProofBytes = 32
    }
}
