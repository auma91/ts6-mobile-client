package org.ts6mobile.app

import android.app.Application
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.junit4.ComposeTestRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider

internal const val JourneyTimeoutMillis = 10_000L

internal fun driveMutedJourney(
    compose: ComposeTestRule,
    install: (Application) -> AutoCloseable,
    beforeConnect: (Int) -> Unit = {},
    connected: (Int) -> Unit = {},
    stopping: (Int) -> Unit = {},
    stopped: (Int) -> Unit = {},
    rosterTimeoutMillis: Long = JourneyTimeoutMillis,
    rosterFailurePhase: () -> String = { "Verify muted roster screen" },
    stopFailurePhase: () -> String = { "Verify stopped screen" },
) {
    val registration = retainedPhase("Install retained session") {
        val application = ApplicationProvider.getApplicationContext<Application>()
        compose.runOnUiThread { install(application) }
    }
    AutoCloseable {
        retainedPhase("Close retained registration") { compose.runOnUiThread { registration.close() } }
    }.use {
        val scenario = retainedPhase("Launch Activity") { ActivityScenario.launch(MainActivity::class.java) }
        AutoCloseable { retainedPhase("Close Activity") { scenario.close() } }.use {
            compose.runConnections(
                beforeConnect,
                connected,
                stopping,
                stopped,
                rosterTimeoutMillis,
                rosterFailurePhase,
                stopFailurePhase,
            )
        }
    }
}

private val rosterTree = SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex)
private val currentChannel = rosterRow("Current channel") and
    SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading)
private val selfRow = rosterRow("You")

private fun rosterRow(marker: String) = SemanticsMatcher("Roster row marker") { node ->
    // Merged row text starts with the channel or member name, followed by the marker.
    node.config.getOrNull(SemanticsProperties.Text)?.getOrNull(1)?.text == marker
} and hasAnyAncestor(rosterTree)

internal fun ComposeTestRule.runConnections(
    beforeConnect: (Int) -> Unit,
    connected: (Int) -> Unit,
    stopping: (Int) -> Unit,
    stopped: (Int) -> Unit,
    rosterTimeoutMillis: Long,
    rosterFailurePhase: () -> String,
    stopFailurePhase: () -> String,
) {
    val connect = onNode(hasText("Connect muted") and hasClickAction())
    val stop = onNode(hasText("Stop connection") and hasClickAction())
    val muted = onNode(hasText("Connected · Microphone muted") or hasContentDescription("Microphone muted"))
    val tree = onNode(rosterTree)
    val disconnected = onNodeWithText("Disconnected")

    repeat(2) { cycle ->
        retainedPhase("Connect ${cycle + 1}") {
            disconnected.assertIsDisplayed()
            assertRosterHidden()
            stop.assertDoesNotExist()
            beforeConnect(cycle)
            connect.assertIsDisplayed().performClick()
        }
        retainedPhase({ "${rosterFailurePhase()} ${cycle + 1}" }) {
            waitUntil(timeoutMillis = rosterTimeoutMillis) {
                muted.isDisplayed() && stop.isDisplayed() && tree.isDisplayed()
            }
            for (row in listOf(currentChannel, selfRow)) {
                tree.performScrollToNode(row)
                onNode(row).assertIsDisplayed()
            }
            connected(cycle)
        }
        retainedPhase("Tap Stop ${cycle + 1}") { stop.assertIsDisplayed().performClick() }
        retainedPhase({ "${stopFailurePhase()} ${cycle + 1}" }) {
            stopping(cycle)
            waitUntil(timeoutMillis = JourneyTimeoutMillis) { disconnected.isDisplayed() }
            assertRosterHidden()
            stop.assertDoesNotExist()
            connect.assertIsDisplayed()
            stopped(cycle)
        }
    }
}

internal inline fun <T> retainedPhase(phase: String, block: () -> T): T = retainedPhase({ phase }, block)

internal inline fun <T> retainedPhase(phase: () -> String, block: () -> T): T = try {
    block()
} catch (failure: Throwable) {
    if (generateSequence(failure) { it.cause }.take(16).any { it is InterruptedException }) {
        Thread.currentThread().interrupt()
    }
    // A Compose assertion can include an entire live semantics tree in its message.
    val label = phase()
    throw AssertionError(if (failure is LinkageError) "$label (${failure.javaClass.simpleName})" else label)
}
