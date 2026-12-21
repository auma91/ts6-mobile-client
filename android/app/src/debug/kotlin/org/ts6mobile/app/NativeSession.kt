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
    private var deliveredPlacement: LocalPlacement? = null

    /** Capture the attempt for a Cancel or Stop action that can outlive the current render. */
    fun disconnectAction(): (() -> Unit)? = when (state.phase) {
        LinkPhase.Connecting, LinkPhase.Connected -> current?.disconnectAction
        else -> null
    }

    /** Identity of the last delivered placement, used to reconcile selection on the UI thread. */
    fun deliveredSelectionFence(): Any? = deliveredPlacement

    /** Activation requires a continuous placement and no undelivered roster evidence. */
    fun selectionFence(): Any? = deliveredPlacement?.takeIf { current?.hasSelectionFence(it) == true }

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
        deliveredPlacement = null
        state = LiveSessionState(LinkPhase.Disconnected)
        attempt?.retire()?.close {}
    }

    private fun fail(attempt: Attempt) {
        finish(attempt, LinkPhase.Failed)
    }

    private fun publish(next: LiveSessionState, placement: LocalPlacement? = null) {
        deliveredPlacement = placement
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
        private var latestPlacement: LocalPlacement? = null
        private var validatingRosters = 0
        private var pendingInitial: Roster? = null
        private var pendingUpdate: Roster? = null
        private var deliveryScheduled = false
        var admission: NativeSessionPort.Admission? = null
        val disconnectAction: () -> Unit = { if (current === this) disconnect() }

        fun hasSelectionFence(placement: LocalPlacement): Boolean = synchronized(lock) {
            latestPlacement === placement && validatingRosters == 0 &&
                pendingInitial == null && pendingUpdate == null
        }

        fun retire(): NativeSessionPort.Owner? {
            val previous = synchronized(lock) {
                val previous = ownership
                ownership = Ownership.Retired
                latestPlacement = null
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
            synchronized(lock) {
                if (ended || ownership === Ownership.Retired) return
                validatingRosters++
            }
            // Validate every snapshot before coalescing so a later update cannot hide a failure.
            val next = try {
                snapshot?.validatedCopy()
            } catch (_: Exception) {
                null
            }
            val schedule = synchronized(lock) {
                validatingRosters--
                if (ended || ownership === Ownership.Retired) return
                if (next == null || ownership === Ownership.Pending) {
                    ended = true
                    latestPlacement = null
                    pendingInitial = null
                    pendingUpdate = null
                } else {
                    val previous = latestPlacement
                    val skippedRoster = (if (initial) pendingInitial else pendingUpdate) != null
                    // A skipped roster could revoke eligibility without changing local placement.
                    val roster = if (!skippedRoster && previous != null && previous.matches(next.placement)) {
                        next.copy(placement = previous)
                    } else next
                    latestPlacement = roster.placement
                    if (initial) pendingInitial = roster else pendingUpdate = roster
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
                    publish(next.state, next.placement)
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

private class LocalPlacement(val channel: Long, val member: Long) {
    fun matches(other: LocalPlacement): Boolean = channel == other.channel && member == other.member
}

private data class Roster(val state: LiveSessionState, val placement: LocalPlacement)

private fun LiveSessionState.validatedCopy(): Roster? {
    if (phase != LinkPhase.Connected || !muted) return null

    val channelIds = HashSet<Long>()
    val memberIds = HashSet<Long>()
    var placement: LocalPlacement? = null
    val copiedChannels = channels.map { channel ->
        val parent = channel.parent
        if (channel.id <= 0 || (parent != null && parent !in channelIds) ||
            !channelIds.add(channel.id)
        ) return null

        val members = channel.members.map { member ->
            if (member.id <= 0 || !memberIds.add(member.id)) return null
            if (member.self) {
                if (placement != null) return null
                placement = LocalPlacement(channel.id, member.id)
            }
            member
        }
        channel.copy(members = Collections.unmodifiableList(members))
    }
    val local = placement ?: return null
    return Roster(copy(channels = Collections.unmodifiableList(copiedChannels)), local)
}
