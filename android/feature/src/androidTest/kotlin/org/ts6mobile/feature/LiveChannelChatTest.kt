package org.ts6mobile.feature

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imeAnimationTarget
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertWidthIsAtLeast
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class LiveChannelChatTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun disclosureRequiresAdmissionMuteOptInAndMatchingScope() {
        val live = ready().let { it.copy(conversation = it.conversation!!.copy(messages = exchange)) }
        val state = mutableStateOf(live)
        compose.setContent { LiveChannelChat(state.value, {}) }

        for (hidden in listOf(
            live.copy(admittedScope = null),
            live.copy(confirmedMuted = false),
            live.copy(isolatedPairEnabled = false),
            live.copy(admittedScope = scope.copy(epoch = LiveChatEpoch(2))),
            live.copy(admittedScope = scope.copy(channel = LiveChatChannel(9))),
        )) {
            compose.runOnIdle { state.value = hidden }
            for (text in listOf("Atrium", "Listener (you)", "Peer", "Check one", "Reading you", "Send")) {
                compose.onNodeWithText(text).assertDoesNotExist()
            }
            field().assertDoesNotExist()
        }

        compose.runOnIdle { state.value = live }
        compose.onNodeWithText("Atrium").assertIsDisplayed()
        compose.onNodeWithText("Mic muted").assertIsDisplayed()
        val outgoing = compose.onNodeWithText("Check one").assertIsDisplayed()
        val remote = compose.onNodeWithText("Reading you").assertIsDisplayed()
        assertTrue(outgoing.getBoundsInRoot().top < remote.getBoundsInRoot().top)
        for ((status, label) in listOf(
            LiveChatSendStatus.Pending to "Pending",
            LiveChatSendStatus.AcceptedLocally to "Accepted locally",
            LiveChatSendStatus.Failed to "Send failed",
            LiveChatSendStatus.Uncertain to "Send outcome uncertain",
        )) {
            compose.runOnIdle {
                state.value = live.copy(conversation = live.conversation!!.copy(
                    messages = listOf(LiveChatMessage.Outgoing("Check one", status), exchange.last()),
                ))
            }
            compose.onNodeWithText(label).assertIsDisplayed()
            compose.onNodeWithText("Send").assertDoesNotExist()
        }
    }

    @Test
    fun stopRemainsOperableAfterMuteConfirmationOrOptInIsRevoked() {
        val initial = ready()
        val live = initial.copy(conversation = initial.conversation!!.copy(messages = listOf(exchange.last())))
        val state = mutableStateOf(live)
        val events = mutableListOf<LiveChannelChatEvent>()
        compose.setContent { LiveChannelChat(state.value, { events.add(it) }) }

        val stop = compose.onNodeWithContentDescription("Stop connection")
        for (revoked in listOf(live.copy(confirmedMuted = false), live.copy(isolatedPairEnabled = false))) {
            compose.runOnIdle { state.value = live }
            field().assertIsDisplayed()
            compose.onNodeWithText("Reading you").assertIsDisplayed()
            compose.runOnIdle { state.value = revoked }
            for (text in listOf("Atrium", "Listener (you)", "Peer", "Reading you", "Send")) {
                compose.onNodeWithText(text).assertDoesNotExist()
            }
            field().assertDoesNotExist()
            if (!revoked.confirmedMuted) {
                compose.onNodeWithText("Mic muted").assertDoesNotExist()
                compose.onNodeWithContentDescription("Mic muted").assertDoesNotExist()
            }
            stop.assertIsDisplayed().assertIsEnabled().assertHeightIsAtLeast(48.dp)
                .performTouchInput { click() }
        }
        val expected = LiveChannelChatEvent.Stop(scope)
        assertEquals(listOf(expected, expected), compose.runOnIdle { events.toList() })

        compose.runOnIdle { state.value = live.copy(admittedScope = null) }
        stop.assertDoesNotExist()
    }

    @OptIn(ExperimentalLayoutApi::class)
    @Test
    fun explicitSendConsumesTheAttemptAndStopCarriesCurrentScope() {
        val state = mutableStateOf(ready())
        val events = mutableListOf<LiveChannelChatEvent>()
        lateinit var imeSettled: (visible: Boolean) -> Boolean
        compose.setContent {
            val ime = WindowInsets.ime
            val target = WindowInsets.imeAnimationTarget
            val density = LocalDensity.current
            SideEffect {
                imeSettled = { visible ->
                    val bottom = ime.getBottom(density)
                    (bottom > 0) == visible && bottom == target.getBottom(density)
                }
            }
            LiveChannelChat(state.value, { events.add(it) })
        }

        val send = compose.onNodeWithText("Send")
        val channel = compose.onNodeWithText("Atrium")
        val input = field()
        channel.assertIsDisplayed()
        compose.onNodeWithText("Listener (you)").assertIsDisplayed()
        compose.onNodeWithText("Peer").assertIsDisplayed()
        compose.waitUntil(timeoutMillis = 5_000) { compose.runOnUiThread { imeSettled(false) } }
        val restingSendBounds = send.assertIsNotEnabled().getBoundsInRoot()
        input.performTouchInput { click() }
        compose.waitUntil(timeoutMillis = 5_000) { compose.runOnUiThread { imeSettled(true) } }
        input.performTextInput("  ")
        send.assertIsNotEnabled()
        input.performTextInput("Hello peer  ")
        val text = "  Hello peer  "
        channel.assertIsDisplayed()
        input.assertTextContains(text)
        input.performImeAction()

        // The platform IME can move Send after Compose reports idle.
        compose.waitUntil(timeoutMillis = 5_000) {
            compose.runOnUiThread { imeSettled(false) } && send.getBoundsInRoot() == restingSendBounds
        }
        assertTrue(compose.runOnIdle { events.isEmpty() })
        input.assertTextContains(text)
        channel.assertIsDisplayed()
        send.assertIsEnabled().performTouchInput { click() }
        val expected = LiveChannelChatEvent.Send(scope, request, text)
        assertEquals(listOf(expected), compose.runOnIdle { events.toList() })
        send.assertDoesNotExist()

        val moved = scope.copy(channel = LiveChatChannel(9))
        compose.runOnIdle { state.value = ready(moved, LiveChatRequestId(8)) }
        send.assertDoesNotExist()
        compose.onNodeWithContentDescription("Stop connection").performClick()
        assertEquals(listOf(expected, LiveChannelChatEvent.Stop(moved)), compose.runOnIdle { events.toList() })

        compose.runOnIdle { state.value = ready(moved.copy(epoch = LiveChatEpoch(2)), LiveChatRequestId(9)) }
        field().assertIsDisplayed()
        send.assertIsNotEnabled()
    }

    @Test
    fun draftIsDiscardedOnChannelEpochAndAdmissionChanges() {
        val state = mutableStateOf(ready())
        compose.setContent { LiveChannelChat(state.value, {}) }

        val moved = scope.copy(channel = LiveChatChannel(9))
        val reconnected = moved.copy(epoch = LiveChatEpoch(2))
        for (next in listOf(
            ready(moved),
            ready(reconnected),
            LiveChannelChatState(),
            ready(reconnected.copy(epoch = LiveChatEpoch(3))),
        )) {
            if (state.value.admittedScope != null) field().performTextInput("Private draft")
            compose.runOnIdle { state.value = next }
            compose.onNodeWithText("Private draft").assertDoesNotExist()
            if (next.admittedScope == null) field().assertDoesNotExist()
            else compose.onNodeWithText("Send").assertIsNotEnabled()
        }
    }

    @Test
    fun replacingANonNullGrantInTheSameScopeDiscardsTheDraft() {
        val state = mutableStateOf(ready())
        val events = mutableListOf<LiveChannelChatEvent>()
        compose.setContent { LiveChannelChat(state.value, { events.add(it) }) }

        val input = field()
        val send = compose.onNodeWithText("Send")
        input.performTextInput("Draft for the old grant")
        send.assertIsEnabled()
        compose.runOnIdle { state.value = ready(grant = LiveChatRequestId(8)) }

        input.assertIsDisplayed()
        compose.onNodeWithText("Draft for the old grant").assertDoesNotExist()
        send.assertIsNotEnabled()
        assertTrue(compose.runOnIdle { events.isEmpty() })
    }

    @Test
    fun stopAndComposerStayReachableAtLargeTypeInRtlAndShortWindows() {
        val height = mutableStateOf(640.dp)
        val events = mutableListOf<LiveChannelChatEvent>()
        compose.setContent {
            val portrait = height.value == 640.dp
            Box(Modifier.size(if (portrait) 320.dp else 720.dp, height.value)) {
                CompositionLocalProvider(
                    LocalDensity provides Density(LocalDensity.current.density, 2f),
                    LocalLayoutDirection provides LayoutDirection.Rtl,
                ) {
                    LiveChannelChat(ready(), { events.add(it) }, dark = portrait)
                }
            }
        }

        val stop = compose.onNodeWithContentDescription("Stop connection")
        for (window in listOf(640.dp, 360.dp, 128.dp)) {
            compose.runOnIdle { height.value = window }
            stop.assertIsDisplayed().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
            assertEquals(stop.getUnclippedBoundsInRoot(), stop.getBoundsInRoot())
            field().assertIsDisplayed().assertHeightIsAtLeast(48.dp)
            compose.onNodeWithText("Send").assertIsDisplayed().assertHeightIsAtLeast(48.dp)
        }
        stop.performClick()
        assertEquals(listOf(LiveChannelChatEvent.Stop(scope)), compose.runOnIdle { events.toList() })
    }

    @Test
    fun narrowCompactViewportKeepsControlsUnclippedAndPreservesTheDraft() {
        val height = mutableStateOf(128.dp)
        compose.setContent {
            Box(
                Modifier.size(200.dp, height.value)
                    .consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))
                    .clipToBounds(),
            ) {
                CompositionLocalProvider(
                    LocalDensity provides Density(LocalDensity.current.density, 2f),
                    LocalLayoutDirection provides LayoutDirection.Rtl,
                ) {
                    LiveChannelChat(ready(), {})
                }
            }
        }

        val input = field()
        val stop = compose.onNodeWithContentDescription("Stop connection")
        val send = compose.onNodeWithText("Send")
        val (stopBounds, inputBounds, sendBounds) = listOf(stop, input, send).map { control ->
            control.assertIsDisplayed().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
            control.getBoundsInRoot().also { assertEquals(control.getUnclippedBoundsInRoot(), it) }
        }
        assertTrue(stopBounds.bottom <= minOf(inputBounds.top, sendBounds.top))
        assertTrue(sendBounds.right <= inputBounds.left)

        compose.runOnIdle { height.value = 360.dp }
        val draft = "Keep this draft"
        input.performTextInput(draft)
        input.assertIsFocused()
        compose.runOnIdle { height.value = 128.dp }
        input.assertIsFocused().assertTextContains(draft)
        send.assertIsEnabled()
        compose.runOnIdle { height.value = 360.dp }
        input.assertIsFocused().assertTextContains(draft)
    }

    @Test
    fun tooShortForTheComposerRestoresTheUnfocusedDraftWithoutSending() {
        val height = mutableStateOf(128.dp)
        val events = mutableListOf<LiveChannelChatEvent>()
        compose.setContent {
            Box(
                Modifier.size(200.dp, height.value)
                    .consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))
                    .clipToBounds(),
            ) {
                CompositionLocalProvider(
                    LocalDensity provides Density(LocalDensity.current.density, 2f),
                    LocalLayoutDirection provides LayoutDirection.Rtl,
                ) {
                    LiveChannelChat(ready(), { events.add(it) })
                }
            }
        }

        val input = field()
        val send = compose.onNodeWithText("Send")
        val stop = compose.onNodeWithContentDescription("Stop connection")
        val draft = "Keep this draft"
        input.performTextInput(draft)
        input.assertIsFocused()
        send.assertIsEnabled()

        compose.runOnIdle { height.value = 96.dp }
        input.assertDoesNotExist()
        send.assertDoesNotExist()
        stop.assertIsDisplayed().assertIsEnabled().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
        assertEquals(stop.getUnclippedBoundsInRoot(), stop.getBoundsInRoot())

        compose.runOnIdle { height.value = 128.dp }
        input.assertIsDisplayed().assertIsNotFocused().assertTextContains(draft)
        send.assertIsDisplayed().assertIsEnabled()
        assertTrue(compose.runOnIdle { events.isEmpty() })
    }

    private fun field() = compose.onNodeWithContentDescription("Channel message")

    private val scope = LiveChatScope(LiveChatEpoch(1), LiveChatChannel(3))
    private val request = LiveChatRequestId(7)
    private val exchange = listOf(
        LiveChatMessage.Outgoing("Check one", LiveChatSendStatus.Pending),
        LiveChatMessage.VerifiedRemote("Reading you"),
    )

    private fun ready(at: LiveChatScope = scope, grant: LiveChatRequestId = request) = LiveChannelChatState(
        admittedScope = at,
        confirmedMuted = true,
        isolatedPairEnabled = true,
        conversation = LiveChatConversation(at, "Atrium", "Listener", "Peer", grant),
    )
}
