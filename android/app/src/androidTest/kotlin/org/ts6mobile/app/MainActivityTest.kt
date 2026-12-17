package org.ts6mobile.app

import android.app.Application
import android.os.Looper
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class MainActivityTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test
    fun unconfiguredActivityOpensThePreview() {
        ActivityScenario.launch(MainActivity::class.java).use {
            compose.onNodeWithText("Local demo").assertIsDisplayed()
            compose.onNodeWithText("Connect muted").assertDoesNotExist()
        }
    }

    @Test
    fun configuredActivityKeepsItsPortAcrossRecreationAndReconnectsWithoutStaleData() {
        val application = ApplicationProvider.getApplicationContext<Application>()
        val port = TestPort()
        val registration = compose.runOnUiThread { MainActivity.installNativeSessionPort(application, port) }
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                compose.onNodeWithText("Disconnected").assertIsDisplayed()

                val first = connect(port, 1)
                compose.assertRosterHidden("First room", "First listener")
                lateinit var acknowledgeStop: (CloseResult) -> Unit
                first.connected(
                    NativeSessionPort.Owner { acknowledgeStop = it },
                    snapshot("First room", "First listener"),
                )
                assertRosterDisplayed("First room", "First listener")

                compose.onNodeWithText("Stop connection").performClick()
                compose.onNodeWithText("Disconnecting").assertIsDisplayed()
                compose.assertRosterHidden("First room", "First listener")
                compose.onNodeWithText("Connect muted").assertDoesNotExist()
                compose.runOnIdle { acknowledgeStop(CloseResult.STOPPED) }
                compose.onNodeWithText("Disconnected").assertIsDisplayed()

                val second = connect(port, 2)
                compose.assertRosterHidden("First room", "First listener")
                var secondCloses = 0
                second.connected(
                    NativeSessionPort.Owner { onClosed ->
                        secondCloses++
                        onClosed(CloseResult.STOPPED)
                    },
                    snapshot("Fresh room", "Fresh listener"),
                )
                first.snapshot(snapshot("Stale room", "Stale listener"))
                assertRosterDisplayed(
                    "Fresh room", "Fresh listener",
                    "First room", "First listener", "Stale room", "Stale listener",
                )

                scenario.recreate()
                compose.onNodeWithText("Disconnected").assertIsDisplayed()
                assertEquals(1, compose.runOnIdle { secondCloses })
                compose.assertRosterHidden("Fresh room", "Fresh listener")
                connect(port, 3)
            }
        } finally {
            compose.runOnUiThread { registration.close() }
        }
    }

    private fun connect(port: TestPort, requestCount: Int): NativeSessionPort.Events {
        compose.onNodeWithText("Connect muted").performClick()
        compose.onNodeWithText("Cancel connection").assertIsDisplayed()
        return compose.runOnIdle {
            assertEquals(requestCount, port.requests.size)
            port.requests.last()
        }
    }

    private fun snapshot(channel: String, member: String) = LiveSessionState(
        phase = LinkPhase.Connected,
        channels = listOf(LiveChannel(1, null, channel, listOf(LiveMember(1, member, self = true)))),
        muted = true,
    )

    private fun assertRosterDisplayed(channel: String, member: String, vararg staleLabels: String) {
        compose.assertRosterRowsDisplayed(channel, member, *staleLabels)
        compose.onNode(
            hasText("Microphone muted", substring = true) or hasContentDescription("Microphone muted"),
        ).assertIsDisplayed()
    }

    private class TestPort : NativeSessionPort {
        val requests = mutableListOf<NativeSessionPort.Events>()

        override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            requests.add(events)
            return object : NativeSessionPort.Admission {
                override fun cancel() = Unit

                override fun close(onClosed: (CloseResult) -> Unit) = onClosed(CloseResult.STOPPED)
            }
        }
    }
}
