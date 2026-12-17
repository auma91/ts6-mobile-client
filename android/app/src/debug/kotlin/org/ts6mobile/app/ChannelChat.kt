package org.ts6mobile.app

import java.nio.CharBuffer
import java.nio.charset.CharacterCodingException
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicReference

internal interface ChannelTextPort {
    /** True means local acceptance only. False means a definite local refusal. */
    fun sendChannel(text: String): Boolean

    /** Nonblocking. Takes one verified message from the admitted remote peer, excluding self echo. */
    fun takeChannel(): String?
}

/**
 * One explicitly enabled lab exchange on an already admitted current channel.
 * The port belongs exclusively to this attempt. Rust owns routing, permissions, peer checks
 * and history. The connection owner must retire that port on stop or a placement change.
 *
 * Call submit, poll and close on the UI thread. [worker] must enqueue off that thread,
 * and [ui] must enqueue on it. Create a fresh controller and port for each admission.
 */
internal class ChannelChat(
    private val epoch: Long,
    private val channel: Long,
    labPairEnabled: Boolean,
    private val port: ChannelTextPort,
    private val worker: Executor,
    private val ui: Executor,
    private val onResult: (epoch: Long, channel: Long, result: Result) -> Unit,
) : AutoCloseable {
    enum class SendStatus { LOCALLY_ACCEPTED, FAILED, UNCERTAIN }

    sealed interface Result {
        data class SendOutcome(val requestId: Long, val status: SendStatus) : Result {
            override fun toString(): String = "ChannelChat.SendOutcome($status)"
        }

        /** A verified peer message. The port supplies no correlation to the send request. */
        data class RemoteReceived(val text: String) : Result {
            override fun toString(): String = "ChannelChat.RemoteReceived"
        }

        data object ReceiveUncertain : Result
    }

    private sealed interface State {
        data object Ready : State
        data object AwaitingRemote : State
        data object Running : State
        data object Finished : State
        data object Closed : State

        sealed interface Pending : State {
            class Send(val requestId: Long, val text: String) : Pending
            data object Poll : Pending
        }

        class Completed(val next: State, val result: Result? = null) : State
    }

    private val state = AtomicReference<State>(
        if (labPairEnabled && epoch > 0 && channel > 0) State.Ready else State.Closed,
    )

    /**
     * True means queued. The first valid submission consumes this attempt, including if
     * dispatch is refused. Request IDs are positive and single-use within the attempt.
     */
    fun submit(epoch: Long, channel: Long, requestId: Long, text: String): Boolean {
        if (epoch != this.epoch || channel != this.channel || requestId <= 0 ||
            state.get() !== State.Ready || !text.isValidChannelText()
        ) return false
        return enqueue(State.Ready, State.Pending.Send(requestId, text))
    }

    /** Queue at most one read. Poll again explicitly after an empty read reaches the UI queue. */
    fun poll(epoch: Long, channel: Long): Boolean {
        if (epoch != this.epoch || channel != this.channel) return false
        return enqueue(State.AwaitingRemote, State.Pending.Poll)
    }

    /** Discard pending work and results. An already claimed call can finish on its old port. */
    override fun close() {
        state.set(State.Closed)
    }

    private fun enqueue(expected: State, pending: State.Pending): Boolean {
        if (!state.compareAndSet(expected, pending)) return false
        return try {
            worker.execute(::runPending)
            true
        } catch (_: RejectedExecutionException) {
            val next = if (pending is State.Pending.Send) State.Finished else expected
            state.compareAndSet(pending, next)
            false
        }
    }

    private fun runPending() {
        val pending = state.get() as? State.Pending ?: return
        if (!state.compareAndSet(pending, State.Running)) return
        val completed = when (pending) {
            is State.Pending.Send -> send(pending)
            State.Pending.Poll -> receive()
        }
        if (!state.compareAndSet(State.Running, completed)) return
        try {
            ui.execute(::deliver)
        } catch (_: RejectedExecutionException) {
            state.compareAndSet(completed, State.Closed)
        }
    }

    private fun send(pending: State.Pending.Send): State.Completed {
        val status = try {
            if (port.sendChannel(pending.text)) SendStatus.LOCALLY_ACCEPTED else SendStatus.FAILED
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            SendStatus.UNCERTAIN
        }
        val next = if (status == SendStatus.LOCALLY_ACCEPTED) State.AwaitingRemote else State.Finished
        return State.Completed(next, Result.SendOutcome(pending.requestId, status))
    }

    private fun receive(): State.Completed {
        val text = try {
            port.takeChannel()
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            return State.Completed(State.Finished, Result.ReceiveUncertain)
        }
        return when {
            text == null -> State.Completed(State.AwaitingRemote)
            text.isValidChannelText() -> State.Completed(State.Finished, Result.RemoteReceived(text))
            else -> State.Completed(State.Finished, Result.ReceiveUncertain)
        }
    }

    private fun deliver() {
        val completed = state.get() as? State.Completed ?: return
        if (state.compareAndSet(completed, completed.next)) {
            completed.result?.let { onResult(epoch, channel, it) }
        }
    }
}

private const val MaxChannelTextBytes = 4096

private fun String.isValidChannelText(): Boolean {
    if (isEmpty() || length > MaxChannelTextBytes || '\u0000' in this) return false
    return try {
        Charsets.UTF_8.newEncoder().encode(CharBuffer.wrap(this)).remaining() <= MaxChannelTextBytes
    } catch (_: CharacterCodingException) {
        false
    }
}
