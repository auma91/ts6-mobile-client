package org.ts6mobile.feature

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imeAnimationTarget
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.union
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.InputModeManager
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.assertWidthIsAtLeast
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.junit4.ComposeTestRule
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.withKeyDown
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class ClientFlowTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun shareRequiresConsentAndStopRemainsAvailableInChat() {
        compose.setContent { ClientApp() }
        openCampfire()
        compose.onNodeWithText("Your mic is off").assertIsDisplayed()

        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Cancel").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Stop sharing").assertDoesNotExist()

        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Start demo share").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Open channel chat").performClick()

        compose.onNodeWithText("Channel chat · Demo").assertIsDisplayed()
        compose.onNodeWithContentDescription("Mic off. Unmute demo microphone").assertIsDisplayed()
        compose.onNodeWithContentDescription("Stop sharing").performClick()
        compose.onNodeWithContentDescription("Stop sharing").assertDoesNotExist()
        compose.onNodeWithContentDescription("Mic off. Unmute demo microphone").assertIsDisplayed()
    }

    @Test
    fun sharingLeavesRoomForMessagesSearchAndComposerAtLargeType() {
        val adapter = RecordingSession()
        val fontScale = mutableStateOf(1f)
        val viewport = mutableStateOf(640.dp)
        compose.setContent {
            // These constraints represent the area remaining after safe drawing and keyboard insets.
            Box(Modifier.size(320.dp, viewport.value).consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale.value)) {
                    ClientApp(adapter)
                }
            }
        }
        openCampfire()
        compose.openShareOptions()
        compose.onNodeWithText("One app").performScrollTo().performClick()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Start demo share").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Open channel chat").performClick()

        compose.runOnIdle { fontScale.value = 2f }
        val newestMessage = compose.onNodeWithText("Count me in!")
        newestMessage.assertIsDisplayed()
        assertEquals(newestMessage.getUnclippedBoundsInRoot(), newestMessage.getBoundsInRoot())
        val source = compose.onNodeWithText("Entire screen", useUnmergedTree = true)
        source.assertIsDisplayed()

        compose.runOnIdle { viewport.value = 200.dp }
        val send = compose.onNodeWithContentDescription("Send demo message")
        val stop = compose.onNodeWithContentDescription("Stop sharing")
        val mic = compose.onNodeWithContentDescription("Mic off. Unmute demo microphone")
        val leave = compose.onNodeWithContentDescription("Leave demo voice")
        for (control in listOf(send, stop, mic, leave)) {
            control.assertIsDisplayed().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
            assertEquals(control.getUnclippedBoundsInRoot(), control.getBoundsInRoot())
        }
        assertEquals(source.getUnclippedBoundsInRoot(), source.getBoundsInRoot())
        compose.onNodeWithText("Mic off", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").assertIsDisplayed()
        compose.onNode(composer).assertIsDisplayed().performTextInput("Bring a lantern")
        compose.onNodeWithContentDescription("Search this conversation").performClick()
        val chatSearch = hasTestTag(ChatSearchTag) and hasSetTextAction()
        compose.onNode(chatSearch).assertIsDisplayed().performTextInput("Count")
        compose.onNode(chatSearch and hasText("Count")).assertIsDisplayed()
        stop.assertIsDisplayed()
        compose.onNodeWithContentDescription("Close chat search").performClick()
        compose.onNode(composer and hasText("Bring a lantern")).assertIsDisplayed()
        send.assertIsEnabled()
        assertEquals("Send to Campfire", send.fetchSemanticsNode().config.getOrNull(SemanticsActions.OnClick)?.label)
        send.performTouchInput { click() }
        assertEquals("Bring a lantern", compose.runOnIdle { adapter.state?.sent?.values?.single()?.single()?.body })
        compose.runOnIdle { viewport.value = 256.dp }
        stop.performClick()
        stop.assertDoesNotExist()
        mic.assertIsDisplayed()
    }

    @Test
    fun leavingFromTinyChannelChatEndsSharingAndMicAndKeepsTheUnsentDraft() {
        val adapter = RecordingSession()
        val viewport = mutableStateOf(640.dp)
        val fontScale = mutableStateOf(1f)
        compose.setContent {
            Box(
                Modifier.size(320.dp, viewport.value).testTag("chat-viewport")
                    .consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime)),
            ) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale.value)) {
                    ClientApp(adapter)
                }
            }
        }
        openCampfire()
        compose.onNodeWithText("Unmute").performClick()
        compose.onNodeWithText("Allow demo microphone").performClick()
        compose.onNodeWithText("Done").performScrollTo().performClick()
        compose.onNodeWithText("Unmute").performClick()
        compose.openShareOptions()
        compose.onNodeWithText("One app").performScrollTo().performClick()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Start demo share").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Open channel chat").performClick()

        compose.runOnIdle {
            fontScale.value = 2f
            viewport.value = 128.dp
        }
        val leave = compose.onNodeWithContentDescription("Leave demo voice")
        val stop = compose.onNodeWithContentDescription("Stop sharing")
        val mic = compose.onNodeWithContentDescription("Mic on. Mute demo microphone")
        val controlBounds = listOf(mic, stop, leave).map { control ->
            control.assertIsDisplayed().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
            control.getBoundsInRoot().also { assertEquals(control.getUnclippedBoundsInRoot(), it) }
        }.sortedBy { it.left }
        controlBounds.zipWithNext().forEach { (left, right) -> assertTrue(left.right <= right.left) }
        val field = compose.onNode(composer).assertIsDisplayed()
        val send = compose.onNodeWithContentDescription("Send demo message").assertIsDisplayed().assertHeightIsAtLeast(48.dp)
        val source = compose.onNodeWithText("Entire screen", useUnmergedTree = true).assertIsDisplayed()
        assertEquals(source.getUnclippedBoundsInRoot(), source.getBoundsInRoot())
        val audio = compose.onNodeWithText("Audio off", useUnmergedTree = true).assertIsDisplayed()
        assertEquals(audio.getUnclippedBoundsInRoot(), audio.getBoundsInRoot())
        val pane = compose.onNode(hasTestTag("chat-viewport")).getBoundsInRoot()
        val fieldBounds = field.getBoundsInRoot()
        assertEquals(field.getUnclippedBoundsInRoot(), fieldBounds)
        assertTrue(fieldBounds.top >= controlBounds.maxOf { it.bottom })
        assertTrue(fieldBounds.bottom <= pane.bottom)
        assertTrue(send.getUnclippedBoundsInRoot().bottom <= pane.bottom)
        field.performTextInput("Keep this draft")

        leave.performTouchInput { click() }

        stop.assertDoesNotExist()
        mic.assertDoesNotExist()
        leave.assertDoesNotExist()
        compose.onNode(composer and hasText("Keep this draft")).assertIsDisplayed().assertIsNotFocused()
        send.assertIsNotEnabled()
        compose.runOnIdle {
            val state = requireNotNull(adapter.state)
            assertNull(state.call)
            assertNull(state.consent)
            assertTrue(state.sent.isEmpty())
        }
        compose.runOnIdle { viewport.value = 640.dp }
        // The real keyboard can still be resizing the window outside Compose's clock.
        compose.waitUntil(timeoutMillis = 5_000) {
            compose.onNodeWithText("Campfire").isDisplayed() &&
                compose.onNodeWithText(Outcome.RoomRequired.message).isDisplayed()
        }
        compose.onNodeWithText("Campfire").assertIsDisplayed()
        compose.onNodeWithText(Outcome.RoomRequired.message).assertIsDisplayed()
    }

    @Test
    fun tinyUnjoinedChannelChatJumpsToTheNewestMessageAndKeepsTheNoticeReachable() {
        val viewport = mutableStateOf(640.dp)
        val fontScale = mutableStateOf(1f)
        compose.setContent {
            Box(Modifier.size(320.dp, viewport.value).consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale.value)) {
                    ClientApp()
                }
            }
        }
        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNodeWithText("Campfire").performScrollTo().performClick()
        compose.onNodeWithText("Open channel chat").performScrollTo().performClick()

        compose.runOnIdle {
            fontScale.value = 2f
            viewport.value = 120.dp
        }
        val notice = Outcome.RoomRequired.message
        compose.onNode(composer and SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, notice))
            .assertIsDisplayed()
        compose.onNodeWithContentDescription("Send demo message").assertIsNotEnabled()

        val newest = compose.onNodeWithText("Count me in!")
        val messageList = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        messageList.performScrollToIndex(3)
        assertTrue(!newest.isDisplayed())

        val jump = compose.onNodeWithContentDescription("Jump to latest")
        jump.assertIsDisplayed().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
        assertEquals(jump.getUnclippedBoundsInRoot(), jump.getBoundsInRoot())
        jump.performClick()
        newest.assertIsDisplayed()
        jump.assertDoesNotExist()

        compose.onNodeWithText(notice).performScrollTo().assertIsDisplayed()
    }

    @Test
    fun compactInboxShowsDeviceAudioWhileSharing() {
        val height = mutableStateOf(512.dp)
        compose.setContent {
            TestViewport(600.dp, height.value) { ClientApp() }
        }
        openCampfire()
        compose.openShareOptions()
        compose.onNodeWithText("Device audio").performScrollTo().performClick()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Start demo share").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Minimize demo call").performClick()
        compose.onNodeWithContentDescription("Messages").performClick()
        val audio = compose.onNodeWithText("Audio on", useUnmergedTree = true)
        compose.runOnIdle { height.value = 220.dp }
        audio.assertIsDisplayed()
        compose.runOnIdle { height.value = 144.dp }
        compose.onNode(hasTestTag(InboxSearchTag) and hasSetTextAction()).performTextInput("Mir")
        audio.assertIsDisplayed()
        assertEquals(audio.getUnclippedBoundsInRoot(), audio.getBoundsInRoot())
        compose.onNodeWithContentDescription("Stop sharing").assertIsDisplayed().performClick()
        audio.assertDoesNotExist()
    }

    @Test
    fun conversationSearchShowsMatchesAboveTheLandscapeKeyboard() {
        val height = mutableStateOf(304.dp)
        compose.setContent {
            TestViewport(600.dp, height.value) { ClientApp() }
        }
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Search this conversation").performClick()
        val search = compose.onNode(hasTestTag(ChatSearchTag) and hasSetTextAction())
        search.performTextInput("hike")
        val destination = compose.onNode(hasText("Mira") and SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading))
        compose.runOnIdle { height.value = 160.dp }
        destination.assertIsDisplayed()
        search.assertIsFocused().assertTextContains("hike")
        compose.onNodeWithText("Same group for the next hike?").assertIsDisplayed()
        compose.runOnIdle { height.value = 92.dp }
        compose.onNode(hasText("Mira") and SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading), useUnmergedTree = true)
            .assertIsDisplayed()
        search.assertIsFocused().assertTextContains("hike")
        compose.onNodeWithText("Same group for the next hike?").assertIsDisplayed()
        search.performKeyInput { pressKey(Key.Escape) }
        compose.onNode(composer).assertIsFocused()
    }

    @Test
    fun compactSplitKeepsChannelAndChatSearchResultsReachableDuringACall() {
        val height = mutableStateOf(580.dp)
        compose.setContent {
            TestViewport(800.dp, height.value) { ClientApp() }
        }
        openCampfire()
        compose.onNodeWithContentDescription("Open channel chat").performClick()
        compose.onNodeWithContentDescription("Search this conversation").performClick()
        val search = compose.onNode(hasTestTag(ChatSearchTag) and hasSetTextAction())
        search.performTextInput("Count")
        compose.runOnIdle { height.value = 100.dp }
        search.assertIsFocused().assertTextContains("Count")
        compose.onNodeWithText("Count me in!").assertIsDisplayed()
        val treeSearch = compose.onNode(hasContentDescription("Search server") and hasSetTextAction())
        treeSearch.performTextInput("Camp")
        treeSearch.assertIsFocused().assertTextContains("Camp")
        compose.onNode(hasText("Campfire") and SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "Current demo voice room"))
            .performScrollTo().assertIsDisplayed()
        compose.onNodeWithContentDescription("Leave demo voice").assertIsDisplayed()
    }

    @Test
    fun tinyPrivateChatKeepsTheRecipientVisibleWhileSendingDuringAShare() {
        val adapter = RecordingSession()
        val viewport = mutableStateOf(640.dp)
        val fontScale = mutableStateOf(1f)
        compose.setContent {
            // The test viewport already excludes safe drawing and keyboard insets.
            Box(Modifier.size(320.dp, viewport.value).consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale.value)) {
                    ClientApp(adapter)
                }
            }
        }
        openCampfire()
        openShareConsent()
        compose.onNodeWithText("Start demo share").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Minimize demo call").performClick()
        compose.onNodeWithContentDescription("Messages").performClick()
        compose.onNodeWithText("Mira").performScrollTo().performClick()

        val send = compose.onNodeWithContentDescription("Send demo message")
        val mic = compose.onNodeWithContentDescription("Mic off. Unmute demo microphone")
        val stop = compose.onNodeWithContentDescription("Stop sharing")
        compose.runOnIdle {
            // Leave an inline editor and a scrollable list beneath the compact call strip.
            fontScale.value = 2f
            viewport.value = 174.dp
        }
        compose.onNode(hasText("Mira") and SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading)).assertDoesNotExist()
        val messageList = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        messageList.performScrollToIndex(3)
        val jump = compose.onNodeWithContentDescription("Jump to latest")
        val back = compose.onNodeWithContentDescription("Back")
        for (control in listOf(jump, compose.onNode(composer), send, back, mic, stop)) {
            control.assertIsDisplayed().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
            assertEquals(control.getUnclippedBoundsInRoot(), control.getBoundsInRoot())
        }
        jump.performClick()
        jump.assertDoesNotExist()
        compose.onNodeWithText("Count me in!").assertIsDisplayed()

        compose.runOnIdle {
            fontScale.value = 2f
            viewport.value = 128.dp
        }
        val recipient = compose.onNodeWithText("Mira", useUnmergedTree = true)
        send.assertIsNotEnabled()
        recipient.assertIsDisplayed()

        val message = "See you soon"
        compose.onNode(composer).assertIsDisplayed().performTextInput(message)

        val draft = compose.onNode(composer and hasText(message)).assertIsDisplayed()
        val leave = compose.onNodeWithContentDescription("Leave demo voice")
        for (control in listOf(send, mic, stop, leave)) {
            control.assertIsDisplayed().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
            assertEquals(control.getUnclippedBoundsInRoot(), control.getBoundsInRoot())
        }
        assertEquals(draft.getUnclippedBoundsInRoot(), draft.getBoundsInRoot())
        assertTrue(draft.getBoundsInRoot().top >= listOf(mic, stop, leave).maxOf { it.getBoundsInRoot().bottom })
        send.assertIsEnabled()
        assertEquals("Send to Mira", send.fetchSemanticsNode().config.getOrNull(SemanticsActions.OnClick)?.label)
        val recipientBounds = recipient.assertIsDisplayed().getBoundsInRoot()
        val sendBounds = send.getBoundsInRoot()
        assertEquals(recipient.getUnclippedBoundsInRoot(), recipientBounds)
        assertTrue(recipientBounds.left >= sendBounds.left && recipientBounds.right <= sendBounds.right)
        assertTrue(recipientBounds.top >= sendBounds.top && recipientBounds.bottom <= sendBounds.bottom)

        send.performTouchInput { click() }

        compose.runOnIdle {
            val state = requireNotNull(adapter.state)
            assertEquals(setOf(DemoThreadIds.Mira), state.sent.keys)
            assertEquals(message, state.sent.getValue(DemoThreadIds.Mira).single().body)
            assertEquals(DemoRoomIds.Campfire, state.call?.room)
        }
        stop.assertIsDisplayed()
    }

    @Test
    fun expandingCallFromConsentSheetInvalidatesThePendingRequest() {
        val adapter = RecordingSession()
        compose.setContent { ClientApp(adapter) }
        openCampfire()
        openShareConsent()
        val staleConsent = compose.runOnIdle { requireNotNull(adapter.state?.consent) }

        compose.onNode(expandCall).performClick()

        compose.onNodeWithText("Confirm demo share").assertDoesNotExist()
        compose.onNodeWithText("Your mic is off").assertIsDisplayed()
        compose.runOnIdle {
            val state = requireNotNull(adapter.state)
            assertNull(state.consent)
            assertNull(DemoSessionAdapter.submit(state, Intent.ConfirmShare(staleConsent.id)).call?.share)
        }
    }

    @Test
    fun returningFromChannelChatRestoresPrivateChatAndItsDraft() {
        compose.setContent { ClientApp() }
        openCampfire()
        compose.onNodeWithContentDescription("Minimize demo call").performClick()
        compose.onNodeWithContentDescription("Messages").performClick()
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        compose.onNode(composer).assertIsDisplayed().performTextInput("Bring the map")

        compose.onNode(expandCall).performClick()
        compose.onNodeWithContentDescription("Open channel chat").performClick()
        compose.onNodeWithText("Channel chat · Demo").assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithContentDescription("Minimize demo call").performClick()

        compose.onNodeWithText("Private chat · Demo").assertIsDisplayed()
        compose.onNode(composer and hasText("Bring the map")).assertIsDisplayed()
        compose.onNodeWithContentDescription("Mic off. Unmute demo microphone").assertIsDisplayed()
    }

    @Test
    fun adapterLabelsReachTheServerRailAndSheets() {
        val summit = RoomId("ridgeline/901")
        val summitThread = ThreadId("ridgeline/channel/901")
        val announcements = ThreadId("ridgeline/announcements")
        var sentTo: ThreadId? = null
        val adapter = object : SessionAdapter by DemoSessionAdapter {
            override val serverName = "Ridgeline"
            override val serverChatGroup = "Commons"
            override val serverThread = announcements
            override val identity = Member("Avery", Portrait.River, "Guide")
            override val rooms = DemoSessionAdapter.rooms + Room(summit, "Summit", "Hangouts", summitThread, emptyList())
            override val threads = DemoSessionAdapter.threads.map {
                if (it.id == DemoSessionAdapter.serverThread) it.copy(id = announcements, title = "Hall announcements") else it
            } + Thread(summitThread, "Summit", "Channel chat")

            override fun submit(state: SessionState, intent: Intent): SessionState {
                if (intent is Intent.Join && intent.room == summit) return state.copy(call = Call(summit))
                if (intent is Intent.Send) sentTo = intent.thread
                return DemoSessionAdapter.submit(state, intent)
            }

            override fun messages(state: SessionState, thread: ThreadId): List<Message> = when (thread) {
                announcements -> listOf(Message("notice-1", identity, "9:00", "Meet at the summit."))
                else -> DemoSessionAdapter.messages(state, thread)
            }
        }
        compose.setContent { ClientApp(adapter) }
        compose.onNodeWithText("Local demo").assertIsDisplayed()
        compose.onNodeWithContentDescription("Profile, Avery").performClick()
        compose.onNodeWithText("Local demo").assertIsDisplayed()
        compose.onNodeWithText("Avery · Guide").performScrollTo().assertIsDisplayed()
        compose.onNodeWithContentDescription("Settings").performClick()
        compose.onNodeWithText("Local demo").assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithContentDescription("Add server").performScrollTo().performClick()
        compose.onNodeWithText("Browse Ridgeline").performScrollTo().assertIsDisplayed()
        compose.onNodeWithContentDescription("Close Demo server").performClick()

        compose.onNodeWithContentDescription("Ridgeline server, demo online").performClick()
        compose.onNodeWithText("Ridgeline").assertIsDisplayed()
        compose.onNodeWithText("Hall announcements").performScrollTo().performClick()
        compose.onNodeWithText("Meet at the summit.").assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithContentDescription("Demo connection").performClick()
        compose.onNodeWithText("Ridgeline demo is online").assertIsDisplayed()
        compose.onNodeWithContentDescription("Close Demo connection").performClick()
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        compose.onNodeWithText("RIDGELINE · SAMPLE PROFILE").assertIsDisplayed()
        compose.onNodeWithContentDescription("Close Mira").performClick()

        compose.onNodeWithText("Summit").performScrollTo().performClick()
        compose.onNodeWithText("Join muted").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Open channel chat").performClick()
        compose.onNode(composer).assertIsDisplayed().performTextInput("Found the trailhead")
        compose.onNodeWithContentDescription("Send demo message").performClick()
        assertEquals(summitThread, compose.runOnIdle { sentTo })
    }

    @Test
    fun restrictedRoomAndOfflineServerExposeRecoverableStates() {
        compose.setContent { ClientApp() }
        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNodeWithText("Observatory").performScrollTo().performClick()
        compose.onNodeWithText("Join muted").performScrollTo().performClick()
        compose.onNodeWithText("Access denied. This room is restricted to organizers.").assertIsDisplayed()
        compose.onNodeWithContentDescription("Close Observatory").performClick()

        compose.onNodeWithContentDescription("Demo connection").performClick()
        compose.onNodeWithText("Simulate connection loss").performClick()
        compose.onNodeWithText("Northstar demo is offline").assertIsDisplayed()
        compose.onNodeWithText("Reconnect demo server").performClick()
        compose.onNodeWithText("Northstar demo is online").assertIsDisplayed()
    }

    @Test
    fun grantingMicrophonePermissionKeepsTheCallMutedUntilExplicitUnmute() {
        compose.setContent { ClientApp() }
        openCampfire()
        compose.onNodeWithText("Unmute").performClick()
        compose.onNodeWithText("Demo microphone permission is off. You can still listen.").assertIsDisplayed()
        compose.onNodeWithText("Allow demo microphone").performClick()
        compose.onNodeWithText("Done").performScrollTo().performClick()
        compose.onNodeWithText("Your mic is off").assertIsDisplayed()
        compose.onNodeWithText("Unmute").performClick()
        compose.onNodeWithText("Demo mic is on").assertIsDisplayed()
    }

    @Test
    fun hardwareKeyboardMovesBetweenDraftSendAndSearch() {
        val adapter = RecordingSession()
        lateinit var mode: InputModeManager
        compose.setContent {
            mode = LocalInputModeManager.current
            ClientApp(adapter)
        }
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        val input = compose.onNode(composer)
        val send = compose.onNodeWithContentDescription("Send demo message", substring = true)
        val search = compose.onNode(hasTestTag(ChatSearchTag) and hasSetTextAction())
        input.performClick().performTextInput("Saturday")
        compose.waitUntil(timeoutMillis = 5_000) { send.isDisplayed() }
        // Compose key injection does not switch the window out of touch mode.
        compose.runOnIdle { assertTrue(mode.requestInputMode(InputMode.Keyboard)) }
        input.performKeyInput { pressKey(Key.Tab) }
        send.assertIsFocused().performKeyInput {
            withKeyDown(Key.ShiftLeft) { pressKey(Key.Tab) }
        }
        input.assertIsFocused().assertTextContains("Saturday").performKeyInput {
            withKeyDown(Key.CtrlLeft) { pressKey(Key.F) }
        }
        compose.waitUntil(timeoutMillis = 5_000) { search.isDisplayed() }
        search.assertIsFocused().performTextInput("Camp")
        search.performKeyInput { pressKey(Key.Escape) }
        search.assertDoesNotExist()
        // Keep the full sequence keyboard-only, including a second search.
        input.assertIsFocused().assertTextContains("Saturday").performKeyInput {
            withKeyDown(Key.CtrlLeft) { pressKey(Key.F) }
        }
        search.assertIsFocused().assertTextContains("").performKeyInput { pressKey(Key.Escape) }
        search.assertDoesNotExist()
        input.assertIsFocused().assertTextContains("Saturday").performKeyInput { pressKey(Key.Tab) }
        send.assertIsFocused().performKeyInput { pressKey(Key.Enter) }
        compose.runOnIdle {
            val sent = requireNotNull(adapter.state).sent
            assertEquals(setOf(DemoThreadIds.Mira), sent.keys)
            assertEquals("Saturday", sent.getValue(DemoThreadIds.Mira).single().body)
        }
        send.assertIsNotEnabled()
        compose.onNode(composer and hasText("Saturday")).assertDoesNotExist()
    }

    @Test
    fun sendRetainsKeyboardFocusWhenTheRecipientMovesIntoTheEditor() {
        val height = mutableStateOf(304.dp)
        lateinit var mode: InputModeManager
        compose.setContent {
            mode = LocalInputModeManager.current
            Box(Modifier.size(320.dp, height.value).consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale = 1f)) {
                    ClientApp()
                }
            }
        }
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        val input = compose.onNode(composer)
        val send = compose.onNodeWithContentDescription("Send demo message")
        input.performTextInput("See you there")
        compose.runOnIdle { assertTrue(mode.requestInputMode(InputMode.Keyboard)) }
        input.performKeyInput { pressKey(Key.Tab) }
        send.assertIsFocused()
        compose.runOnIdle { height.value = 96.dp }
        send.assertIsFocused().assertIsEnabled().assertTextContains("Mira")
        compose.runOnIdle { height.value = 304.dp }
        send.assertIsFocused().performKeyInput { withKeyDown(Key.ShiftLeft) { pressKey(Key.Tab) } }
        input.assertIsFocused().assertTextContains("See you there")
    }

    @OptIn(ExperimentalLayoutApi::class)
    @Test
    fun inboxSearchAndComposerKeepTheSelectedConversation() {
        lateinit var keyboardOpen: () -> Boolean
        compose.setContent {
            val ime = WindowInsets.ime
            val target = WindowInsets.imeAnimationTarget
            val density = LocalDensity.current
            SideEffect {
                keyboardOpen = { ime.getBottom(density) > 0 && ime.getBottom(density) == target.getBottom(density) }
            }
            ClientApp()
        }
        fun waitForKeyboard() {
            // IME animation runs on the device clock and can move a tap after Compose idles.
            compose.waitUntil(timeoutMillis = 5_000) { compose.runOnUiThread { keyboardOpen() } }
        }
        compose.onNode(hasTestTag(InboxSearchTag) and hasSetTextAction()).performClick().performTextInput("Mir")
        waitForKeyboard()
        compose.onNodeWithText("Jonah").assertDoesNotExist()
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        // The search keyboard can still obscure the header while the window resizes.
        val recipient = compose.onNode(hasText("Mira") and SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading))
        compose.waitUntil(timeoutMillis = 5_000) { recipient.isDisplayed() }
        recipient.assertIsDisplayed()
        compose.onNode(composer).assertIsDisplayed().performClick().performTextInput("Meet near the lodge")
        waitForKeyboard()
        compose.onNodeWithContentDescription("Send demo message").performClick()
        // IME resizing runs on the device clock, outside Compose's test clock.
        compose.waitUntil(timeoutMillis = 5_000) {
            compose.onNodeWithText("Meet near the lodge").isDisplayed() &&
                compose.onNodeWithText("Saved in demo · Now").isDisplayed()
        }
        compose.onNodeWithText("Meet near the lodge").assertIsDisplayed()
        compose.onNodeWithText("Saved in demo · Now").assertIsDisplayed()
    }

    @Test
    fun unreadDividerStaysWithTheSameMessageUntilTheConversationIsReopened() {
        val adapter = RecordingSession()
        val viewport = mutableStateOf(640.dp)
        compose.setContent {
            Box(Modifier.size(320.dp, viewport.value).consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale = 1f)) {
                    ClientApp(adapter)
                }
            }
        }
        val divider = compose.onNode(hasText("Unread messages") and SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading))
        val firstUnread = compose.onNodeWithText("Same group for the next hike?")
        val alreadyRead = compose.onNodeWithText("I have the trail map.")
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        compose.runOnIdle { assertTrue(DemoThreadIds.Mira in requireNotNull(adapter.state).read) }
        // A short host window can leave the oldest message outside the lazy list.
        val history = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        history.performScrollToIndex(3)
        assertTrue(alreadyRead.getUnclippedBoundsInRoot().bottom < divider.getUnclippedBoundsInRoot().top)
        assertTrue(divider.getUnclippedBoundsInRoot().bottom < firstUnread.getUnclippedBoundsInRoot().top)

        history.performScrollToIndex(0)
        val reply = compose.onNodeWithText("I'll bring a compass.")
        compose.onNode(composer).performTextInput("I'll bring a compass.")
        compose.onNodeWithContentDescription("Send demo message").performClick()
        reply.assertIsDisplayed()
        history.performScrollToIndex(3)
        assertTrue(divider.getUnclippedBoundsInRoot().bottom < firstUnread.getUnclippedBoundsInRoot().top)

        compose.runOnIdle { viewport.value = 304.dp }
        compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex)).performScrollToIndex(3)
        compose.onNodeWithContentDescription("Jump to latest").performClick()
        reply.assertIsDisplayed()

        compose.runOnIdle { viewport.value = 120.dp }
        compose.onNode(composer).assertIsDisplayed().performTextInput("Keep this draft")
        compose.runOnIdle { viewport.value = 640.dp }
        history.performScrollToIndex(3)
        assertTrue(divider.getUnclippedBoundsInRoot().bottom < firstUnread.getUnclippedBoundsInRoot().top)

        compose.onNodeWithContentDescription("Search this conversation").performClick()
        compose.onNode(hasTestTag(ChatSearchTag) and hasSetTextAction()).performTextInput("Same group")
        firstUnread.assertIsDisplayed()
        compose.onNodeWithText("Unread messages").assertDoesNotExist()
        compose.onNodeWithContentDescription("Close chat search").performClick()
        divider.assertIsDisplayed()
        compose.onNode(composer).assertTextContains("Keep this draft")

        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithText("Jonah").performClick()
        compose.onNodeWithText("West ridge?").assertIsDisplayed()
        compose.onNodeWithText("Unread messages").assertDoesNotExist()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        compose.onNode(composer).assertTextContains("Keep this draft")
        compose.onNodeWithText("Unread messages").assertDoesNotExist()
    }

    @Test
    fun incompleteHistoryOnlyMarksAnAvailableUnreadMessageAndKeepsTheUnreadCount() {
        val visibleUnreadIds = mutableStateOf(emptySet<String>())
        val adapter = object : SessionAdapter by DemoSessionAdapter {
            override fun messages(state: SessionState, thread: ThreadId): List<Message> {
                val messages = DemoSessionAdapter.messages(state, thread)
                if (thread != DemoThreadIds.Mira) return messages
                return messages.filter { !it.isUnreadIncoming || it.id in visibleUnreadIds.value }
            }
        }
        compose.setContent { ClientApp(adapter) }
        val mira = compose.onNode(hasText("Mira") and SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "2 unread"))
        val divider = compose.onNodeWithText("Unread messages")
        val availableUnread = compose.onNodeWithText("Count me in!")

        mira.performClick()
        compose.onNodeWithText("We’re meeting in Campfire.").assertIsDisplayed()
        availableUnread.assertDoesNotExist()
        divider.assertDoesNotExist()

        compose.runOnIdle { visibleUnreadIds.value = setOf("mira-3") }
        // A late arrival can leave the reader anchored to the previous message.
        val jumpToLatest = compose.onNode(hasContentDescription("Jump to latest") or hasText("Jump to latest"))
        if (jumpToLatest.isDisplayed()) jumpToLatest.performClick()
        availableUnread.assertIsDisplayed()
        divider.assertIsDisplayed()
        assertTrue(divider.getUnclippedBoundsInRoot().bottom < availableUnread.getUnclippedBoundsInRoot().top)
        compose.onNodeWithContentDescription("Back").performClick()
        mira.assertIsDisplayed()
        compose.runOnIdle { visibleUnreadIds.value = setOf("mira-1", "mira-3") }
        mira.assertIsDisplayed()
    }

    @Test
    fun delayedUnreadHistoryClearsTheBadgeOnceWhenTheVisitReceivesBothMessages() {
        val visibleUnreadIds = mutableStateOf(emptySet<String>())
        val readThreads = mutableListOf<ThreadId>()
        val adapter = object : SessionAdapter by DemoSessionAdapter {
            override fun messages(state: SessionState, thread: ThreadId): List<Message> {
                val messages = DemoSessionAdapter.messages(state, thread)
                if (thread != DemoThreadIds.Mira) return messages
                return messages.filter { !it.isUnreadIncoming || it.id in visibleUnreadIds.value }
            }

            override fun submit(state: SessionState, intent: Intent): SessionState {
                if (intent is Intent.Read) readThreads += intent.thread
                return DemoSessionAdapter.submit(state, intent)
            }
        }
        compose.setContent {
            Box(Modifier.size(320.dp, 640.dp).consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale = 1f)) {
                    ClientApp(adapter)
                }
            }
        }
        val mira = compose.onNodeWithText("Mira")
        val unreadMira = compose.onNode(hasText("Mira") and SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "2 unread"))
        val divider = compose.onNodeWithText("Unread messages")
        val lateUnread = compose.onNodeWithText("Count me in!")
        val olderUnread = compose.onNodeWithText("Same group for the next hike?")
        val jump = compose.onNode(hasContentDescription("Jump to latest") or hasText("Jump to latest"))

        unreadMira.performClick()
        divider.assertDoesNotExist()
        lateUnread.assertDoesNotExist()
        olderUnread.assertDoesNotExist()
        compose.runOnIdle { assertTrue(readThreads.isEmpty()) }

        compose.runOnIdle { visibleUnreadIds.value = setOf("mira-3") }
        if (jump.isDisplayed()) jump.performClick()
        lateUnread.assertIsDisplayed()
        divider.assertIsDisplayed()
        olderUnread.assertDoesNotExist()
        compose.runOnIdle { assertTrue(readThreads.isEmpty()) }

        compose.runOnIdle { visibleUnreadIds.value = setOf("mira-1", "mira-3") }
        olderUnread.assertIsDisplayed()
        assertTrue(divider.getUnclippedBoundsInRoot().bottom < lateUnread.getUnclippedBoundsInRoot().top)
        assertTrue(olderUnread.getUnclippedBoundsInRoot().bottom < divider.getUnclippedBoundsInRoot().top)
        compose.runOnIdle { assertEquals(listOf(DemoThreadIds.Mira), readThreads) }

        compose.onNodeWithContentDescription("Back").performClick()
        mira.assertIsDisplayed()
        unreadMira.assertDoesNotExist()
        mira.performClick()
        lateUnread.assertIsDisplayed()
        divider.assertDoesNotExist()
        compose.runOnIdle { assertEquals(listOf(DemoThreadIds.Mira), readThreads) }
    }

    @Test
    fun profilePreservesIdentityAcrossSearchableAppearanceSettings() {
        compose.setContent { ClientApp() }
        compose.onNodeWithContentDescription("Profile, Kai").performClick()
        compose.onNodeWithText("Identities").performScrollTo().performClick()
        compose.onNodeWithText("Northstar · Sample channel operator").performScrollTo().assertIsDisplayed()
        compose.onNodeWithContentDescription("Settings").performClick()
        compose.onNodeWithText("Find a setting").performTextInput("appearance")
        compose.onNodeWithText("Microphone").assertDoesNotExist()
        compose.onNodeWithText("Dark").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithText("Northstar · Sample channel operator").performScrollTo().assertIsDisplayed()
    }

    private fun openCampfire() {
        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNodeWithText("Campfire").performScrollTo().performClick()
        compose.onNodeWithText("Join muted").performScrollTo().performClick()
    }

    private fun openShareConsent() {
        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Confirm demo share").assertIsDisplayed()
    }
}

internal val composer = hasTestTag(ComposerTag) and hasSetTextAction()

// These logical panes already exclude the keyboard and system bars. Fit the
// whole pane on the host so a narrow device cannot silently skip a breakpoint.
@Composable
internal fun TestViewport(width: Dp, height: Dp, fontScale: Float = 1.5f, content: @Composable () -> Unit) {
    BoxWithConstraints(Modifier.consumeWindowInsets(WindowInsets.safeDrawing.union(WindowInsets.ime))) {
        val scale = minOf(1f, constraints.maxWidth / width.value, constraints.maxHeight / height.value)
        val density = Density(scale, fontScale)
        CompositionLocalProvider(LocalDensity provides density) {
            Box(
                Modifier.size(width, height).onSizeChanged { measured ->
                    assertEquals(with(density) { width.roundToPx() }, measured.width)
                    assertEquals(with(density) { height.roundToPx() }, measured.height)
                },
            ) { content() }
        }
    }
}

internal fun ComposeTestRule.openShareOptions() {
    onNodeWithText("Share").assertIsDisplayed().performClick()
    // A modal sheet has its own window, whose attachment can outlast Compose idleness.
    waitUntil(timeoutMillis = 5_000) { onNodeWithText("Share screen").isDisplayed() }
}

internal val expandCall = SemanticsMatcher("expand demo call") {
    it.config.getOrNull(SemanticsActions.OnClick)?.label == "Expand demo call"
}

internal class RecordingSession : SessionAdapter by DemoSessionAdapter {
    var state: SessionState? = null
        private set

    override fun submit(state: SessionState, intent: Intent): SessionState =
        DemoSessionAdapter.submit(state, intent).also { this.state = it }
}
