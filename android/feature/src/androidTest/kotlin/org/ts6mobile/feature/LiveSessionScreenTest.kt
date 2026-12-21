package org.ts6mobile.feature

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertHasNoClickAction
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotDisplayed
import androidx.compose.ui.test.assertWidthIsAtLeast
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasParent
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class LiveSessionScreenTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun connectionActionsUseHoistedStateAndHideStaleData() {
        val snapshot = mutableStateOf(LiveSessionState(LinkPhase.Disconnected))
        var connectRequests = 0
        var disconnectRequests = 0
        compose.setContent {
            LiveSessionScreen(snapshot.value, { connectRequests++ }, { disconnectRequests++ })
        }

        compose.onNodeWithText("Connect muted").performClick()
        assertEquals(1, compose.runOnIdle { connectRequests })
        compose.onNodeWithText("Disconnected").assertIsDisplayed()

        compose.runOnIdle { snapshot.value = LiveSessionState(LinkPhase.Connecting, tree) }
        assertTreeHidden()
        compose.onNodeWithText("Connecting").assertIsDisplayed()
        compose.onNodeWithText("Cancel connection").assertHeightIsAtLeast(48.dp).performClick()
        assertEquals(1, compose.runOnIdle { disconnectRequests })
        compose.onNodeWithText("Cancel connection").assertIsDisplayed()

        compose.runOnIdle { snapshot.value = LiveSessionState(LinkPhase.Disconnecting, tree) }
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()
        compose.onNodeWithText("Cancel connection").assertDoesNotExist()
        compose.onNodeWithText("Connect muted").assertDoesNotExist()
        assertTreeHidden()

        compose.runOnIdle { snapshot.value = LiveSessionState(LinkPhase.Failed, tree) }
        compose.onNodeWithText("Connection failed").assertIsDisplayed()
        assertTreeHidden()
        compose.onNodeWithText("Try again").performClick()
        assertEquals(2, compose.runOnIdle { connectRequests })
    }

    @Test
    fun shortWindowReservesStopBeforeMeasuringTheStatus() {
        var stops = 0
        compose.setContent {
            Box(Modifier.size(260.dp, 120.dp)) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, 2f)) {
                    LiveSessionScreen(LiveSessionState(LinkPhase.Connected, tree, muted = true), {}, { stops++ })
                }
            }
        }
        val stop = compose.onNodeWithText("Stop connection").assertIsDisplayed().assertHeightIsAtLeast(48.dp)
        assertEquals(stop.getUnclippedBoundsInRoot(), stop.getBoundsInRoot())
        stop.performClick()
        assertEquals(1, compose.runOnIdle { stops })
    }

    @Test
    fun mutedTreeShowsPlacementAndKeepsStopVisibleAtLargeType() {
        val snapshot = mutableStateOf(LiveSessionState(LinkPhase.Connected, tree, muted = true))
        var disconnectRequests = 0
        compose.setContent {
            Box(Modifier.size(320.dp, 400.dp)) {
                CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, 2f)) {
                    LiveSessionScreen(snapshot.value, {}, { disconnectRequests++ })
                }
            }
        }

        val muted = compose.onNodeWithContentDescription("Microphone muted")
        muted.assertIsDisplayed()
        compose.onNodeWithContentDescription("Current channel: Side room").assertIsDisplayed()
        compose.onNodeWithText("Atrium › Side room").assertIsDisplayed()
        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        list.performScrollToIndex(2)
        val parent = compose.onNodeWithText("Atrium").assertIsDisplayed()
        val child = compose.onNode(
            hasText("Side room") and hasText("Current channel") and
                SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "Inside Atrium"),
        ).assertIsDisplayed().assertHasNoClickAction()
        assertTrue(child.getUnclippedBoundsInRoot().left > parent.getUnclippedBoundsInRoot().left)

        val self = hasText("Sample listener") and hasText("You")
        list.performScrollToNode(self)
        compose.onNode(self).assertIsDisplayed()
        list.performScrollToNode(hasText("Sample peer"))
        compose.onNodeWithText("Sample peer").assertIsDisplayed()
        val stop = compose.onNodeWithText("Stop connection").assertIsDisplayed().assertHeightIsAtLeast(48.dp)
        assertEquals(stop.getUnclippedBoundsInRoot(), stop.getBoundsInRoot())
        stop.performClick()
        assertEquals(1, compose.runOnIdle { disconnectRequests })

        compose.runOnIdle { snapshot.value = LiveSessionState(LinkPhase.Connected, tree, muted = false) }
        compose.onNodeWithText("Muted connection could not be verified").assertIsDisplayed()
        muted.assertDoesNotExist()
        assertTreeHidden()
        stop.performClick()
        assertEquals(2, compose.runOnIdle { disconnectRequests })
    }

    @Test
    fun duplicateRoomPlacementKeepsTheSelfPathVisibleAfterScrolling() {
        val current = tree.last().copy(parent = 2L)
        val decoy = tree.last().copy(id = 4L, members = listOf(LiveMember(3L, "Sample guest", false)))
        val channels = tree.dropLast(1) + listOf(decoy, current)
        val selection = LiveChannelSelection(decoy.id)
        var stops = 0
        compose.setContent {
            TestViewport(320.dp, 400.dp) {
                LiveSessionScreen(
                    state = LiveSessionState(LinkPhase.Connected, channels, muted = true),
                    onConnect = {},
                    onDisconnect = { stops++ },
                    modifier = Modifier,
                    selectableChannel = { selection },
                    onChannelSelected = {},
                )
            }
        }

        val path = "Courtyard \u203A Side room"
        val placement = compose.onNodeWithContentDescription("Current channel: #4 $path")
        val breadcrumb = compose.onNodeWithText(path)
        placement.assertIsDisplayed()
        breadcrumb.assertIsDisplayed()
        compose.onNodeWithContentDescription("Current channel: Side room").assertDoesNotExist()

        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        val search = compose.onNode(hasContentDescription("Search channels and members") and hasSetTextAction())
        search.performTextInput("guest")
        search.performImeAction()
        list.performScrollToNode(hasText("Sample guest"))
        compose.onNodeWithText("Sample guest").assertIsDisplayed()
        placement.assertIsDisplayed()
        compose.onNodeWithContentDescription("Clear search").performClick()

        val currentRow = hasText("Side room") and hasText("Current channel") and
            SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "Inside Courtyard")
        val currentIndex = list.fetchSemanticsNode().config[SemanticsProperties.IndexForKey]("channel:${current.id}")
        list.performScrollToIndex(currentIndex)
        compose.onNode(currentRow).assertIsDisplayed()
        val self = hasText("Sample listener") and hasText("You") and hasTestTag("live-self")
        list.performScrollToNode(self)
        compose.onNode(self).assertIsDisplayed()
        breadcrumb.assertIsNotDisplayed()
        placement.assertIsDisplayed()

        val stop = compose.onNodeWithText("Stop connection").assertIsDisplayed()
            .assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
        assertEquals(stop.getUnclippedBoundsInRoot(), stop.getBoundsInRoot())
        stop.performClick()
        assertEquals(1, compose.runOnIdle { stops })
    }

    @Test
    fun siblingRoomsWithIdenticalPathsHaveDistinctCurrentChannelLabels() {
        val parent = tree.first()
        val listener = LiveMember(1L, "Sample listener", true)
        val first = LiveChannel(3L, parent.id, "Side room", listOf(listener))
        val second = first.copy(id = 4L, members = emptyList())
        val snapshot = mutableStateOf(
            LiveSessionState(LinkPhase.Connected, listOf(parent, first, second), muted = true),
        )
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 2f) {
                LiveSessionScreen(snapshot.value, {}, {})
            }
        }

        val path = "Atrium \u203A Side room"
        val firstPlacement = compose.onNodeWithContentDescription("Current channel: #2 $path")
        val secondPlacement = compose.onNodeWithContentDescription("Current channel: #3 $path")
        firstPlacement.assertIsDisplayed()
        secondPlacement.assertDoesNotExist()

        compose.runOnIdle {
            snapshot.value = snapshot.value.copy(
                channels = listOf(parent, first.copy(members = emptyList()), second.copy(members = listOf(listener))),
            )
        }
        firstPlacement.assertDoesNotExist()
        secondPlacement.assertIsDisplayed()
    }

    @Test
    fun currentChannelLabelsDistinguishMatchingPathsAcrossNameGroupsAndSingletons() {
        val firstParent = LiveChannel(1L, null, "A", emptyList())
        val first = LiveChannel(2L, firstParent.id, "B \u203A Side room", emptyList())
        val secondParent = LiveChannel(4L, null, "A \u203A B", emptyList())
        val second = LiveChannel(5L, secondParent.id, "Side room", emptyList())
        val path = "A \u203A B \u203A Side room"
        val singleton = LiveChannel(7L, null, "#2 $path", emptyList())
        val channels = listOf(firstParent, first, first.copy(id = 3L), secondParent, second, second.copy(id = 6L), singleton)
        val listener = LiveMember(1L, "Sample listener", true)
        val currentId = mutableStateOf(first.id)
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 2f) {
                val placed = channels.map { if (it.id == currentId.value) it.copy(members = listOf(listener)) else it }
                LiveSessionScreen(LiveSessionState(LinkPhase.Connected, placed, muted = true), {}, {})
            }
        }

        val placements = listOf(first.id to "#2 $path", second.id to "#5 $path", singleton.id to "#7 #2 $path")
        for ((id, label) in placements) {
            compose.runOnIdle { currentId.value = id }
            val description = hasContentDescription("Current channel: $label")
            compose.onNode(description).assertIsDisplayed()
            compose.onNode(hasParent(description) and hasText(label), useUnmergedTree = true).assertIsDisplayed()
        }
    }

    @Test
    fun longDuplicatePathsKeepDistinctRenderedPrefixesWhileScrolled() {
        val common = LiveChannel(
            1L, null, "Community operations and weekly planning for all working groups", emptyList(),
        )
        val east = LiveChannel(2L, common.id, "East wing", emptyList())
        val west = LiveChannel(3L, common.id, "West wing", emptyList())
        val listener = LiveMember(1L, "Sample listener", true)
        val visitors = (2L..9L).map { LiveMember(it, "Sample visitor $it", false) }
        val first = LiveChannel(4L, east.id, "Side room", listOf(listener))
        val second = LiveChannel(5L, west.id, first.name, visitors)
        // The full tree visits East before West even when the snapshot interleaves branches.
        val snapshot = mutableStateOf(
            LiveSessionState(LinkPhase.Connected, listOf(common, east, west, second, first), muted = true),
        )
        var stops = 0
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 2f) {
                LiveSessionScreen(snapshot.value, {}, { stops++ })
            }
        }

        val search = compose.onNode(hasContentDescription("Search channels and members") and hasSetTextAction())
        search.performTextInput("visitor")
        search.performImeAction()
        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        val lastVisitor = visitors.last().name
        list.performScrollToNode(hasText(lastVisitor))
        compose.onNodeWithText(lastVisitor).assertIsDisplayed()
        compose.onNodeWithText(east.name).assertDoesNotExist()
        val firstPath = "${common.name} \u203A ${east.name} \u203A ${first.name}"
        assertRenderedPlacement(firstPath, "#3")

        compose.runOnIdle {
            snapshot.value = snapshot.value.copy(
                channels = listOf(
                    common, east, west, second.copy(members = visitors + listener), first.copy(members = emptyList()),
                ),
            )
        }
        compose.onNodeWithText(lastVisitor).assertIsDisplayed()
        val secondPath = "${common.name} \u203A ${west.name} \u203A ${second.name}"
        compose.onNodeWithContentDescription("Current channel: #3 $firstPath").assertDoesNotExist()
        assertRenderedPlacement(secondPath, "#5")

        val stop = compose.onNodeWithText("Stop connection").assertIsDisplayed()
            .assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp)
        assertEquals(stop.getUnclippedBoundsInRoot(), stop.getBoundsInRoot())
        stop.performTouchInput { click() }
        assertEquals(1, compose.runOnIdle { stops })
    }

    private fun assertRenderedPlacement(path: String, ordinal: String) {
        compose.onNodeWithText(path).assertIsNotDisplayed()
        val accessiblePlacement = hasContentDescription("Current channel: $ordinal $path")
        compose.onNode(accessiblePlacement).assertIsDisplayed()
        val textLayout = SemanticsMatcher.keyIsDefined(SemanticsActions.GetTextLayoutResult)
        val layouts = mutableListOf<TextLayoutResult>()
        compose.onNode(hasParent(accessiblePlacement) and textLayout, useUnmergedTree = true)
            .assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.GetTextLayoutResult) { getLayout ->
                assertTrue(getLayout(layouts))
            }
        val layout = layouts.single()
        assertEquals(2, layout.lineCount)
        assertTrue(layout.isLineEllipsized(1))
        val visibleFirstLine = layout.layoutInput.text.text.substring(0, layout.getLineEnd(0, visibleEnd = true))
        assertEquals("Ordinal in visible first line: $visibleFirstLine", ordinal, visibleFirstLine.substringBefore(' '))
    }

    @Test
    fun rtlBrowserKeepsTheRailAtStartAndStopBelowSearch() {
        compose.setContent {
            TestViewport(320.dp, 400.dp, fontScale = 2f) {
                CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Rtl) {
                    LiveSessionScreen(LiveSessionState(LinkPhase.Connected, tree, muted = true), {}, {})
                }
            }
        }

        val rail = compose.onNodeWithContentDescription("Current server").assertIsDisplayed().getBoundsInRoot()
        val search = compose.onNodeWithContentDescription("Search channels and members")
            .assertIsDisplayed().getBoundsInRoot()
        val stop = compose.onNodeWithText("Stop connection").assertIsDisplayed().assertHeightIsAtLeast(48.dp)
        assertTrue(rail.left >= search.right)
        assertTrue(stop.getBoundsInRoot().top > search.bottom)
        assertEquals(stop.getUnclippedBoundsInRoot(), stop.getBoundsInRoot())
    }

    @Test
    fun optInChannelSelectionRequiresATapAndKeepsStopUsable() {
        val eligible = tree.first()
        val decoyChannel = tree[1]
        val selectableChannel = mutableStateOf<LiveChannelSelection?>(LiveChannelSelection(eligible.id))
        val selectedChannels = mutableListOf<Long>()
        var connectRequests = 0
        var stopRequests = 0
        val snapshot = LiveSessionState(LinkPhase.Connected, tree, muted = true)
        compose.setContent {
            LiveSessionScreen(
                state = snapshot,
                onConnect = { connectRequests++ },
                onDisconnect = { stopRequests++ },
                modifier = Modifier,
                selectableChannel = { selectableChannel.value },
                onChannelSelected = { selectedChannels.add(it) },
            )
        }

        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        val decoy = hasText(decoyChannel.name)
        list.performScrollToNode(decoy)
        compose.onNode(decoy).assertIsDisplayed().assertHasNoClickAction().performTouchInput { click() }

        val action = hasText(eligible.name) and hasTestTag("live-selectable-channel")
        list.performScrollToNode(action)
        val eligibleRow = compose.onNode(action).assertIsDisplayed().assertHasClickAction().assertHeightIsAtLeast(48.dp)
        assertEquals(emptyList<Long>(), compose.runOnIdle { selectedChannels.toList() })
        eligibleRow.performTouchInput { click() }

        list.performScrollToNode(hasTestTag("live-location"))
        compose.onNodeWithText("Atrium \u203A Side room").assertIsDisplayed()
        val current = hasText("Side room") and hasText("Current channel")
        list.performScrollToNode(current)
        compose.onNode(current).assertIsDisplayed().assertHasNoClickAction()
        val self = hasText("Sample listener") and hasText("You") and hasTestTag("live-self")
        list.performScrollToNode(self)
        compose.onNode(self).assertIsDisplayed()

        assertEquals(listOf(eligible.id), compose.runOnIdle { selectedChannels.toList() })
        assertEquals(0, compose.runOnIdle { connectRequests })
        assertEquals(0, compose.runOnIdle { stopRequests })

        list.performScrollToNode(action)
        val staleClick = checkNotNull(eligibleRow.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        compose.runOnIdle {
            selectableChannel.value = LiveChannelSelection(eligible.id)
            staleClick()
            assertEquals(listOf(eligible.id), selectedChannels)
        }
        eligibleRow.assertHasClickAction().performClick()
        val expectedSelections = listOf(eligible.id, eligible.id)
        assertEquals(expectedSelections, compose.runOnIdle { selectedChannels.toList() })

        val replacementClick = checkNotNull(eligibleRow.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        compose.runOnIdle {
            selectableChannel.value = null
            replacementClick()
            assertEquals(expectedSelections, selectedChannels)

            selectableChannel.value = LiveChannelSelection(decoyChannel.id)
            replacementClick()
            assertEquals(expectedSelections, selectedChannels)
            selectableChannel.value = null
        }
        val revoked = hasText(eligible.name)
        list.performScrollToNode(revoked)
        compose.onNode(revoked).assertIsDisplayed().assertHasNoClickAction().performTouchInput { click() }
        compose.onNodeWithText("Stop connection").assertIsDisplayed().assertHeightIsAtLeast(48.dp).performClick()
        assertEquals(expectedSelections, compose.runOnIdle { selectedChannels.toList() })
        assertEquals(0, compose.runOnIdle { connectRequests })
        assertEquals(1, compose.runOnIdle { stopRequests })
    }

    private fun assertTreeHidden() {
        for (text in listOf("Your location", "Channels", "Atrium", "Side room", "Sample listener", "Sample peer")) {
            compose.onNodeWithText(text).assertDoesNotExist()
        }
    }

    private val tree = listOf(
        LiveChannel(1L, null, "Atrium", emptyList()),
        LiveChannel(2L, null, "Courtyard", emptyList()),
        LiveChannel(
            3L, 1L, "Side room",
            listOf(LiveMember(1L, "Sample listener", true), LiveMember(2L, "Sample peer", false)),
        ),
    )
}
