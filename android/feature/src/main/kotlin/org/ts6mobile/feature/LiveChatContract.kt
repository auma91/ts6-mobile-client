package org.ts6mobile.feature

@JvmInline
value class LiveChatEpoch(val value: Long) {
    init { require(value > 0) }
    override fun toString() = "LiveChatEpoch(redacted)"
}

@JvmInline
value class LiveChatChannel(val value: Long) {
    init { require(value > 0) }
    override fun toString() = "LiveChatChannel(redacted)"
}

@JvmInline
value class LiveChatRequestId(val value: Long) {
    init { require(value > 0) }
    override fun toString() = "LiveChatRequestId(redacted)"
}

data class LiveChatScope(val epoch: LiveChatEpoch, val channel: LiveChatChannel)

enum class LiveChatSendStatus { Pending, AcceptedLocally, Failed, Uncertain }

sealed interface LiveChatMessage {
    val text: String

    data class Outgoing(override val text: String, val status: LiveChatSendStatus) : LiveChatMessage {
        override fun toString() = "Outgoing(status=$status)"
    }

    data class VerifiedRemote(override val text: String) : LiveChatMessage {
        override fun toString() = "VerifiedRemote(redacted)"
    }
}

data class LiveChatConversation(
    val scope: LiveChatScope,
    val channelName: String,
    val localName: String,
    val remoteName: String,
    /** The owner's one-use submission grant for the admitted epoch. */
    val requestId: LiveChatRequestId? = null,
    /** Current-attempt messages in observation order, with names verified by the owner. */
    val messages: List<LiveChatMessage> = emptyList(),
    /** Set to the issuing session at creation and retain it on updates. Legacy paired chat may omit it. */
    val session: LiveChatSession? = null,
    /** A revoked admission can carry its uncertain send outcome without a transcript or grant. */
    val revokedSendUncertain: Boolean = false,
) {
    override fun toString() = "LiveChatConversation(redacted)"
}

data class LiveChannelChatState(
    val admittedScope: LiveChatScope? = null,
    val confirmedMuted: Boolean = false,
    val isolatedPairEnabled: Boolean = false,
    val conversation: LiveChatConversation? = null,
)

sealed interface LiveChannelChatEvent {
    val scope: LiveChatScope

    data class Send(
        override val scope: LiveChatScope,
        val requestId: LiveChatRequestId,
        val text: String,
    ) : LiveChannelChatEvent {
        override fun toString() = "Send(redacted)"
    }

    data class Stop(override val scope: LiveChatScope) : LiveChannelChatEvent
}

internal class AdmittedLiveChat(
    val scope: LiveChatScope,
    val conversation: LiveChatConversation?,
) {
    fun availableRequestId(submittedEpoch: LiveChatEpoch?): LiveChatRequestId? {
        if (submittedEpoch == scope.epoch) return null
        return conversation
            ?.takeUnless { chat -> chat.messages.any { it is LiveChatMessage.Outgoing } }
            ?.requestId
    }
}

/** Admission preserves the Stop scope independently of chat disclosure. */
internal fun LiveChannelChatState.admittedChat(): AdmittedLiveChat? {
    val scope = admittedScope ?: return null
    val disclosed = conversation?.takeIf {
        confirmedMuted && isolatedPairEnabled && it.scope == scope && !it.revokedSendUncertain
    }
    return AdmittedLiveChat(scope, disclosed)
}
