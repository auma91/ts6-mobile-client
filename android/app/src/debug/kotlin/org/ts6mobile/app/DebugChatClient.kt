package org.ts6mobile.app

import androidx.compose.runtime.Composable
import androidx.compose.runtime.NonSkippableComposable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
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

/** The trusted startup owner supplies both the muted port and its chat callbacks. */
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
) : NativeSessionPort by port

@Composable
@NonSkippableComposable
internal fun DebugChatClient(port: NativeSessionPort) {
    if (port !is DebugChatPort) {
        LiveClient(port)
        return
    }

    var attempt by remember(port) { mutableStateOf<DebugChatAttempt?>(null) }
    LiveClientWithAttempt(
        port = port,
        selectableChannel = port.selectableChannel,
        onChannelSelected = port.onChannelSelected,
        onAttemptStarted = { disconnect ->
            val previous = attempt
            val issuerAtStart = port.currentSession() ?: port.renderedChat()?.session
            attempt = DebugChatAttempt(disconnect, issuerAtStart, previous?.issuer ?: previous?.retiredIssuer)
        },
        connectedContent = chat@{ disconnect, isCurrent ->
            val binding = attempt?.takeIf { it.disconnect === disconnect } ?: return@chat false
            val rendered = port.renderedChat()
            val issuer = port.currentSession()?.takeIf(binding::accepts) ?: return@chat false
            SideEffect {
                if (isCurrent() && port.currentSession() === issuer) binding.issuer = issuer
            }
            val admitted = rendered?.takeIf { it.session === issuer } ?: return@chat false
            val dispatch = DebugChatDispatch(port, admitted, isCurrent)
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

private class DebugChatAttempt(
    val disconnect: () -> Unit,
    private val issuerAtStart: LiveChatSession?,
    val retiredIssuer: LiveChatSession?,
) {
    var issuer: LiveChatSession? = null

    fun accepts(candidate: LiveChatSession): Boolean =
        candidate !== issuerAtStart && candidate !== retiredIssuer && (issuer == null || candidate === issuer)
}

internal class DebugChatDispatch(
    private val port: DebugChatPort,
    private val admitted: InteractiveChannelChat,
    private val isCurrentAttempt: () -> Boolean,
) {
    fun currentSession(): LiveChatSession? = admitted.session.takeIf {
        isCurrentAttempt() && port.currentSession() === it && port.renderedChat() === admitted
    }

    fun send(issuer: LiveChatSession, event: LiveChannelChatEvent.Send): Boolean =
        event.scope == admitted.scope && currentSession() === issuer && port.onSend(issuer, event)

    fun recoverFailedDraft(issuer: LiveChatSession, scope: LiveChatScope, request: LiveChatRequestId): String? {
        if (scope != admitted.scope || currentSession() !== issuer) return null
        return port.recoverFailedDraft(issuer, scope, request).takeIf { currentSession() === issuer }
    }
}
