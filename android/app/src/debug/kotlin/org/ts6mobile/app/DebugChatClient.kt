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
import org.ts6mobile.feature.LiveChatTextDestination
import org.ts6mobile.feature.LiveChatTextSnapshot
import org.ts6mobile.feature.LiveSessionState

internal data class DebugChatCallEvidence(val issuer: LiveChatSession, val call: LiveChatCall)

/** The startup owner resolves [sessionForEvents] against the exact sink passed to connectMuted. */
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
    val onStop: (LiveChatSession, InteractiveChannelChat, () -> Unit) -> Unit,
    val recoverFailedDraft: (LiveChatSession, LiveChatScope, LiveChatRequestId) -> String?,
    val currentCall: () -> DebugChatCallEvidence? = { null },
    val sessionForEvents: (NativeSessionPort.Events) -> LiveChatSession? = { null },
) : NativeSessionPort by port

@Composable
@NonSkippableComposable
internal fun DebugChatClient(port: NativeSessionPort) {
    if (port !is DebugChatPort) {
        LiveClient(port)
        return
    }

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
            val conversation = port.conversation()?.takeIf { it.session === issuer && it.scope == admitted.scope }
            val destination = port.textDestination(admitted)?.takeIf {
                it.session === issuer && it.authorizedScope == admitted.scope && it.selectedChannel == admitted.scope.channel
            }
            val activeCall = port.currentCall()?.takeIf { it.issuer === issuer }?.call
            if (dispatch.currentSession() == null) return@chat false
            InteractiveChannelChatScreen(
                conversation = conversation,
                admittedScope = admitted.scope,
                session = issuer,
                currentSession = dispatch::currentSession,
                currentText = port.currentText,
                textDestination = destination,
                activeCall = activeCall,
                onSend = dispatch::send,
                onStop = { source ->
                    if (dispatch.currentSession() === source) port.onStop(source, admitted, disconnect)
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

    fun send(issuer: LiveChatSession, event: LiveChannelChatEvent.Send): Boolean =
        event.scope == admitted.scope && currentSession() === issuer && port.onSend(issuer, event)

    fun recoverFailedDraft(issuer: LiveChatSession, scope: LiveChatScope, request: LiveChatRequestId): String? {
        if (scope != admitted.scope || currentSession() !== issuer) return null
        return port.recoverFailedDraft(issuer, scope, request).takeIf { currentSession() === issuer }
    }
}
