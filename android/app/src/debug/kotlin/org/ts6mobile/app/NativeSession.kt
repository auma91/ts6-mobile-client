package org.ts6mobile.app

import java.util.Collections
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicBoolean
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveSessionState

/** The binding schedules one background Rust owner per call, with transmission gated off. */
internal interface NativeSessionPort {
    /** Serialize new admission behind any cancelled worker. Return immediately. No automatic retry. */
    fun connectMuted(events: Events): Admission

    /** Close can verify retirement even before ownership reaches the UI. */
    interface Admission : Owner {
        /** Abort pending Rust admission directly. Thread-safe, idempotent, nonblocking and nonthrowing. */
        fun cancel()
    }

    fun interface Owner {
        /** Request stop and report retirement. Thread-safe, idempotent, nonblocking and nonthrowing. */
        fun close(onClosed: (CloseResult) -> Unit)
    }

    enum class CloseResult {
        STOPPED,
        FAILED, // The attempt failed and both Rust and SDK work retired.
        UNVERIFIED_RELEASE,
    }

    /** Deliver ordered callbacks with immutable snapshots. Drop the sink when the attempt ends. */
    interface Events {
        val rosterDeliveryGate: RosterDeliveryGate? get() = null

        /** Transfer the owner once with the initial connected snapshot. */
        fun connected(owner: Owner, snapshot: LiveSessionState)
        fun snapshot(snapshot: LiveSessionState)
        fun failed()
    }
}

/** Serializes external roster invalidation with the session's local publication. */
internal class RosterDeliveryGate {
    // Read only while holding this monitor. No callbacks run under it.
    var invalidated = false
        private set

    fun invalidate() = synchronized(this) { invalidated = true }
}

/**
 * Construct and use on the UI thread. [ui] must enqueue callbacks in order onto that thread,
 * including when invoked from it, or signal rejection with [RejectedExecutionException].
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
            attempt.attachAdmission(port.connectMuted(attempt))
        } catch (_: Exception) {
            fail(attempt)
        }
    }

    fun disconnect() {
        val attempt = current ?: return
        if (attempt.closeOutcome == null) finish(attempt, LinkPhase.Disconnected)
        else reconcileCompletedClose(attempt)
    }

    /** Reconcile retirement from a UI lifecycle event, even when delivery was rejected. */
    fun reconcileClose() {
        val attempt = current ?: return
        if (reconcileCompletedClose(attempt) || !attempt.hasRejectedDelivery()) return
        if (attempt.closeOutcome == null) fail(attempt)
        if (current === attempt && state.phase != LinkPhase.Disconnecting) {
            publish(LiveSessionState(LinkPhase.Disconnecting))
        }
    }

    private fun reconcileCompletedClose(attempt: Attempt): Boolean {
        val outcome = attempt.closeOutcome ?: return false
        val result = attempt.retirement.getNow(null) ?: return false
        finishOnUi(attempt, outcome, result)
        return true
    }

    private fun finish(attempt: Attempt, outcome: LinkPhase) {
        if (attempt.closeOutcome != null) return
        attempt.closeOutcome = outcome
        if (!attempt.retire()) {
            finishOnUi(attempt, outcome, CloseResult.STOPPED)
            return
        }

        val rejected = attempt.hasRejectedDelivery()
        if (rejected && reconcileCompletedClose(attempt)) return
        attempt.retirement.thenAccept { closed ->
            postUi({ finishOnUi(attempt, outcome, closed) })
        }
        // After rejection, keep Stop available until the host reconciles through its lifecycle.
        if (!rejected) publish(LiveSessionState(LinkPhase.Disconnecting))
    }

    private fun finishOnUi(attempt: Attempt, outcome: LinkPhase, result: CloseResult) {
        if (current !== attempt) return
        current = null
        val phase = if (result == CloseResult.STOPPED) outcome else LinkPhase.Failed
        publish(LiveSessionState(phase))
    }

    private fun postUi(task: () -> Unit, onRejected: () -> Unit = {}) {
        val claimed = AtomicBoolean()
        try {
            ui.execute { if (claimed.compareAndSet(false, true)) task() }
        } catch (_: RejectedExecutionException) {
            if (claimed.compareAndSet(false, true)) onRejected()
        }
    }

    override fun close() {
        if (closed) return
        closed = true
        val attempt = current
        current = null
        deliveredPlacement = null
        state = LiveSessionState(LinkPhase.Disconnected)
        attempt?.retire()
    }

    private fun fail(attempt: Attempt) {
        finish(attempt, LinkPhase.Failed)
    }

    private fun publish(next: LiveSessionState) {
        deliveredPlacement = null
        state = next
        onState(next)
    }

    private sealed class Ownership(val owner: NativeSessionPort.Owner?) {
        data object Pending : Ownership(null)
        class Admitted(owner: NativeSessionPort.Owner) : Ownership(owner)
        class Retired(owner: NativeSessionPort.Owner?) : Ownership(owner)
    }

    private inner class Attempt : NativeSessionPort.Events {
        override val rosterDeliveryGate = RosterDeliveryGate()
        private val lock = rosterDeliveryGate
        private var ownership: Ownership = Ownership.Pending
        private var ended = false
        private var latestPlacement: LocalPlacement? = null
        private var validatingRosters = 0
        private var pendingInitial: Roster? = null
        private var pendingUpdate: Roster? = null
        private var deliveryScheduled = false
        private var deliveryRejected = false
        private var admissionAttached = false
        private var admission: NativeSessionPort.Admission? = null
        val retirement = CompletableFuture<CloseResult>()
        var closeOutcome: LinkPhase? = null // UI thread only.
        val disconnectAction: () -> Unit = { if (current === this) disconnect() }

        fun hasSelectionFence(placement: LocalPlacement): Boolean = synchronized(lock) {
            !rosterDeliveryGate.invalidated && latestPlacement === placement && validatingRosters == 0 &&
                pendingInitial == null && pendingUpdate == null
        }

        fun attachAdmission(request: NativeSessionPort.Admission) {
            val rejected = synchronized(lock) {
                admission = request
                admissionAttached = true
                deliveryRejected
            }
            if (rejected) retire()
        }

        fun hasRejectedDelivery(): Boolean = synchronized(lock) { deliveryRejected }

        fun retire(): Boolean {
            val (owner, pending) = synchronized(lock) {
                val previous = ownership
                if (previous is Ownership.Retired) return previous.owner != null
                val pending = admission
                val owner = previous.owner ?: pending
                ownership = Ownership.Retired(owner)
                admission = null
                clearRoster()
                owner to pending
            }
            if (pending !== owner) pending?.cancel()
            if (owner == null) retirement.complete(CloseResult.STOPPED)
            else owner.close { retirement.complete(it) }
            return owner != null
        }

        // Call with lock held.
        private fun clearRoster() {
            latestPlacement = null
            pendingInitial = null
            pendingUpdate = null
        }

        override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) {
            val previous = synchronized(lock) {
                val previous = ownership
                if (previous === Ownership.Pending) ownership = Ownership.Admitted(owner)
                previous
            }
            if (previous === Ownership.Pending) {
                enqueue(snapshot, initial = true)
            } else if (previous.owner !== owner) {
                owner.close {}
            }
        }

        override fun snapshot(snapshot: LiveSessionState) = enqueue(snapshot)

        override fun failed() = enqueue(null)

        private fun enqueue(snapshot: LiveSessionState?, initial: Boolean = false) {
            synchronized(lock) {
                if (ended || ownership is Ownership.Retired) return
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
                if (ended || ownership is Ownership.Retired) return
                if (next == null || ownership === Ownership.Pending) {
                    ended = true
                    clearRoster()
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
            if (schedule) postUi(::deliver, ::rejectDelivery)
        }

        private fun rejectDelivery() {
            val canRetire = synchronized(lock) {
                if (ownership is Ownership.Retired) return
                ended = true
                deliveryRejected = true
                deliveryScheduled = false
                clearRoster()
                // The port can report an event before returning the pending admission handle.
                admissionAttached
            }
            if (canRetire) retire()
        }

        // Call with lock held. The claim covers both queued and running delivery.
        private fun claimDelivery(): Boolean {
            if (deliveryScheduled || deliveryRejected || ownership is Ownership.Retired) return false
            if (!ended && pendingInitial == null && pendingUpdate == null) return false
            deliveryScheduled = true
            return true
        }

        private fun deliver() {
            try {
                if (current !== this || state.phase == LinkPhase.Disconnecting) return
                val next = synchronized(lock) {
                    val expected = if (pendingInitial != null) LinkPhase.Connecting else LinkPhase.Connected
                    val roster = pendingInitial ?: pendingUpdate
                    if (expected == LinkPhase.Connecting) pendingInitial = null else pendingUpdate = null
                    if (roster == null || state.phase != expected || ended || rosterDeliveryGate.invalidated) {
                        return@synchronized null
                    }
                    admission = null
                    state = roster.state
                    deliveredPlacement = roster.placement
                    roster.state
                }
                if (next == null) fail(this) else onState(next)
            } finally {
                // Yield to other UI work after one delivery, then recheck for concurrent arrivals.
                val schedule = synchronized(lock) {
                    deliveryScheduled = false
                    claimDelivery()
                }
                if (schedule) postUi(::deliver, ::rejectDelivery)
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
