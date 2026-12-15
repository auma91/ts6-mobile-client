package org.ts6mobile.feature

import android.os.PowerManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.InputModeManager
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasAnyDescendant
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.Lifecycle
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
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
        compose.onNodeWithText("Campfire").performScrollTo().performClick()
        compose.onNodeWithText("Join muted").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Minimize demo call").performClick()
        compose.onNodeWithContentDescription("Messages").performClick()
        compose.onNodeWithText("Mira").performScrollTo().performClick()
        val draft = compose.onNode(composer and hasText("Keep the lantern ready"))
        compose.onNode(composer).assertIsDisplayed().performTextInput("Keep the lantern ready")
        draft.assertIsDisplayed()
        compose.onNode(expandCall).performClick()
        waitForIme(visible = false)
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
        val finder = compose.onNode(hasSetTextAction())
        finder.performClick().performTextInput("appearance")
        waitForIme(visible = true)
        finder.assertTextContains("appearance").assertIsFocused().assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").assertIsDisplayed()
        compose.onNode(settingsResults).assertHeightIsAtLeast(48.dp)
        compose.onNode(darkAppearanceRadio).performScrollTo().assertIsDisplayed().assertIsSelected()
        waitForIme(visible = true)
        finder.assertIsFocused().assertIsDisplayed()
    }

    @Test
    fun settingsSearchKeepsFocusAndScrollsResultsInAShortPane() {
        val paneHeight = mutableStateOf(320.dp)
        compose.setContent {
            var query by remember { mutableStateOf("") }
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale = 2f)) {
                ClientTheme(dark = true) {
                    Box(Modifier.size(width = 320.dp, height = paneHeight.value)) {
                        Settings(
                            query = query, search = { query = it }, appearance = Appearance.Dark, chooseAppearance = {},
                            micAllowed = false, openMic = {}, openConnection = {}, openIdentity = {}, back = {},
                        )
                    }
                }
            }
        }

        val finder = compose.onNode(hasSetTextAction())
        finder.performTextInput("appear")
        compose.runOnIdle { paneHeight.value = 160.dp }
        finder.assertIsFocused().assertIsDisplayed().performTextInput("ance")
        finder.assertTextContains("appearance")
        compose.onNodeWithContentDescription("Back").assertIsDisplayed()
        compose.onNode(hasText("Settings") and SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading)).assertIsDisplayed()
        compose.onNode(settingsResults).assertHeightIsAtLeast(48.dp)
        compose.onNode(darkAppearanceRadio).performScrollTo().assertIsDisplayed().assertIsSelected()
        finder.assertIsFocused().assertIsDisplayed()
    }

    @Test
    fun focusedSettingsResultSurvivesBothSearchLayouts() {
        val height = mutableStateOf(136.dp)
        lateinit var mode: InputModeManager
        compose.setContent {
            mode = LocalInputModeManager.current
            CompositionLocalProvider(LocalDensity provides Density(1f, fontScale = 1f)) {
                ClientTheme(dark = true) {
                    Box(Modifier.size(600.dp, height.value)) {
                        Settings(
                            query = "appearance", search = {}, appearance = Appearance.Dark, chooseAppearance = {},
                            micAllowed = false, openMic = {}, openConnection = {}, openIdentity = {}, back = {},
                        )
                    }
                }
            }
        }
        compose.runOnIdle { assertTrue(mode.requestInputMode(InputMode.Keyboard)) }
        val result = compose.onNode(darkAppearanceRadio)
        result.performScrollTo().performSemanticsAction(SemanticsActions.RequestFocus)
        result.assertIsFocused()
        compose.runOnIdle { height.value = 160.dp }
        result.assertIsFocused()
        compose.runOnIdle { height.value = 136.dp }
        result.assertIsFocused()
    }

    @Test
    fun stoppingTheActivityClearsShareAndMicAndDismissesPendingConsent() {
        val adapter = RecordingSession()
        val scenario = compose.activityRule.scenario
        scenario.onActivity { it.setContent { TestClient(adapter) } }
        joinCampfireWithMic()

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
        waitForIme(visible = false)
        draft.assertIsDisplayed()
        compose.runOnIdle { assertEquals(Call(consent.room), requireNotNull(adapter.state).call) }
    }

    @Test
    fun pausingWithTheDisplayOnRevokesConsentAndStopsTransmissionButKeepsTheDraft() {
        val adapter = RecordingSession()
        val scenario = compose.activityRule.scenario
        scenario.onActivity { it.setContent { TestClient(adapter) } }
        joinCampfireWithMic()

        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        val consent = compose.runOnIdle { requireNotNull(adapter.state?.consent) }

        fun pauseWithDisplayOn() {
            scenario.onActivity {
                assertTrue(requireNotNull(it.getSystemService(PowerManager::class.java)).isInteractive)
            }
            scenario.moveToState(Lifecycle.State.STARTED)
            assertEquals(Lifecycle.State.STARTED, scenario.state)
            scenario.onActivity {
                val state = requireNotNull(adapter.state)
                assertEquals(Call(consent.room), state.call)
                assertNull(state.consent)
                assertNull(DemoSessionAdapter.submit(state, Intent.ConfirmShare(consent.id)).call?.share)
            }
        }

        pauseWithDisplayOn()
        scenario.moveToState(Lifecycle.State.RESUMED)
        compose.onNodeWithText("Confirm demo share").assertDoesNotExist()
        compose.onNodeWithText("Your mic is off").assertIsDisplayed()

        compose.onNodeWithText("Unmute").performClick()
        compose.openShareOptions()
        compose.onNodeWithText("Review demo consent").performScrollTo().performClick()
        compose.onNodeWithText("Start demo share").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Open channel chat").performClick()

        val field = compose.onNode(composer)
        field.performClick().performTextInput("Keep the lantern ready")
        waitForIme(visible = true)
        compose.onNodeWithContentDescription("Stop sharing").assertIsDisplayed()
        compose.onNodeWithContentDescription("Mic on. Mute demo microphone").assertIsDisplayed()
        scenario.onActivity {
            WindowCompat.getInsetsController(it.window, it.window.decorView).hide(WindowInsetsCompat.Type.ime())
        }
        waitForIme(visible = false)
        compose.onNodeWithContentDescription("Stop sharing").assertIsDisplayed()
        compose.onNodeWithContentDescription("Mic on. Mute demo microphone").assertIsDisplayed()
        field.assertTextContains("Keep the lantern ready")

        pauseWithDisplayOn()
        scenario.moveToState(Lifecycle.State.RESUMED)
        compose.onNodeWithContentDescription("Stop sharing").assertDoesNotExist()
        compose.onNodeWithContentDescription("Mic off. Unmute demo microphone").assertIsDisplayed()
        field.assertIsDisplayed().assertTextContains("Keep the lantern ready")
    }

    private fun joinCampfireWithMic() {
        compose.onNodeWithContentDescription("Northstar server, demo online").performClick()
        compose.onNodeWithText("Campfire").performScrollTo().performClick()
        compose.onNodeWithText("Join muted").performScrollTo().performClick()
        compose.onNodeWithText("Unmute").performClick()
        compose.onNodeWithText("Allow demo microphone").performClick()
        compose.onNodeWithText("Done").performScrollTo().performClick()
        compose.onNodeWithText("Unmute").performClick()
        compose.onNodeWithText("Demo mic is on").assertIsDisplayed()
    }

    @Composable
    private fun TestClient(adapter: SessionAdapter) {
        val ime = WindowInsets.ime
        val density = LocalDensity.current
        SideEffect { readImeBottom = { ime.getBottom(density) } }
        ClientApp(adapter)
    }

    private fun waitForIme(visible: Boolean) {
        // Window inset changes run on the device clock and can move targets after Compose idles.
        compose.waitUntil(timeoutMillis = 5_000) {
            compose.runOnUiThread { readImeBottom?.invoke()?.let { it > 0 } == visible }
        }
    }
}

private val darkAppearanceRadio = hasText("Dark") and SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.RadioButton)
private val settingsResults = SemanticsMatcher.keyIsDefined(SemanticsProperties.VerticalScrollAxisRange) and
    hasAnyDescendant(darkAppearanceRadio)
