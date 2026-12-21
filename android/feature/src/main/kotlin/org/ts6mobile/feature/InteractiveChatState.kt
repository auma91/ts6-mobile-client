package org.ts6mobile.feature

/** Owner-issued identity. Keep one instance for a trusted connection, including text admission gaps. */
class LiveChatSession

enum class LiveChatTextAccess { Allowed, MembershipRequired, Denied, Unknown }

data class LiveChatTextDestination(
    val session: LiveChatSession,
    val selectedChannel: LiveChatChannel,
    val actualSettledChannel: LiveChatChannel?,
    val readAccess: LiveChatTextAccess,
    val sendAccess: LiveChatTextAccess,
    /** Owner-verified conversation scope to which these permissions apply. */
    val authorizedScope: LiveChatScope? = null,
) {
    internal fun matches(scope: LiveChatScope): Boolean =
        actualSettledChannel != null && scope == authorizedScope && scope.channel == selectedChannel

    internal fun project(
        admittedScope: LiveChatScope?,
        conversation: LiveChatConversation?,
    ): InteractiveChatAccess? {
        val verified = conversation?.takeIf {
            !it.revokedSendUncertain && it.session === session && it.scope == admittedScope && matches(it.scope)
        } ?: return null
        return InteractiveChatAccess(
            disclosed = verified.takeIf { readAccess == LiveChatTextAccess.Allowed },
            offeredRequest = verified.requestId,
            sendGrant = verified.requestId.takeIf { sendAccess == LiveChatTextAccess.Allowed },
        )
    }
}

internal fun LiveChatConversation.revokedSendStatus(
    issuer: LiveChatSession,
    admittedScope: LiveChatScope?,
): LiveChatSendStatus? =
    LiveChatSendStatus.Uncertain.takeIf { revokedSendUncertain && session === issuer && scope == admittedScope }

internal class InteractiveChatAccess(
    val disclosed: LiveChatConversation?,
    val offeredRequest: LiveChatRequestId?,
    val sendGrant: LiveChatRequestId?,
)

/** Read-only call display state from the owner, independent of text selection and membership. */
data class LiveChatCall(val channel: LiveChatChannel, val confirmedMuted: Boolean)

/** A single session's drafts. An injected map belongs to this store for its lifetime. */
internal class InteractiveChatDrafts(
    private val ownerSession: LiveChatSession,
    private val drafts: MutableMap<LiveChatChannel, Draft> = mutableMapOf(),
) {
    sealed interface Draft {
        class Editing(val text: String) : Draft
        class Queued(val scope: LiveChatScope, val requestId: LiveChatRequestId) : Draft
    }

    operator fun get(session: LiveChatSession, channel: LiveChatChannel): String {
        if (session !== ownerSession) return ""
        return (drafts[channel] as? Draft.Editing)?.text.orEmpty()
    }

    operator fun set(session: LiveChatSession, channel: LiveChatChannel, text: String) {
        if (session !== ownerSession) return
        if (text.isEmpty()) drafts.remove(channel) else drafts[channel] = Draft.Editing(text)
    }

    fun submit(
        session: LiveChatSession,
        scope: LiveChatScope,
        requestId: LiveChatRequestId,
        dispatch: (String) -> Boolean,
    ) {
        if (session !== ownerSession) return
        val draft = drafts[scope.channel] as? Draft.Editing ?: return
        if (draft.text.isNotBlank() && dispatch(draft.text) && drafts[scope.channel] === draft) {
            drafts[scope.channel] = Draft.Queued(scope, requestId)
        }
    }

    fun recoverFailed(
        session: LiveChatSession,
        scope: LiveChatScope,
        recover: (LiveChatScope, LiveChatRequestId) -> String?,
    ) {
        if (session !== ownerSession) return
        val queued = drafts[scope.channel] as? Draft.Queued ?: return
        if (queued.scope != scope) return
        val text = recover(scope, queued.requestId) ?: return
        if (text.isNotBlank() && drafts[scope.channel] === queued) {
            drafts[scope.channel] = Draft.Editing(text)
        }
    }

    fun clear() = drafts.clear()
}
