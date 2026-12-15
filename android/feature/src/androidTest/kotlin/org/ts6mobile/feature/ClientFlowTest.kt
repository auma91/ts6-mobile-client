package org.ts6mobile.feature

import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import org.junit.Assert.assertNull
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

        compose.onNodeWithText("Share").performClick()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Cancel").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Stop sharing").assertDoesNotExist()

        compose.onNodeWithText("Share").performClick()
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
        compose.onNodeWithText("Mira").performClick()
        compose.onNode(hasSetTextAction()).performTextInput("Bring the map")

        compose.onNode(expandCall).performClick()
        compose.onNodeWithContentDescription("Open channel chat").performClick()
        compose.onNodeWithText("Channel chat · Demo").assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithContentDescription("Minimize demo call").performClick()

        compose.onNodeWithText("Private chat · Demo").assertIsDisplayed()
        compose.onNodeWithText("Bring the map").assertIsDisplayed()
        compose.onNodeWithContentDescription("Mic off. Unmute demo microphone").assertIsDisplayed()
    }

    @Test
    fun adapterLabelsReachTheServerRailAndSheets() {
        val adapter = object : SessionAdapter by DemoSessionAdapter {
            override val serverName = "Ridgeline"
            override val serverChatGroup = "Commons"
            override val identity = Member("Avery", Portrait.River, "Guide")
            override val rooms = DemoSessionAdapter.rooms.map {
                if (it.group == DemoSessionAdapter.serverChatGroup) it.copy(group = serverChatGroup) else it
            }
            override val threads = DemoSessionAdapter.threads.map {
                if (it.id == ThreadId.Server) it.copy(title = "Hall announcements") else it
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
        compose.onNodeWithContentDescription("Add server").performClick()
        compose.onNodeWithText("Browse Ridgeline").performScrollTo().assertIsDisplayed()
        compose.onNodeWithContentDescription("Close Demo server").performClick()

        compose.onNodeWithContentDescription("Ridgeline server, demo online").performClick()
        compose.onNodeWithText("Ridgeline").assertIsDisplayed()
        compose.onNodeWithText("Hall announcements").performScrollTo().assertIsDisplayed()
        compose.onNodeWithContentDescription("Demo connection").performClick()
        compose.onNodeWithText("Ridgeline demo is online").assertIsDisplayed()
        compose.onNodeWithContentDescription("Close Demo connection").performClick()
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        compose.onNodeWithText("RIDGELINE · SAMPLE PROFILE").assertIsDisplayed()
    }

    @Test
    fun restrictedRoomAndOfflineServerExposeRecoverableStates() {
        compose.setContent { ClientApp() }
        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNodeWithText("Observatory").performScrollTo().performClick()
        compose.onNodeWithText("Join muted").performClick()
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
    fun inboxSearchAndComposerKeepTheSelectedConversation() {
        compose.setContent { ClientApp() }
        compose.onNode(hasSetTextAction()).performTextInput("Mir")
        compose.onNodeWithText("Jonah").assertDoesNotExist()
        compose.onNodeWithText("Mira").performClick()
        compose.onNodeWithText("Private chat · Demo").assertIsDisplayed()
        compose.onNode(hasSetTextAction()).performTextInput("Meet near the lodge")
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
    fun profilePreservesIdentityAcrossSearchableAppearanceSettings() {
        compose.setContent { ClientApp() }
        compose.onNodeWithContentDescription("Profile, Kai").performClick()
        compose.onNodeWithText("Identities").performClick()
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
        compose.onNodeWithText("Campfire").performClick()
        compose.onNodeWithText("Join muted").performClick()
    }

    private fun openShareConsent() {
        compose.onNodeWithText("Share").performClick()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Confirm demo share").assertIsDisplayed()
    }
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
