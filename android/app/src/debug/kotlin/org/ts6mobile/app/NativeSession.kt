package org.ts6mobile.app

import java.util.Collections
import java.util.concurrent.Executor
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveSessionState

/** The binding schedules one background Rust owner per call, with transmission gated off. */
internal interface NativeSessionPort {
    /** Serialize new admission behind any cancelled worker. Return immediately. No automatic retry. */
    fun connectMuted(events: Events): Admission

    /** Close can verify retirement even before ownership reaches the UI. */
    interface Admission : Owner {
        /** Abort pending Rust admission directly. Idempotent, nonblocking and nonthrowing. */
        fun cancel()
    }

    fun interface Owner {
        /** Request stop and report retirement. Idempotent, nonblocking and nonthrowing. */
        fun close(onClosed: (CloseResult) -> Unit)
    }

    enum class CloseResult {
        STOPPED,
        FAILED, // The attempt failed and both Rust and SDK work retired.
        UNVERIFIED_RELEASE,
    }

    /** Deliver ordered callbacks with immutable snapshots. Drop the sink when the attempt ends. */
    interface Events {
        /** Transfer the owner once with the initial connected snapshot. */
        fun connected(owner: Owner, snapshot: LiveSessionState)
        fun snapshot(snapshot: LiveSessionState)
        fun failed()
    }
}

/**
 * Construct and use on the UI thread. [ui] must enqueue callbacks in order onto that thread,
 * including when invoked from it, and remain available for close acknowledgements.
 */
internal class NativeSession(
    private val port: NativeSessionPort,
    private val ui: Executor,
    private val onState: (LiveSessionState) -> Unit,
) : AutoCloseable {
    var state = LiveSessionState(LinkPhase.Disconnected)
        private set
    private var current: Attempt? = null
    private var closed = false

    fun connect() {
        if (closed || current != null) return
        val attempt = Attempt()
        current = attempt
        publish(LiveSessionState(LinkPhase.Connecting))
        if (current !== attempt) return

        try {
            attempt.admission = port.connectMuted(attempt)
        } catch (_: Exception) {
            fail(attempt)
        }
    }

    fun disconnect() {
        val attempt = current ?: return
        if (state.phase == LinkPhase.Disconnecting) return

        finish(attempt, LinkPhase.Disconnected)
    }

    private fun finish(attempt: Attempt, outcome: LinkPhase) {
        val owner = attempt.retire()
        if (owner == null) {
            current = null
            publish(LiveSessionState(outcome))
            return
        }

        owner.close { result ->
            val phase = if (result == NativeSessionPort.CloseResult.STOPPED) outcome else LinkPhase.Failed
            ui.execute {
                if (current === attempt) {
                    current = null
                    publish(LiveSessionState(phase))
                }
            }
        }
        publish(LiveSessionState(LinkPhase.Disconnecting))
    }

    override fun close() {
        if (closed) return
        closed = true
        val attempt = current
        current = null
        state = LiveSessionState(LinkPhase.Disconnected)
        attempt?.retire()?.close {}
    }

    private fun fail(attempt: Attempt) {
        finish(attempt, LinkPhase.Failed)
    }

    private fun publish(next: LiveSessionState) {
        state = next
        onState(next)
    }

    private sealed interface Ownership {
        data object Pending : Ownership
        class Admitted(val owner: NativeSessionPort.Owner) : Ownership
        data object Retired : Ownership
    }

    private inner class Attempt : NativeSessionPort.Events {
        private val lock = Any()
        private var ownership: Ownership = Ownership.Pending
        private var ended = false
        private var pendingInitial: LiveSessionState? = null
        private var pendingUpdate: LiveSessionState? = null
        private var deliveryScheduled = false
        var admission: NativeSessionPort.Admission? = null

        fun retire(): NativeSessionPort.Owner? {
            val previous = synchronized(lock) {
                val previous = ownership
                ownership = Ownership.Retired
                pendingInitial = null
                pendingUpdate = null
                previous
            }
            val pending = admission
            admission = null
            val owner = (previous as? Ownership.Admitted)?.owner ?: return pending
            pending?.cancel()
            return owner
        }

        override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) {
            val previous = synchronized(lock) {
                val previous = ownership
                if (previous === Ownership.Pending) ownership = Ownership.Admitted(owner)
                previous
            }
            if (previous === Ownership.Pending) {
                enqueue(snapshot, initial = true)
            } else if ((previous as? Ownership.Admitted)?.owner !== owner) {
                owner.close {}
            }
        }

        override fun snapshot(snapshot: LiveSessionState) = enqueue(snapshot)

        override fun failed() = enqueue(null)

        private fun enqueue(snapshot: LiveSessionState?, initial: Boolean = false) {
            if (synchronized(lock) { ended || ownership === Ownership.Retired }) return
            // Validate every snapshot before coalescing so a later update cannot hide a failure.
            val next = try {
                snapshot?.validatedCopy()
            } catch (_: Exception) {
                null
            }
            val schedule = synchronized(lock) {
                if (ended || ownership === Ownership.Retired) return
                when {
                    next == null || ownership === Ownership.Pending -> {
                        ended = true
                        pendingInitial = null
                        pendingUpdate = null
                    }
                    initial -> pendingInitial = next
                    else -> pendingUpdate = next
                }
                claimDelivery()
            }
            if (schedule) ui.execute(::deliver)
        }

        // Call with lock held. The claim covers both queued and running delivery.
        private fun claimDelivery(): Boolean {
            if (deliveryScheduled || ownership === Ownership.Retired) return false
            if (!ended && pendingInitial == null && pendingUpdate == null) return false
            deliveryScheduled = true
            return true
        }

        private fun deliver() {
            try {
                if (current !== this || state.phase == LinkPhase.Disconnecting) return
                val (next, expected) = synchronized(lock) {
                    val initial = pendingInitial
                    if (initial != null) {
                        pendingInitial = null
                        initial to LinkPhase.Connecting
                    } else {
                        val update = pendingUpdate
                        pendingUpdate = null
                        update to LinkPhase.Connected
                    }
                }
                if (next == null || state.phase != expected || synchronized(lock) { ended }) {
                    fail(this)
                } else {
                    admission = null
                    publish(next)
                }
            } finally {
                // Yield to other UI work after one delivery, then recheck for concurrent arrivals.
                val schedule = synchronized(lock) {
                    deliveryScheduled = false
                    claimDelivery()
                }
                if (schedule) ui.execute(::deliver)
            }
        }
    }
}

private fun LiveSessionState.validatedCopy(): LiveSessionState? {
    if (phase != LinkPhase.Connected || !muted) return null

    val channelIds = HashSet<Long>()
    val memberIds = HashSet<Long>()
    var seenSelf = false
    val copiedChannels = channels.map { channel ->
        val parent = channel.parent
        if (channel.id <= 0 || (parent != null && parent !in channelIds) ||
            !channelIds.add(channel.id)
        ) return null

        val members = channel.members.map { member ->
            if (member.id <= 0 || !memberIds.add(member.id) || (member.self && seenSelf)) return null
            seenSelf = seenSelf || member.self
            member
        }
        channel.copy(members = Collections.unmodifiableList(members))
    }
    if (!seenSelf) return null
    return copy(channels = Collections.unmodifiableList(copiedChannels))
}
