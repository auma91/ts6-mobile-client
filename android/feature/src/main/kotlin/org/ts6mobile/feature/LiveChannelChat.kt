package org.ts6mobile.feature

import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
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
    val admitted = state.admittedChat() ?: return
    val scope = admitted.scope

    ClientTheme(dark) {
        Surface(modifier, color = LocalPalette.current.canvas, contentColor = LocalPalette.current.ink) {
            key(scope) {
                val requestId = admitted.availableRequestId(submittedEpoch)
                ChannelChatLayout(
                    conversation = admitted.conversation,
                    confirmedMuted = state.confirmedMuted,
                    requestId = requestId,
                    stop = { dismissKeyboard ->
                        dismissKeyboard()
                        onEvent(LiveChannelChatEvent.Stop(scope))
                    },
                    send = { text, dismissKeyboard ->
                        dismissKeyboard()
                        if (requestId != null && admitted.availableRequestId(submittedEpoch) == requestId) {
                            submittedEpoch = scope.epoch
                            onEvent(LiveChannelChatEvent.Send(scope, requestId, text))
                        }
                    },
                )
            }
        }
    }
}

/**
 * Shows the owner's interactive projection. Each available grant permits one explicit send.
 * The owner revalidates events against its current admission, mute and grant on receipt.
 */
@Composable
fun InteractiveChannelChat(
    conversation: LiveChatConversation?,
    admittedScope: LiveChatScope?,
    confirmedMuted: Boolean,
    onEvent: (LiveChannelChatEvent) -> Unit,
    modifier: Modifier = Modifier,
    dark: Boolean = isSystemInDarkTheme(),
) {
    val chat = rememberInteractiveChat(conversation, admittedScope, confirmedMuted, onEvent) ?: return
    ClientTheme(dark) {
        Surface(modifier, color = LocalPalette.current.canvas, contentColor = LocalPalette.current.ink) {
            key(chat.scope) {
                ChannelChatLayout(
                    conversation = chat.conversation,
                    confirmedMuted = confirmedMuted,
                    requestId = chat.requestId,
                    stop = chat.stop,
                    send = chat.send,
                )
            }
        }
    }
}

internal class InteractiveChatPresentation(
    val scope: LiveChatScope,
    val conversation: LiveChatConversation?,
    val requestId: LiveChatRequestId?,
    val stop: (dismissKeyboard: () -> Unit) -> Unit,
    val send: (text: String, dismissKeyboard: () -> Unit) -> Unit,
)

@Composable
internal fun rememberInteractiveChat(
    conversation: LiveChatConversation?,
    admittedScope: LiveChatScope?,
    confirmedMuted: Boolean,
    onEvent: (LiveChannelChatEvent) -> Unit,
): InteractiveChatPresentation? {
    // Epochs advance on ownership or membership changes. Keep the newest scope even during gaps.
    var latest by remember { mutableStateOf<InteractiveChatGrants?>(null) }
    val previous = latest
    val scope = admittedScope ?: return null
    if (previous != null && scope != previous.scope && scope.epoch.value <= previous.scope.epoch.value) {
        return null
    }
    val grants = remember(scope) { previous?.takeIf { it.scope == scope } ?: InteractiveChatGrants(scope) }
    val dispatch by rememberUpdatedState(onEvent)
    val disclosed = conversation?.takeIf { !grants.stopped && confirmedMuted && it.scope == scope }
    val requestId = disclosed?.requestId?.takeIf(grants::canSend)
    SideEffect {
        latest = grants
        if (requestId != null) grants.latestObserved = requestId.value
    }

    val admission = rememberChatAction(scope)
    val editor = rememberChatAction(admission, requestId)
    return InteractiveChatPresentation(
        scope = scope,
        conversation = disclosed,
        requestId = requestId,
        stop = { dismissKeyboard ->
            if (admission.active && !grants.stopped) {
                grants.stopped = true
                dismissKeyboard()
                dispatch(LiveChannelChatEvent.Stop(scope))
            }
        },
        send = { text, dismissKeyboard ->
            if (editor.active && requestId != null && grants.canSend(requestId)) {
                grants.lastSubmitted = requestId.value
                dismissKeyboard()
                dispatch(LiveChannelChatEvent.Send(scope, requestId, text))
            }
        },
    )
}

private class InteractiveChatGrants(val scope: LiveChatScope) {
    var latestObserved by mutableLongStateOf(0L)
    var lastSubmitted by mutableLongStateOf(0L)
    var stopped by mutableStateOf(false)

    fun canSend(requestId: LiveChatRequestId): Boolean =
        !stopped && requestId.value >= latestObserved && requestId.value > lastSubmitted
}

private class ChatAction {
    var active = false
}

// A retained callback expires with its control, even if the same unconsumed grant returns later.
@Composable
private fun rememberChatAction(key: Any, requestId: LiveChatRequestId? = null): ChatAction {
    val action = remember(key, requestId) { ChatAction() }
    DisposableEffect(action) {
        action.active = true
        onDispose { action.active = false }
    }
    return action
}

@Composable
private fun ChannelChatLayout(
    conversation: LiveChatConversation?,
    confirmedMuted: Boolean,
    requestId: LiveChatRequestId?,
    stop: (dismissKeyboard: () -> Unit) -> Unit,
    send: (text: String, dismissKeyboard: () -> Unit) -> Unit,
) {
    val keyboard = LocalSoftwareKeyboardController.current
    val focus = LocalFocusManager.current
    var composerPlaced by remember { mutableStateOf(false) }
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
        val showMuteLabel = confirmedMuted && (!compact || maxWidth >= 480.dp)
        val p = LocalPalette.current
        Layout(
            modifier = Modifier.fillMaxSize(),
            content = {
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
                        onClick = { stop(dismissKeyboard) },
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
                if (conversation == null) Spacer(Modifier) else ChatTranscript(conversation, compact)
                Box(if (composerPlaced) Modifier else Modifier.clearAndSetSemantics {}) {
                    if (requestId != null) {
                        key(requestId) {
                            ChatComposer(composerPlaced, dismissKeyboard) { text ->
                                send(text, dismissKeyboard)
                            }
                        }
                    }
                }
            },
        ) { (controls, transcript, composer), constraints ->
            // Keep the field mounted while the available space changes with the IME.
            val width = constraints.maxWidth
            val height = constraints.maxHeight
            val loose = constraints.copy(minWidth = 0, minHeight = 0)
            val strip = controls.measure(loose)
            val belowStop = height - strip.height
            val besideStop = (width - strip.width - 4.dp.roundToPx()).coerceAtLeast(0)
            val minimumWidth = if (requestId == null) 0 else composer.minIntrinsicWidth(height)
            val inlineComposer = compact && besideStop >= minimumWidth
            val editorWidth = if (inlineComposer) besideStop else width
            val editorHeight = if (inlineComposer) height else belowStop
            // Measure the full row before placing it. Constraining its height can clip the actions.
            val editor = if (requestId != null && editorWidth >= minimumWidth) {
                composer.measure(loose.copy(maxWidth = editorWidth, maxHeight = Constraints.Infinity))
                    .takeIf { it.height <= editorHeight }
            } else null
            composerPlaced = editor != null
            val placedHeight = editor?.height ?: 0
            val occupied = if (inlineComposer) maxOf(strip.height, placedHeight) else strip.height + placedHeight
            val feed = transcript.measure(Constraints.fixed(width, height - occupied))
            layout(width, height) {
                strip.placeRelative(width - strip.width, 0)
                feed.placeRelative(0, if (inlineComposer) occupied else strip.height)
                editor?.placeRelative(0, if (inlineComposer) (occupied - placedHeight) / 2 else height - placedHeight)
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

@Composable
private fun ChatComposer(placed: Boolean, dismissKeyboard: () -> Unit, send: (String) -> Unit) {
    val p = LocalPalette.current
    val keyboard = LocalSoftwareKeyboardController.current
    var draft by remember { mutableStateOf("") }
    var editing by remember { mutableStateOf(false) }
    LaunchedEffect(placed) {
        if (!placed && editing) dismissKeyboard()
    }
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
            onValueChange = { if (placed) draft = it },
            readOnly = !placed,
            // The width contributes to the row's intrinsic minimum. Weight fills the measured space.
            modifier = Modifier.weight(1f).width(48.dp)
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
            onClick = { if (placed && draft.isNotBlank()) send(draft) },
            enabled = placed && draft.isNotBlank(),
            modifier = Modifier.defaultMinSize(minWidth = 48.dp, minHeight = 48.dp),
            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
            shape = corners,
        ) {
            Text("Send", style = MaterialTheme.typography.titleMedium)
        }
    }
}
