package org.ts6mobile.feature

import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

/** Display the admitted channel read-only. The owner must revalidate Stop. */
@Composable
fun LiveChannelChat(
    state: LiveChannelChatState,
    onEvent: (LiveChannelChatEvent) -> Unit,
    modifier: Modifier = Modifier,
    dark: Boolean = isSystemInDarkTheme(),
) {
    val admitted = state.admittedChat() ?: return
    val scope = admitted.scope

    ClientTheme(dark) {
        Surface(modifier, color = LocalPalette.current.canvas, contentColor = LocalPalette.current.ink) {
            key(scope) {
                ChannelChatLayout(
                    conversation = admitted.conversation,
                    confirmedMuted = state.confirmedMuted,
                    stop = { onEvent(LiveChannelChatEvent.Stop(scope)) },
                )
            }
        }
    }
}

@Composable
private fun ChannelChatLayout(
    conversation: LiveChatConversation?,
    confirmedMuted: Boolean,
    stop: () -> Unit,
) {
    BoxWithConstraints(
        Modifier.fillMaxSize()
            .windowInsetsPadding(WindowInsets.safeDrawing.union(WindowInsets.ime))
            .padding(horizontal = 12.dp),
    ) {
        val compact = maxHeight < 144.dp
        val showMuteLabel = confirmedMuted && (!compact || maxWidth >= 480.dp)
        val p = LocalPalette.current
        Column(Modifier.fillMaxSize()) {
            Row(
                Modifier.background(p.raised, corners).padding(horizontal = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (confirmedMuted) {
                    Symbol(Glyph.MicOff, Modifier.semantics {
                        if (!showMuteLabel) contentDescription = "Mic muted"
                    }, tint = p.danger)
                }
                if (!compact || showMuteLabel) {
                    val headingWidth = if (compact) Modifier else Modifier.weight(1f)
                    Column(headingWidth.padding(vertical = 4.dp)) {
                        if (!compact && conversation != null) ChatTitle(conversation.channelName)
                        if (showMuteLabel) {
                            Text("Mic muted", color = p.danger, style = MaterialTheme.typography.labelLarge)
                        }
                    }
                }
                TextButton(
                    onClick = stop,
                    modifier = Modifier.defaultMinSize(minWidth = 48.dp, minHeight = 48.dp),
                    contentPadding = PaddingValues(horizontal = 8.dp),
                    shape = corners,
                ) {
                    Text(
                        "Stop",
                        Modifier.clearAndSetSemantics { contentDescription = "Stop connection" },
                        color = p.danger,
                    )
                }
            }
            if (conversation != null) ChatTranscript(conversation, compact)
        }
    }
}

@Composable
private fun ChatTitle(channelName: String, maxLines: Int = 1) {
    Text(channelName, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium,
        maxLines = maxLines, overflow = TextOverflow.Ellipsis)
}

@Composable
private fun ChatTranscript(conversation: LiveChatConversation, compact: Boolean) {
    val p = LocalPalette.current
    LazyColumn(
        contentPadding = PaddingValues(horizontal = 4.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (compact) item { ChatTitle(conversation.channelName, maxLines = Int.MAX_VALUE) }
        item {
            Column {
                Text("Channel members", style = MaterialTheme.typography.labelLarge, color = p.secondary)
                Text("${conversation.localName} (you)", style = MaterialTheme.typography.bodyMedium)
                Text(conversation.remoteName, style = MaterialTheme.typography.bodyMedium)
            }
        }
        items(conversation.messages) { message ->
            Column {
                val sender = when (message) {
                    is LiveChatMessage.Outgoing -> "${conversation.localName} (you)"
                    is LiveChatMessage.VerifiedRemote -> conversation.remoteName
                }
                Text(sender, style = MaterialTheme.typography.titleMedium)
                Text(message.text, style = MaterialTheme.typography.bodyLarge)
                if (message is LiveChatMessage.Outgoing) {
                    val status = when (message.status) {
                        LiveChatSendStatus.Pending -> "Pending"
                        LiveChatSendStatus.AcceptedLocally -> "Accepted locally"
                        LiveChatSendStatus.Failed -> "Send failed"
                        LiveChatSendStatus.Uncertain -> "Send outcome uncertain"
                    }
                    Text(status, Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                        color = if (message.status == LiveChatSendStatus.Failed) p.danger else p.secondary,
                        style = MaterialTheme.typography.labelLarge)
                }
            }
        }
    }
}
