package org.ts6mobile.app

import androidx.compose.runtime.Composable
import androidx.compose.runtime.NonSkippableComposable
import org.ts6mobile.feature.InteractiveChannelChat as InteractiveChannelChatScreen
import org.ts6mobile.feature.LiveChatCall
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatSession
import org.ts6mobile.feature.LiveChatTextAccess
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
    val textDestination: (InteractiveChannelChat) -> LiveChatTextDestination?,
    val onStop: (LiveChatSession, InteractiveChannelChat, () -> Unit) -> Unit,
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
            fun currentSession(): LiveChatSession? = admitted.session.takeIf {
                currentEvents() === events && port.sessionForEvents(events) === it &&
                    port.currentSession() === it && port.renderedChat() === admitted && currentEvents() === events
            }
            val issuer = currentSession() ?: return@chat false
            val projection = port.conversation()
            val destination = port.textDestination(admitted)?.takeIf {
                it.session === issuer && it.authorizedScope == admitted.scope && it.selectedChannel == admitted.scope.channel
            }?.copy(sendAccess = LiveChatTextAccess.Unknown)
            val activeCall = port.currentCall()?.takeIf { it.issuer === issuer }?.call
            if (currentSession() == null) return@chat false
            InteractiveChannelChatScreen(
                conversation = projection?.takeIf {
                    it === admitted.conversation && it.session === issuer && it.scope == admitted.scope
                }?.copy(requestId = null),
                admittedScope = admitted.scope,
                session = issuer,
                isStopOwnerCurrent = {
                    currentEvents() === events && port.sessionForEvents(events) === issuer &&
                        port.currentSession() === issuer && port.renderedChat() === admitted && currentEvents() === events
                },
                currentSession = ::currentSession,
                currentText = { LiveChatTextSnapshot(null, null, null) },
                textDestination = destination,
                activeCall = activeCall,
                onSend = { _, _ -> false },
                onStop = { source ->
                    if (currentSession() === source) port.onStop(source, admitted, disconnect)
                },
                recoverFailedDraft = { _, _, _ -> null },
            )
            true
        },
    )
}
