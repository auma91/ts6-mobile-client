package org.ts6mobile.app

import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannelChatEvent
import org.ts6mobile.feature.LiveChannelChatState
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSendStatus
import org.ts6mobile.feature.LiveSessionState

/**
 * Create once per fresh admitted epoch on UI and keep the adapter across compositions.
 * Call refresh, onEvent, poll and close on UI. Refresh on every owner admission or session change.
 * Supply the latest immutable snapshot and withdraw admission if peer verification is lost.
 * Use an exclusive port and bind retireOwner to its owner to fence even an already claimed call.
 * Executors must enqueue worker calls off UI and results on UI.
 */
internal class LabChannelChat private constructor(
    private val placement: Placement,
    initial: LiveChatConversation,
    private val current: () -> Current,
    port: ChannelTextPort,
    worker: Executor,
    ui: Executor,
    private val retireOwner: () -> Unit,
    private val onState: (LiveChannelChatState) -> Unit,
) : AutoCloseable {
    @JvmInline
    value class MemberHandle(val value: Long) {
        init { require(value > 0) }
        override fun toString() = "MemberHandle(redacted)"
    }

    data class Placement(
        val scope: LiveChatScope,
        val local: MemberHandle,
        val verifiedRemote: MemberHandle,
    )

    /** Supplied only for an admitted attempt. The owner verifies isolation and peer identity. */
    data class Admission(val placement: Placement, val requestId: LiveChatRequestId?)

    data class Current(
        val session: LiveSessionState,
        val isolatedPairEnabled: Boolean,
        val admission: Admission?,
    )

    private val scope = placement.scope
    private val issuedRequest = initial.requestId
    // UI revocation and worker handoff compete for this one-use permit.
    private val sendPermit = AtomicBoolean()
    private val fencedPort = object : ChannelTextPort by port {
        override fun sendChannel(text: String): Boolean =
            sendPermit.compareAndSet(true, false) && port.sendChannel(text)
    }
    private val controller = ChannelChat(
        scope.epoch.value, scope.channel.value, true, fencedPort, worker, ui, ::onResult,
    )

    var state: LiveChannelChatState = initial.toState()
        private set

    /** A receive failure ends polling and notifies onState with the local send outcome intact. */
    var receiveUncertain: Boolean = false
        private set

    fun refresh() {
        revalidate()?.let { publish(it) }
    }

    fun onEvent(event: LiveChannelChatEvent) {
        if (event.scope != scope) return
        when (event) {
            is LiveChannelChatEvent.Stop -> close()
            is LiveChannelChatEvent.Send -> {
                val chat = revalidate() ?: return
                if (event.requestId != chat.requestId) {
                    publish(chat)
                    return
                }
                sendPermit.set(true)
                val queued = controller.submit(
                    scope.epoch.value, scope.channel.value, event.requestId.value, event.text,
                )
                val outgoing = if (queued) {
                    LiveChatMessage.Outgoing(event.text, LiveChatSendStatus.Pending)
                } else {
                    sendPermit.set(false)
                    // A refusal can include malformed or oversized input. Keep only its status.
                    LiveChatMessage.Outgoing("", LiveChatSendStatus.Failed)
                }
                publish(chat.copy(requestId = null, messages = listOf(outgoing)))
            }
        }
    }

    fun poll(): Boolean {
        val chat = revalidate() ?: return false
        val queued = !receiveUncertain && chat.onlyOutgoing()?.status == LiveChatSendStatus.AcceptedLocally &&
            controller.poll(scope.epoch.value, scope.channel.value)
        publish(chat)
        return queued
    }

    override fun close() {
        if (state.admittedScope == null) return
        sendPermit.set(false)
        controller.close()
        receiveUncertain = false
        state = LiveChannelChatState()
        try {
            retireOwner()
        } finally {
            onState(state)
        }
    }

    private fun onResult(epoch: Long, channel: Long, result: ChannelChat.Result) {
        if (epoch != scope.epoch.value || channel != scope.channel.value) return
        val chat = revalidate() ?: return
        val outgoing = chat.onlyOutgoing() ?: return
        when (result) {
            is ChannelChat.Result.SendOutcome -> {
                if (result.requestId != issuedRequest?.value || outgoing.status != LiveChatSendStatus.Pending) return
                val status = when (result.status) {
                    ChannelChat.SendStatus.LOCALLY_ACCEPTED -> LiveChatSendStatus.AcceptedLocally
                    ChannelChat.SendStatus.FAILED -> LiveChatSendStatus.Failed
                    ChannelChat.SendStatus.UNCERTAIN -> LiveChatSendStatus.Uncertain
                }
                publish(chat.copy(messages = listOf(outgoing.copy(status = status))))
            }
            is ChannelChat.Result.RemoteReceived -> {
                if (outgoing.status != LiveChatSendStatus.AcceptedLocally || receiveUncertain) return
                val messages = buildList<LiveChatMessage> {
                    add(outgoing)
                    add(LiveChatMessage.VerifiedRemote(result.text))
                }
                publish(chat.copy(messages = messages))
            }
            ChannelChat.Result.ReceiveUncertain -> {
                if (outgoing.status != LiveChatSendStatus.AcceptedLocally || receiveUncertain) return
                receiveUncertain = true
                publish(chat, force = true)
            }
        }
    }

    private fun revalidate(): LiveChatConversation? {
        val previous = state.conversation ?: return null
        val next = current().project(placement)
        if (next == null) {
            close()
            return null
        }
        if (next.requestId != issuedRequest) sendPermit.set(false)
        return next.copy(
            requestId = previous.requestId?.takeIf { it == next.requestId },
            messages = previous.messages,
        )
    }

    private fun publish(chat: LiveChatConversation, force: Boolean = false) {
        val next = chat.toState()
        if (!force && next == state) return
        state = next
        onState(next)
    }

    companion object {
        /** Read state after creation. On refusal, the caller still owns the unused port. */
        fun create(
            current: () -> Current,
            port: ChannelTextPort,
            worker: Executor,
            ui: Executor,
            retireOwner: () -> Unit,
            onState: (LiveChannelChatState) -> Unit,
        ): LabChannelChat? {
            val snapshot = current()
            val placement = snapshot.admission?.placement ?: return null
            val initial = snapshot.project(placement) ?: return null
            return LabChannelChat(placement, initial, current, port, worker, ui, retireOwner, onState)
        }
    }
}

private fun LabChannelChat.Current.project(expected: LabChannelChat.Placement): LiveChatConversation? {
    val admitted = admission ?: return null
    if (!isolatedPairEnabled || session.phase != LinkPhase.Connected || !session.muted ||
        admitted.placement != expected || expected.local == expected.verifiedRemote
    ) return null

    val room = session.channels.singleOrNull { it.id == expected.scope.channel.value } ?: return null
    if (room.members.size != 2) return null
    val local = room.members.singleOrNull { it.id == expected.local.value && it.self } ?: return null
    val peer = room.members.singleOrNull { it.id == expected.verifiedRemote.value && !it.self } ?: return null
    val ambiguous = session.channels.any { channel ->
        channel !== room && channel.members.any { it.self || it.id == local.id || it.id == peer.id }
    }
    if (ambiguous) return null

    return LiveChatConversation(expected.scope, room.name, local.name, peer.name, admitted.requestId)
}

private fun LiveChatConversation.toState() = LiveChannelChatState(
    admittedScope = scope,
    confirmedMuted = true,
    isolatedPairEnabled = true,
    conversation = this,
)

private fun LiveChatConversation.onlyOutgoing() = messages.singleOrNull() as? LiveChatMessage.Outgoing
