package org.ts6mobile.app

import androidx.compose.runtime.Composable
import androidx.compose.runtime.NonSkippableComposable
import org.ts6mobile.feature.InteractiveChannelChat as InteractiveChannelChatScreen
import org.ts6mobile.feature.LiveChannelChatEvent
import org.ts6mobile.feature.LiveChatCall
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSession
import org.ts6mobile.feature.LiveChatTextAccess
import org.ts6mobile.feature.LiveChatTextDestination
import org.ts6mobile.feature.LiveChatTextSnapshot
import org.ts6mobile.feature.LiveSessionState

internal data class DebugChatCallEvidence(val issuer: LiveChatSession, val call: LiveChatCall)

/**
 * The startup owner resolves [sessionForEvents] against the exact sink passed to connectMuted.
 * [currentText] is the final authority read for display and dispatch. It must report the current
 * attempt and bridge's text authority at return, or an empty snapshot if the read lost that owner.
 * [onSend] checks the issuer, scope, request and live text authority when accepting the send.
 * [onStop] acknowledges acceptance by the exact rendered owner.
 */
internal class DebugChatPort(
    port: NativeSessionPort,
    val selectableChannel: (LiveSessionState) -> Long?,
    val onChannelSelected: (Long) -> Unit,
    val renderedChat: () -> InteractiveChannelChat?,
    val conversation: () -> LiveChatConversation?,
    val currentSession: () -> LiveChatSession?,
    val currentText: () -> LiveChatTextSnapshot,
    val textDestination: (InteractiveChannelChat) -> LiveChatTextDestination?,
    val onSend: (LiveChatSession, LiveChannelChatEvent.Send) -> Boolean,
    val onStop: (LiveChatSession, InteractiveChannelChat, () -> Unit) -> Boolean,
    val recoverFailedDraft: (LiveChatSession, LiveChatScope, LiveChatRequestId) -> String?,
    val currentCall: () -> DebugChatCallEvidence? = { null },
    val sessionForEvents: (NativeSessionPort.Events) -> LiveChatSession? = { null },
) : NativeSessionPort by port

@Composable
@NonSkippableComposable
internal fun DebugChatClient(port: NativeSessionPort) {
    if (port !is DebugChatPort) return LiveClient(port)

    LiveClient(
        port = port,
        selectableChannel = port.selectableChannel,
        onChannelSelected = port.onChannelSelected,
        connectedContent = null,
        selectionIssuer = { events -> port.sessionForEvents(events)?.takeIf { port.currentSession() === it } },
        attemptContent = chat@{ disconnect, currentEvents ->
            val admitted = port.renderedChat() ?: return@chat false
            val events = currentEvents() ?: return@chat false
            val dispatch = DebugChatDispatch(port, admitted, events, currentEvents)
            val issuer = dispatch.currentSession() ?: return@chat false
            val projection = dispatch.currentConversation(issuer, port.conversation())
            val activeCall = port.currentCall()?.takeIf { it.issuer === issuer }?.call
            if (dispatch.currentSession() !== issuer) return@chat false
            val text = port.currentText().takeIf { it.admittedScope == admitted.scope }
            val destination = text?.textDestination?.takeIf {
                it.session === issuer && it.authorizedScope == admitted.scope && it.selectedChannel == admitted.scope.channel
            }
            val conversation = projection?.takeIf {
                it === text?.conversation && (it.revokedSendUncertain || destination?.readAccess == LiveChatTextAccess.Allowed)
            }
            InteractiveChannelChatScreen(
                conversation = conversation,
                admittedScope = admitted.scope,
                session = issuer,
                isStopOwnerCurrent = { dispatch.currentSession() === issuer },
                currentSession = dispatch::currentSession,
                currentText = port.currentText,
                textDestination = destination,
                activeCall = activeCall,
                onSend = dispatch::send,
                onStop = { source ->
                    dispatch.currentSession() === source && port.onStop(source, admitted, disconnect)
                },
                recoverFailedDraft = dispatch::recoverFailedDraft,
            )
            true
        },
    )
}

internal class DebugChatDispatch(
    private val port: DebugChatPort,
    private val admitted: InteractiveChannelChat,
    private val events: NativeSessionPort.Events,
    private val currentEvents: () -> NativeSessionPort.Events?,
) {
    fun currentSession(): LiveChatSession? = admitted.session.takeIf {
        currentEvents() === events && port.sessionForEvents(events) === it &&
            port.currentSession() === it && port.renderedChat() === admitted && currentEvents() === events
    }

    fun currentConversation(issuer: LiveChatSession, projection: LiveChatConversation?): LiveChatConversation? =
        projection?.takeIf { it === admitted.conversation && it.session === issuer && it.scope == admitted.scope }

    fun send(issuer: LiveChatSession, event: LiveChannelChatEvent.Send): Boolean {
        val text = authorizedText(issuer, event.scope) ?: return false
        return text.textDestination?.sendAccess == LiveChatTextAccess.Allowed &&
            text.conversation?.requestId == event.requestId && port.onSend(issuer, event)
    }

    fun recoverFailedDraft(issuer: LiveChatSession, scope: LiveChatScope, request: LiveChatRequestId): String? {
        val text = authorizedText(issuer, scope) ?: return null
        val draft = port.recoverFailedDraft(issuer, scope, request) ?: return null
        return draft.takeIf { authorizedText(issuer, scope)?.conversation === text.conversation }
    }

    private fun authorizedText(issuer: LiveChatSession, scope: LiveChatScope): LiveChatTextSnapshot? {
        if (scope != admitted.scope || currentSession() !== issuer) return null
        val projection = port.conversation() ?: return null
        val destination = port.textDestination(admitted) ?: return null
        if (currentConversation(issuer, projection) == null || currentSession() !== issuer) return null
        return port.currentText().takeIf {
            it.admittedScope == scope && it.conversation === projection && it.textDestination == destination &&
                destination.session === issuer && destination.authorizedScope == scope &&
                destination.selectedChannel == scope.channel && destination.actualSettledChannel != null &&
                destination.readAccess == LiveChatTextAccess.Allowed
        }
    }
}
