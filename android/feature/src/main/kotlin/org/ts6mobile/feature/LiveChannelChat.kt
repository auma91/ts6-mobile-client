package org.ts6mobile.feature

import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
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
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp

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

/**
 * Displays an isolated pair's current channel. The owner issues a fresh epoch on a new
 * attempt and publishes an immutable projection of verified names and text. Revalidate the
 * scope and single-use grant on receipt and keep it consumed across composition lifetimes.
 */
@Composable
fun LiveChannelChat(
    state: LiveChannelChatState,
    onEvent: (LiveChannelChatEvent) -> Unit,
    modifier: Modifier = Modifier,
    dark: Boolean = isSystemInDarkTheme(),
) {
    var submittedEpoch by remember { mutableStateOf<LiveChatEpoch?>(null) }
    val scope = state.admittedScope ?: return
    if (!state.confirmedMuted || !state.isolatedPairEnabled) return
    val conversation = state.conversation?.takeIf { it.scope == scope }

    ClientTheme(dark) {
        Surface(modifier, color = LocalPalette.current.canvas, contentColor = LocalPalette.current.ink) {
            key(scope) {
                val requestId = conversation
                    ?.takeUnless { chat -> chat.messages.any { it is LiveChatMessage.Outgoing } }
                    ?.requestId
                ChannelChatLayout(
                    conversation = conversation,
                    canCompose = requestId != null && submittedEpoch != scope.epoch,
                    stop = { onEvent(LiveChannelChatEvent.Stop(scope)) },
                    send = { text ->
                        if (requestId != null && submittedEpoch != scope.epoch) {
                            submittedEpoch = scope.epoch
                            onEvent(LiveChannelChatEvent.Send(scope, requestId, text))
                        }
                    },
                )
            }
        }
    }
}

@Composable
private fun ChannelChatLayout(
    conversation: LiveChatConversation?,
    canCompose: Boolean,
    stop: () -> Unit,
    send: (String) -> Unit,
) {
    val keyboard = LocalSoftwareKeyboardController.current
    val focus = LocalFocusManager.current
    val dismissKeyboard = {
        keyboard?.hide()
        focus.clearFocus()
    }
    BoxWithConstraints(
        Modifier.fillMaxSize()
            .windowInsetsPadding(WindowInsets.safeDrawing.union(WindowInsets.ime))
            .padding(horizontal = 12.dp),
    ) {
        val compact = maxHeight < 144.dp
        val showMuteLabel = !compact || maxWidth >= 480.dp
        val p = LocalPalette.current
        Layout(
            modifier = Modifier.fillMaxSize(),
            content = {
                Row(
                    Modifier.background(p.raised, corners).padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Symbol(Glyph.MicOff, Modifier.semantics {
                        if (!showMuteLabel) contentDescription = "Mic muted"
                    }, tint = p.danger)
                    if (showMuteLabel) {
                        val headingWidth = if (compact) Modifier else Modifier.weight(1f)
                        Column(headingWidth.padding(vertical = 4.dp)) {
                            if (!compact && conversation != null) ChatTitle(conversation.channelName)
                            Text("Mic muted", color = p.danger, style = MaterialTheme.typography.labelLarge)
                        }
                    }
                    TextButton(
                        onClick = {
                            dismissKeyboard()
                            stop()
                        },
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
                ChatTranscript(conversation, compact)
                Box {
                    if (canCompose) {
                        ChatComposer(dismissKeyboard) { text ->
                            dismissKeyboard()
                            send(text)
                        }
                    }
                }
            },
        ) { (controls, transcript, composer), constraints ->
            // Keep the same field mounted when the IME moves it beside Stop.
            val width = constraints.maxWidth
            val height = constraints.maxHeight
            val loose = constraints.copy(minWidth = 0, minHeight = 0)
            val strip = controls.measure(loose)
            val editor = composer.measure(
                if (compact) loose.copy(maxWidth = (width - strip.width - 4.dp.roundToPx()).coerceAtLeast(0))
                else loose.copy(maxHeight = height - strip.height),
            )
            val occupied = if (compact) maxOf(strip.height, editor.height) else strip.height + editor.height
            val feed = transcript.measure(Constraints.fixed(width, height - occupied))
            layout(width, height) {
                strip.placeRelative(width - strip.width, 0)
                feed.placeRelative(0, if (compact) occupied else strip.height)
                editor.placeRelative(0, if (compact) (occupied - editor.height) / 2 else height - editor.height)
            }
        }
    }
}

@Composable
private fun ChatTitle(channelName: String, maxLines: Int = 1) {
    Text(channelName, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium,
        maxLines = maxLines, overflow = TextOverflow.Ellipsis)
}

@Composable
private fun ChatTranscript(conversation: LiveChatConversation?, compact: Boolean) {
    val p = LocalPalette.current
    LazyColumn(
        contentPadding = PaddingValues(horizontal = 4.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (conversation != null) {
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
}

@Composable
private fun ChatComposer(dismissKeyboard: () -> Unit, send: (String) -> Unit) {
    val p = LocalPalette.current
    val keyboard = LocalSoftwareKeyboardController.current
    var draft by remember { mutableStateOf("") }
    var editing by remember { mutableStateOf(false) }
    DisposableEffect(keyboard) {
        onDispose { if (editing) keyboard?.hide() }
    }
    Row(
        Modifier.padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        BasicTextField(
            value = draft,
            onValueChange = { draft = it },
            modifier = Modifier.weight(1f)
                .onFocusChanged { editing = it.isFocused }
                .onPreviewKeyEvent {
                    if (it.key != Key.Escape || it.type != KeyEventType.KeyDown) false
                    else {
                        dismissKeyboard()
                        true
                    }
                }
                .semantics { contentDescription = "Channel message" },
            singleLine = true,
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = p.ink),
            cursorBrush = SolidColor(p.accent),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { dismissKeyboard() }),
            decorationBox = { innerField ->
                Box(
                    Modifier.background(p.field, corners)
                        .defaultMinSize(minHeight = 48.dp).padding(horizontal = 10.dp, vertical = 4.dp),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    if (draft.isEmpty()) {
                        Text("Message", Modifier.clearAndSetSemantics {}, color = p.secondary,
                            style = MaterialTheme.typography.bodyLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    innerField()
                }
            },
        )
        Button(
            onClick = { if (draft.isNotBlank()) send(draft) },
            enabled = draft.isNotBlank(),
            modifier = Modifier.defaultMinSize(minWidth = 48.dp, minHeight = 48.dp),
            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
            shape = corners,
        ) {
            Text("Send", style = MaterialTheme.typography.titleMedium)
        }
    }
}
