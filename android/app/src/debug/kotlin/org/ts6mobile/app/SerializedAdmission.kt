package org.ts6mobile.app

import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveSessionState

/** Retain one port across screen and controller lifetimes. The worker must enqueue off the UI thread. */
internal class SerializedAdmission private constructor(
    private val worker: Executor,
    private val openMuted: () -> AttemptOwner?,
) : NativeSessionPort {
    constructor(factory: Factory, worker: Executor = defaultWorker) :
        this(openMuted = factory::openMuted, worker = worker)

    fun interface Factory {
        /** Start one bounded, muted attempt without retry. Null confirms no worker started. */
        fun openMuted(): Attempt?
    }

    sealed interface AttemptOwner {
        /** Return this attempt's end status, or null if missing. Bound the wait after failure or stop. */
        fun awaitEnd(): CloseResult?

        /** Thread-safe, immediate, idempotent and nonthrowing, including after retirement. */
        fun requestStop()
    }

    interface Attempt : AttemptOwner {
        /** Wait for bounded setup. Return an immutable projection from this attempt, or null on failure. */
        fun awaitReady(): LiveSessionState?
    }

    interface RetainedAttempt : AttemptOwner {
        /** Wait for a complete roster with a higher revision, or null at retirement. Stop can run during this read. */
        fun nextRoster(): RosterUpdate?
    }

    class RosterUpdate(val revision: ULong, val roster: MutedRoster)

    companion object {
        private val defaultWorker = Executor { Thread(it, "native-admission").start() }

        /** Open one bounded, muted attempt. Null confirms no worker started. */
        fun retained(
            openMuted: () -> RetainedAttempt?,
            worker: Executor = defaultWorker,
        ): SerializedAdmission = SerializedAdmission(openMuted = openMuted, worker = worker)
    }

    private val lock = Any()
    private var active: Request? = null
    private var queued: Request? = null
    private var blocked = false

    override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission {
        val request = Request(events)
        var rejection: CloseResult? = null
        val startWorker = synchronized(lock) {
            when {
                blocked -> rejection = CloseResult.UNVERIFIED_RELEASE
                active == null -> {
                    active = request
                    return@synchronized true
                }
                queued == null -> queued = request
                else -> rejection = CloseResult.STOPPED // This request never started.
            }
            false
        }
        rejection?.let(request::complete)
        if (startWorker) {
            val claimed = AtomicBoolean()
            try {
                worker.execute {
                    if (claimed.compareAndSet(false, true)) drain(request, canOpen = true)
                }
            } catch (_: Exception) {
                // The executor can throw after scheduling or starting the task.
                if (claimed.compareAndSet(false, true)) drain(request, canOpen = false)
            }
        }
        return request
    }

    private fun drain(first: Request, canOpen: Boolean) {
        var next: Request? = first
        while (next != null) {
            val result = when {
                synchronized(lock) { blocked } -> CloseResult.UNVERIFIED_RELEASE
                canOpen -> consume(next)
                else -> CloseResult.STOPPED
            }
            if (result == CloseResult.UNVERIFIED_RELEASE) synchronized(lock) { blocked = true }
            next.complete(result)
            next = synchronized(lock) {
                active = queued
                queued = null
                active
            }
        }
    }

    private fun consume(request: Request): CloseResult {
        if (!request.isWanted()) return CloseResult.STOPPED
        val attempt = try {
            openMuted() ?: return CloseResult.FAILED
        } catch (_: Exception) {
            return CloseResult.UNVERIFIED_RELEASE
        }
        if (!request.attach(attempt)) attempt.requestStop()

        val healthy = try {
            when (attempt) {
                is RetainedAttempt -> readRetained(request, attempt)
                is Attempt -> {
                    val ready = attempt.awaitReady()
                    if (ready != null && ready.phase == LinkPhase.Connected && ready.muted) {
                        request.publish(ready, initial = true)
                        true
                    } else {
                        false
                    }
                }
            }
        } catch (_: Exception) {
            false
        }
        if (!healthy) attempt.requestStop()
        if (attempt is RetainedAttempt) request.failBeforeEnd()
        val result = runCatching { attempt.awaitEnd() }.getOrNull() ?: CloseResult.UNVERIFIED_RELEASE
        if (result == CloseResult.UNVERIFIED_RELEASE) attempt.requestStop()
        return if (attempt is RetainedAttempt && !healthy && result == CloseResult.STOPPED) {
            CloseResult.FAILED
        } else {
            result
        }
    }

    private fun readRetained(request: Request, attempt: RetainedAttempt): Boolean {
        var previousRevision: ULong? = null
        var local: Long? = null
        while (request.isWanted()) {
            val update = attempt.nextRoster() ?: return true
            if (!request.isWanted()) return true
            if (previousRevision != null && update.revision <= previousRevision) return false
            if (local != null && update.roster.local != local) return false
            val snapshot = update.roster.toLiveSessionState() ?: return false

            request.publish(snapshot, initial = previousRevision == null)
            previousRevision = update.revision
            local = update.roster.local
        }
        return true
    }

    private inner class Request(private var events: NativeSessionPort.Events?) : NativeSessionPort.Admission {
        private var native: AttemptOwner? = null
        private var result: CloseResult? = null
        private var failureReported = false
        private val completions = mutableListOf<(CloseResult) -> Unit>()

        fun isWanted(): Boolean = synchronized(lock) { events != null }

        fun attach(attempt: AttemptOwner): Boolean = synchronized(lock) {
            native = attempt
            events != null
        }

        fun publish(snapshot: LiveSessionState, initial: Boolean) {
            // NativeSession fences a delivery already in flight when the UI retires its attempt.
            val sink = synchronized(lock) { events } ?: return
            if (initial) sink.connected(this, snapshot) else sink.snapshot(snapshot)
        }

        fun failBeforeEnd() {
            val sink = synchronized(lock) {
                if (failureReported) return
                val sink = events ?: return
                // Keep the request stoppable while End is pending.
                failureReported = true
                sink
            }
            runCatching { sink.failed() }
        }

        override fun cancel() = stop(null)

        override fun close(onClosed: (CloseResult) -> Unit) = stop(onClosed)

        private fun stop(onClosed: ((CloseResult) -> Unit)?) {
            val (attempt, finished) = synchronized(lock) {
                val attempt = if (events != null) native else null
                events = null
                if (queued === this) {
                    queued = null
                    result = if (blocked) CloseResult.UNVERIFIED_RELEASE else CloseResult.STOPPED
                }
                if (result == null && onClosed != null) completions.add(onClosed)
                attempt to result
            }
            attempt?.requestStop()
            if (finished != null) runCatching { onClosed?.invoke(finished) }
        }

        fun complete(outcome: CloseResult) {
            val (sink, callbacks) = synchronized(lock) {
                result = outcome
                native = null
                val listeners = events.takeUnless { failureReported } to completions.toList()
                events = null
                completions.clear()
                listeners
            }
            // A throwing observer must not strand the worker or another close completion.
            runCatching { sink?.failed() }
            callbacks.forEach { callback -> runCatching { callback(outcome) } }
        }
    }
}
