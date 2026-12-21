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

    val rendered = port.renderedChat()
    var staleRender by remember(port, rendered) { mutableStateOf(false) }
    val admitted = rendered?.takeIf { !staleRender && it.session === port.currentSession() }
    LiveClient(
        port = port,
        selectableChannel = port.selectableChannel,
        onChannelSelected = port.onChannelSelected,
        connectedContent = if (admitted == null) null else chat@{ disconnect ->
            // LiveClient can recompose on reconnect before the startup owner's render changes.
            if (port.currentSession() !== admitted.session || port.renderedChat() !== admitted) {
                SideEffect { staleRender = true }
                return@chat
            }
            val conversation = port.conversation()
            val activeCall = port.currentCall()?.takeIf {
                it.issuer === admitted.session && it.issuer === port.currentSession()
            }?.call
            InteractiveChannelChatScreen(
                conversation = conversation,
                admittedScope = conversation?.scope,
                session = admitted.session,
                currentSession = port.currentSession,
                currentText = port.currentText,
                textDestination = port.textDestination(admitted),
                activeCall = activeCall,
                onSend = port.onSend,
                onStop = { issuer ->
                    if (issuer === admitted.session && port.currentSession() === issuer &&
                        port.renderedChat() === admitted
                    ) {
                        port.onStop(issuer, admitted, disconnect)
                    }
                },
                recoverFailedDraft = port.recoverFailedDraft,
            )
        },
    )
}
