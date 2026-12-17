package org.ts6mobile.app

import java.util.Collections
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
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
        private val ownership = AtomicReference<Ownership>(Ownership.Pending)
        private val ended = AtomicBoolean()
        var admission: NativeSessionPort.Admission? = null

        fun retire(): NativeSessionPort.Owner? {
            val previous = ownership.getAndSet(Ownership.Retired)
            val pending = admission
            admission = null
            val owner = (previous as? Ownership.Admitted)?.owner ?: return pending
            pending?.cancel()
            return owner
        }

        override fun connected(owner: NativeSessionPort.Owner, snapshot: LiveSessionState) {
            if (ownership.compareAndSet(Ownership.Pending, Ownership.Admitted(owner))) {
                post { accept(snapshot, LinkPhase.Connecting) }
            } else if ((ownership.get() as? Ownership.Admitted)?.owner !== owner) {
                owner.close {}
            }
        }

        override fun snapshot(snapshot: LiveSessionState) {
            post { accept(snapshot, LinkPhase.Connected) }
        }

        override fun failed() {
            ended.set(true)
            post { fail(this) }
        }

        private fun post(deliver: () -> Unit) {
            if (ownership.get() === Ownership.Retired) return
            ui.execute {
                if (current === this && state.phase != LinkPhase.Disconnecting) deliver()
            }
        }

        private fun accept(snapshot: LiveSessionState, expected: LinkPhase) {
            val next = if (state.phase == expected) snapshot.validatedCopy() else null
            if (ended.get()) return
            if (next == null) {
                fail(this)
                return
            }
            admission = null
            publish(next)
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
