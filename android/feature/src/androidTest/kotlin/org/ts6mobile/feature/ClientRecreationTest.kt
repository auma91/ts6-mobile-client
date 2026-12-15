package org.ts6mobile.feature

import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.lifecycle.Lifecycle
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test

class ClientRecreationTest {
    @get:Rule
    val compose = createAndroidComposeRule<ComponentActivity>()
    private var readImeBottom: (() -> Int)? = null

    @Test
    fun activityRecreationRetainsTheCallDraftAndPreferencesButDropsPendingConsent() {
        val adapter = RecordingSession()
        val scenario = compose.activityRule.scenario
        val content: @Composable () -> Unit = { TestClient(adapter) }
        scenario.onActivity { it.setContent(content = content) }

        compose.onNodeWithContentDescription("Profile, Kai").performClick()
        compose.onNodeWithContentDescription("Settings").performClick()
        compose.onNodeWithText("Find a setting").performTextInput("appearance")
        compose.onNodeWithText("Dark").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithContentDescription("Back").performClick()

        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNodeWithText("Campfire").performClick()
        compose.onNodeWithText("Join muted").performClick()
        compose.onNodeWithContentDescription("Minimize demo call").performClick()
        compose.onNodeWithContentDescription("Messages").performClick()
        compose.onNodeWithText("Mira").performClick()
        val draft = compose.onNode(composer and hasText("Keep the lantern ready"))
        compose.onNode(composer).assertIsDisplayed().performTextInput("Keep the lantern ready")
        draft.assertIsDisplayed()
        compose.onNode(expandCall).performClick()
        waitForImeToClose()
        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        val staleConsent = compose.runOnIdle { requireNotNull(adapter.state?.consent) }

        scenario.recreate()
        scenario.onActivity { it.setContent(content = content) }

        compose.onNodeWithText("Confirm demo share").assertDoesNotExist()
        compose.onNodeWithContentDescription("Stop sharing").assertDoesNotExist()
        compose.onNodeWithText("Your mic is off").assertIsDisplayed()
        compose.runOnIdle {
            val state = requireNotNull(adapter.state)
            assertNull(state.consent)
            assertNull(DemoSessionAdapter.submit(state, Intent.ConfirmShare(staleConsent.id)).call?.share)
        }
        compose.onNodeWithContentDescription("Minimize demo call").performClick()
        compose.onNodeWithText("Private chat · Demo").assertIsDisplayed()
        draft.assertIsDisplayed()
        compose.onNodeWithContentDescription("Mic off. Unmute demo microphone").assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNode(
            hasText("Campfire") and SemanticsMatcher.expectValue(SemanticsProperties.Selected, true),
        ).performScrollTo().assertIsDisplayed()
        compose.onNodeWithContentDescription("Profile, Kai").performClick()
        compose.onNodeWithContentDescription("Settings").performClick()
        compose.onNodeWithText("Find a setting").performTextInput("appearance")
        compose.onNode(
            hasText("Dark") and SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.RadioButton),
        ).performScrollTo().assertIsDisplayed().assertIsSelected()
    }

    @Test
    fun stoppingTheActivityClearsShareAndMicAndDismissesPendingConsent() {
        val adapter = RecordingSession()
        val scenario = compose.activityRule.scenario
        scenario.onActivity { it.setContent { TestClient(adapter) } }
        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNodeWithText("Campfire").performClick()
        compose.onNodeWithText("Join muted").performClick()
        compose.onNodeWithText("Unmute").performClick()
        compose.onNodeWithText("Allow demo microphone").performClick()
        compose.onNodeWithText("Done").performScrollTo().performClick()
        compose.onNodeWithText("Unmute").performClick()
        compose.onNodeWithText("Demo mic is on").assertIsDisplayed()

        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        val consent = compose.runOnIdle { requireNotNull(adapter.state?.consent) }

        scenario.moveToState(Lifecycle.State.CREATED).moveToState(Lifecycle.State.RESUMED)
        compose.onNodeWithText("Confirm demo share").assertDoesNotExist()
        compose.onNodeWithText("Your mic is off").assertIsDisplayed()
        compose.runOnIdle {
            val state = requireNotNull(adapter.state)
            assertEquals(Call(consent.room), state.call)
            assertNull(state.consent)
            assertNull(DemoSessionAdapter.submit(state, Intent.ConfirmShare(consent.id)).call?.share)
        }

        // The same call can start a share again after fresh consent.
        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Start demo share").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Stop sharing").assertIsDisplayed()
        compose.onNodeWithContentDescription("Open channel chat").performClick()
        val draft = compose.onNode(composer and hasText("Draft during share"))
        compose.onNode(composer).assertIsDisplayed().performTextInput("Draft during share")
        draft.assertIsDisplayed()

        scenario.moveToState(Lifecycle.State.CREATED).moveToState(Lifecycle.State.RESUMED)
        compose.onNodeWithContentDescription("Stop sharing").assertDoesNotExist()
        compose.onNodeWithContentDescription("Mic off. Unmute demo microphone").assertIsDisplayed()
        waitForImeToClose()
        draft.assertIsDisplayed()
        compose.runOnIdle { assertEquals(Call(consent.room), requireNotNull(adapter.state).call) }
    }

    @Composable
    private fun TestClient(adapter: SessionAdapter) {
        val ime = WindowInsets.ime
        val density = LocalDensity.current
        SideEffect { readImeBottom = { ime.getBottom(density) } }
        ClientApp(adapter)
    }

    private fun waitForImeToClose() {
        // Window inset changes run on the device clock and can move targets after Compose idles.
        compose.waitUntil(timeoutMillis = 5_000) {
            compose.runOnUiThread { readImeBottom?.invoke() == 0 }
        }
    }
}
