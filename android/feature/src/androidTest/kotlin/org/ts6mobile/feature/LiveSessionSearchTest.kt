package org.ts6mobile.feature

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotDisplayed
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertWidthIsAtLeast
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class LiveSessionSearchTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun roomSearchKeepsAncestorsSiblingOrderAndActualLocation() {
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 1f) { LiveSessionScreen(connected, {}, {}) }
        }

        typeQuery("  wOrKsHoP  ")
        showResult("location", "Harbor › Home base")
        showResult("channel:2", "Forum")
        showResult("channel:4", "Side wing")
        val west = hasText("Workshop West") and
            SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "Inside Side wing")
        showResult("channel:5", "Workshop West")
        compose.onNode(west).assertIsDisplayed()
        showResult("channel:7", "Workshop East")

        assertRows("location", "channels", "channel:2", "channel:4", "channel:5", "channel:7")
        assertRowsAbsent("channel:1", "channel:3", "channel:6", "channel:8", "member:7:2", "empty:5")
        compose.onNodeWithText("No visible members").assertDoesNotExist()
    }

    @Test
    fun memberSearchExcludesUnrelatedRowsAndClearRestoresTheTree() {
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 1f) { LiveSessionScreen(connected, {}, {}) }
        }

        typeQuery("rObIN")
        showResult("member:7:2", "Robin Light")
        assertRows("location", "channels", "channel:2", "channel:4", "channel:7", "member:7:2")
        assertRowsAbsent("channel:5", "channel:6", "channel:8", "member:7:3", "empty:7")

        typeQuery("zzz")
        showResult("no-matches", "No matching channels or members")
        assertRows("location", "channels", "no-matches")
        assertRowsAbsent("channel:2", "channel:7", "member:7:2")
        showResult("location", "Harbor › Home base")

        clearSearch().assertHeightIsAtLeast(48.dp).performClick()
        clearSearch().assertDoesNotExist()
        showResult("channel:3", "Home base")
        showResult("member:7:3", "Casey North")
        val index = resultIndex()
        assertEquals(-1, index("no-matches"))
        assertEquals(index("channel:5") + 1, index("empty:5"))
    }

    @Test
    fun clearRestoresDistantBrowseAnchorAndReconnectStartsAtTop() {
        val rooms = (10L..39L).map { LiveChannel(it, null, "Browse room $it", emptyList()) }
        val browseRoom = rooms[12]
        val searchRoom = rooms[20]
        val snapshot = mutableStateOf(connected.copy(channels = connected.channels + rooms))
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 1f) {
                LiveSessionScreen(snapshot.value, {}, {
                    snapshot.value = snapshot.value.copy(phase = LinkPhase.Disconnecting)
                })
            }
        }

        showResult("channel:${browseRoom.id}", browseRoom.name)
        val browseRow = compose.onNodeWithText(browseRoom.name)
        val alignedTop = browseRow.getUnclippedBoundsInRoot().top
        results().performSemanticsAction(SemanticsActions.ScrollBy) { scrollBy ->
            assertTrue(scrollBy(0f, 12f))
        }
        val browseTop = browseRow.assertIsDisplayed().getUnclippedBoundsInRoot().top
        assertTrue(browseTop < alignedTop)
        compose.onNodeWithText("Your location").assertIsNotDisplayed()

        typeQuery("Browse")
        compose.onNodeWithText("Your location").assertIsDisplayed()
        compose.onNodeWithText(rooms.first().name).assertIsDisplayed()
        showResult("channel:${searchRoom.id}", searchRoom.name)
        typeQuery(" room")
        compose.onNodeWithText("Your location").assertIsDisplayed()
        compose.onNodeWithText(rooms.first().name).assertIsDisplayed()

        val renamed = browseRoom.copy(name = "Renamed room")
        val added = (100L..399L).map { LiveChannel(it, null, "New arrival $it", emptyList()) }
        compose.runOnIdle {
            snapshot.value = snapshot.value.copy(
                channels = connected.channels + added + rooms.map { if (it.id == renamed.id) renamed else it },
            )
        }
        clearSearch().performClick()
        val restored = compose.onNodeWithText(renamed.name).assertIsDisplayed()
        assertTrue(browseTop == restored.getUnclippedBoundsInRoot().top)
        compose.onNodeWithText("Your location").assertIsNotDisplayed()

        typeQuery("Browse")
        compose.runOnIdle {
            snapshot.value = snapshot.value.copy(channels = connected.channels + rooms.filter { it.id != renamed.id })
        }
        clearSearch().performClick()
        restored.assertDoesNotExist()
        val lastRoom = compose.onNodeWithText(rooms.last().name).assertIsDisplayed()
        compose.onNodeWithText("Your location").assertIsNotDisplayed()

        typeQuery("Browse")
        compose.onNodeWithText("Stop connection").assertIsDisplayed().performClick()
        assertRosterHidden()
        compose.runOnIdle { snapshot.value = snapshot.value.copy(phase = LinkPhase.Disconnected) }
        compose.onNodeWithText("Connect muted").assertIsDisplayed()
        compose.runOnIdle { snapshot.value = snapshot.value.copy(phase = LinkPhase.Connected) }
        clearSearch().assertDoesNotExist()
        compose.onNodeWithText("Your location").assertIsDisplayed()
        compose.onNodeWithText("Harbor").assertIsDisplayed()
        lastRoom.assertIsNotDisplayed()
    }

    @Test
    fun clearKeepsBrowseAnchorVisibleWhenItsLabelShrinks() {
        val longName = (1..10).joinToString("\n") { "Planning review $it" }
        val anchor = LiveChannel(10L, null, longName, emptyList())
        val followingRooms = (11L..20L).map { LiveChannel(it, null, "Browse room $it", emptyList()) }
        val snapshot = mutableStateOf(connected.copy(channels = connected.channels + anchor + followingRooms))
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 1f) { LiveSessionScreen(snapshot.value, {}, {}) }
        }

        showResult("channel:${anchor.id}", anchor.name)
        val longRow = compose.onNodeWithText(anchor.name)
        val list = results()
        val listNode = list.fetchSemanticsNode()
        val rowNode = longRow.fetchSemanticsNode()
        val topPadding = with(listNode.layoutInfo.density) { DesignTokens.spaceCompact.roundToPx() }
        assertEquals(listNode.positionInRoot.y + topPadding, rowNode.positionInRoot.y, 0f)
        val alignedTop = longRow.getUnclippedBoundsInRoot().top
        val scrollDistancePx = rowNode.size.height / 2f
        list.performSemanticsAction(SemanticsActions.ScrollBy) { scrollBy ->
            assertTrue(scrollBy(0f, scrollDistancePx))
        }
        val savedOffset = alignedTop - longRow.assertIsDisplayed().getUnclippedBoundsInRoot().top

        typeQuery("Robin")
        compose.onNodeWithText("Your location").assertIsDisplayed()
        val shortened = anchor.copy(name = "Planning")
        compose.runOnIdle {
            snapshot.value = snapshot.value.copy(channels = connected.channels + shortened + followingRooms)
        }
        clearSearch().performClick()

        val restored = compose.onNodeWithText(shortened.name).assertIsDisplayed().getUnclippedBoundsInRoot()
        val shortRowHeight = restored.bottom - restored.top
        assertTrue(savedOffset > shortRowHeight + DesignTokens.spaceCompact)
        assertTrue(restored.top == alignedTop)
    }

    @Test
    fun stoppingAndLosingMuteDiscardSearchBeforeShowingAFreshRoster() {
        val snapshot = mutableStateOf(connected)
        var stops = 0
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 1f) {
                LiveSessionScreen(snapshot.value, {}, {
                    stops++
                    snapshot.value = connected.copy(phase = LinkPhase.Disconnecting)
                })
            }
        }
        typeQuery("Robin")
        showResult("member:7:2", "Robin Light")
        compose.onNodeWithText("Stop connection").assertIsDisplayed().performClick()
        assertEquals(1, compose.runOnIdle { stops })
        assertRosterHidden()

        compose.runOnIdle { snapshot.value = connected.copy(phase = LinkPhase.Disconnected) }
        assertRosterHidden()

        val fresh = connected.copy(
            channels = listOf(LiveChannel(1L, null, "Fresh room", listOf(LiveMember(1L, "Fresh listener", true)))),
        )
        compose.runOnIdle { snapshot.value = fresh }
        searchField().assertIsDisplayed()
        clearSearch().assertDoesNotExist()
        showResult("member:1:1", "Fresh listener")
        compose.onNodeWithText("Robin Light").assertDoesNotExist()

        typeQuery("room")
        assertRowsAbsent("member:1:1")
        compose.runOnIdle { snapshot.value = fresh.copy(muted = false) }
        assertRosterHidden()
        compose.onNodeWithText("Fresh listener").assertDoesNotExist()
        compose.onNodeWithText("Stop connection").assertIsDisplayed()

        compose.runOnIdle { snapshot.value = fresh }
        searchField().assertIsDisplayed()
        clearSearch().assertDoesNotExist()
        showResult("member:1:1", "Fresh listener")
    }

    @Test
    fun compactResizeKeepsLargeTypeSearchFocusedAndStopReachable() {
        val width = mutableStateOf(320.dp)
        val height = mutableStateOf(400.dp)
        var stops = 0
        compose.setContent {
            TestViewport(width.value, height.value, fontScale = 2f) {
                LiveSessionScreen(connected, {}, { stops++ }, Modifier.testTag("live-search-viewport"))
            }
        }

        val field = searchField()
        field.performTextInput("work")
        compose.runOnIdle { height.value = 160.dp }
        field.assertIsFocused().assertIsDisplayed().performTextInput("shop")
        compose.onNodeWithText("Muted").assertIsDisplayed()
        results().assertIsDisplayed()

        compose.runOnIdle {
            width.value = 720.dp
            height.value = 136.dp
        }
        field.assertIsFocused().assertIsDisplayed()
        compose.onNodeWithText("Mic muted").assertIsDisplayed()
        results().assertIsDisplayed()

        compose.runOnIdle { height.value = 49.dp }
        val viewport = compose.onNodeWithTag("live-search-viewport").fetchSemanticsNode().boundsInRoot
        field.assertIsFocused().assertTextContains("workshop")
        assertInsideViewport(field, viewport)
        assertInsideViewport(clearSearch().assertHeightIsAtLeast(48.dp), viewport)
        assertInsideViewport(compose.onNodeWithText("Mic muted"), viewport)
        results().assertDoesNotExist()

        val stop = compose.onNodeWithText("Stop connection").assertHeightIsAtLeast(48.dp)
        assertInsideViewport(stop, viewport)
        field.performImeAction()
        field.assertIsNotFocused().assertTextContains("workshop")
        stop.performClick()
        assertEquals(1, compose.runOnIdle { stops })
    }

    @Test
    fun narrowCompactSearchKeepsEditorVisibleBesideClear() {
        var stops = 0
        val width = mutableStateOf(240.dp)
        val height = mutableStateOf(96.dp)
        compose.setContent {
            TestViewport(width.value, height.value, fontScale = 2f) {
                LiveSessionScreen(connected, {}, { stops++ }, Modifier.testTag("live-search-viewport"))
            }
        }

        val field = searchField()
        field.performTextInput("Ro")

        val viewport = compose.onNodeWithTag("live-search-viewport").fetchSemanticsNode().boundsInRoot
        val editor = compose.onNodeWithTag(LiveSearchEditorTag, useUnmergedTree = true)
        val clear = clearSearch().assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
        val stop = compose.onNodeWithText("Stop connection").assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
        assertInsideViewport(editor.assertWidthIsAtLeast(48.dp), viewport)
        assertInsideViewport(clear, viewport)
        assertInsideViewport(stop, viewport)
        assertInsideViewport(compose.onNodeWithText("Muted"), viewport)

        compose.runOnIdle { height.value = 64.dp }
        for (shortWidth in listOf(240.dp, 239.dp)) {
            compose.runOnIdle { width.value = shortWidth }
            val short = compose.onNodeWithTag("live-search-viewport").fetchSemanticsNode().boundsInRoot
            assertInsideViewport(editor.assertWidthIsAtLeast(47.dp), short)
            assertInsideViewport(clear.assertHeightIsAtLeast(48.dp), short)
            assertInsideViewport(stop.assertHeightIsAtLeast(48.dp), short)
            assertInsideViewport(compose.onNodeWithText("Muted"), short)
            field.assertIsFocused().assertHeightIsAtLeast(48.dp)
        }
        field.assertIsFocused().performTextInput("bin")
        field.assertTextContains("Robin")
        field.performImeAction()
        field.assertIsNotFocused().assertTextContains("Robin")
        clear.performClick()
        clear.assertDoesNotExist()
        stop.performClick()
        assertEquals(1, compose.runOnIdle { stops })
    }

    private fun assertInsideViewport(node: SemanticsNodeInteraction, viewport: Rect) {
        val bounds = node.fetchSemanticsNode().boundsInRoot
        assertTrue("Expected positive bounds for $node, found $bounds", bounds.width > 0f && bounds.height > 0f)
        assertEquals(node.getUnclippedBoundsInRoot(), node.getBoundsInRoot())
        assertTrue(
            "Expected $node bounds $bounds inside $viewport",
            bounds.left >= viewport.left && bounds.top >= viewport.top &&
                bounds.right <= viewport.right && bounds.bottom <= viewport.bottom,
        )
    }

    private fun typeQuery(text: String) {
        val field = searchField()
        field.performTextInput(text)
        field.performImeAction()
    }

    private fun searchField() = compose.onNode(hasContentDescription("Search channels and members") and hasSetTextAction())

    private fun clearSearch() = compose.onNodeWithContentDescription("Clear search")

    private fun results() = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))

    private fun showResult(key: String, text: String) {
        val index = resultIndex()(key)
        assertTrue("Missing result $key", index >= 0)
        results().performScrollToIndex(index)
        compose.onNodeWithText(text).assertIsDisplayed()
    }

    private fun resultIndex() = results().fetchSemanticsNode().config[SemanticsProperties.IndexForKey]

    private fun assertRows(vararg keys: String) {
        val index = resultIndex()
        keys.forEachIndexed { position, key -> assertEquals(key, position, index(key)) }
    }

    private fun assertRowsAbsent(vararg keys: String) {
        val index = resultIndex()
        keys.forEach { key -> assertEquals(key, -1, index(key)) }
    }

    private fun assertRosterHidden() {
        searchField().assertDoesNotExist()
        clearSearch().assertDoesNotExist()
        results().assertDoesNotExist()
        for (text in listOf("Harbor › Home base", "Forum", "Robin Light", "No matching channels or members")) {
            compose.onNodeWithText(text).assertDoesNotExist()
        }
    }

    private val connected = LiveSessionState(
        LinkPhase.Connected,
        listOf(
            LiveChannel(1L, null, "Harbor", emptyList()),
            LiveChannel(2L, null, "Forum", emptyList()),
            LiveChannel(3L, 1L, "Home base", listOf(LiveMember(1L, "Sample listener", true))),
            LiveChannel(4L, 2L, "Side wing", emptyList()),
            LiveChannel(5L, 4L, "Workshop West", emptyList()),
            LiveChannel(6L, 4L, "Storage", emptyList()),
            LiveChannel(
                7L, 4L, "Workshop East",
                listOf(LiveMember(2L, "Robin Light", false), LiveMember(3L, "Casey North", false)),
            ),
            LiveChannel(8L, 7L, "Equipment", emptyList()),
        ),
        muted = true,
    )
}
