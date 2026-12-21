package org.ts6mobile.app

import android.os.Handler
import android.os.Looper
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.referentialEqualityPolicy
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteractionsProvider
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToNode
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Rule
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.InteractiveChannelChat as InteractiveChannelChatScreen
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveChatSession
import org.ts6mobile.feature.LiveChatTextSnapshot
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class LiveClientTest {
    @get:Rule
    val compose = createComposeRule()

    @Test
    fun userCancelReachesNativeAdmissionAndOnlyFreshNativeSnapshotsRender() {
        val port = TestPort()
        compose.setContent { LiveClient(port) }
        val first = connect(port)
        compose.onNodeWithText("Cancel connection").performClick()
        assertEquals(1, compose.runOnIdle { first.cancels })
        val late = TestOwner()
        first.events.connected(late, snapshot("Cancelled listener"))
        assertEquals(1, late.closes.get())
        compose.assertRosterHidden("Cancelled listener")

        val second = connect(port)
        val owner = TestOwner()
        second.events.connected(owner, snapshot("Initial listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Initial listener")
        second.events.snapshot(snapshot("Updated listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Updated listener", "Initial listener")
        compose.onNodeWithText("Stop connection").performClick()
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, owner.closes.get())
    }

    @Test
    fun queuedMoveFencesSelectionAndMountedStopFencesRetainedReconnect() {
        val opens = AtomicInteger()
        val stops = AtomicInteger()
        val ends = AtomicInteger()
        val currentSession = AtomicReference<LiveChatSession?>()
        val firstUpdates = LinkedBlockingQueue<() -> MutedRoster?>()
        val movePublished = CountDownLatch(1)
        val returnPublished = CountDownLatch(1)
        val roster = MutedRoster(
            rooms = listOf(MutedRoster.Room(1, null, "Sample room"), MutedRoster.Room(2, null, "Decoy room")),
            members = listOf(MutedRoster.Member(1, 1, "Initial listener")),
            local = 1, channel = 1, muted = true,
        )
        val port = SerializedAdmission.retained(openMuted = {
            val issuer = LiveChatSession()
            check(currentSession.compareAndSet(null, issuer))
            val first = opens.incrementAndGet() == 1
            val updates = if (first) firstUpdates else LinkedBlockingQueue<() -> MutedRoster?>()
            val initial = if (first) roster else roster.copy(
                members = listOf(roster.members.single().copy(name = "Replacement listener")),
            )
            val stopped = AtomicBoolean()
            object : SerializedAdmission.RetainedAttempt {
                private var revision = 0uL

                override fun nextRoster(): SerializedAdmission.RosterUpdate? {
                    if (revision == 0uL) return SerializedAdmission.RosterUpdate(++revision, initial)
                    if (first) {
                        when (revision) {
                            2uL -> movePublished.countDown()
                            3uL -> returnPublished.countDown()
                        }
                    }
                    val next = checkNotNull(updates.poll(10, TimeUnit.SECONDS))() ?: return null
                    return SerializedAdmission.RosterUpdate(++revision, next)
                }

                override fun requestStop() {
                    stopped.set(true)
                    currentSession.compareAndSet(issuer, null)
                    stops.incrementAndGet()
                    updates.add { null }
                }

                override fun awaitEnd(): CloseResult {
                    currentSession.compareAndSet(issuer, null)
                    ends.incrementAndGet()
                    return if (stopped.get()) CloseResult.STOPPED else CloseResult.FAILED
                }
            }
        })
        val selected = mutableStateOf<Long?>(null)
        val checkedChannels = mutableListOf<Long?>()
        lateinit var mountedStop: () -> Unit
        compose.setContent {
            LiveClient(
                port = port,
                selectableChannel = { state ->
                    assertEquals(Looper.getMainLooper(), Looper.myLooper())
                    val current = state.channels.singleOrNull { it.members.any(LiveMember::self) }?.id
                    checkedChannels.add(current)
                    current?.takeIf { it == roster.channel }
                },
                onChannelSelected = { selected.value = it },
                connectedContent = if (selected.value == roster.channel) { disconnect ->
                    SideEffect { mountedStop = disconnect }
                    val issuer = currentSession.get()
                    fun isStopOwnerCurrent() = issuer != null && currentSession.get() === issuer &&
                        selected.value == roster.channel && mountedStop === disconnect
                    InteractiveChannelChatScreen(
                        conversation = null,
                        admittedScope = null,
                        session = issuer,
                        currentSession = currentSession::get,
                        currentText = { LiveChatTextSnapshot(null, null, null) },
                        textDestination = null,
                        activeCall = null,
                        onSend = { _, _ -> error("Send requires chat access") },
                        isStopOwnerCurrent = ::isStopOwnerCurrent,
                        onStop = { source ->
                            if (source === issuer && isStopOwnerCurrent()) {
                                disconnect()
                                selected.value = null
                                true
                            } else false
                        },
                        recoverFailedDraft = { _, _, _ -> null },
                    )
                } else null,
            )
        }

        compose.onNodeWithText("Connect muted").assertIsDisplayed()
        assertEquals(0, opens.get())
        compose.onNodeWithTag("live-selectable-channel").assertDoesNotExist()
        compose.onNodeWithText("Connect muted").performClick()
        compose.waitUntil(timeoutMillis = 5_000) { compose.onNodeWithTag("live-location").isDisplayed() }
        compose.assertRosterRowsDisplayed("Sample room", "Initial listener")
        compose.onNodeWithTag("live-self").assertIsDisplayed()
        compose.onNode(liveRosterList).performScrollToNode(hasText("Decoy room"))
        compose.onNode(hasText("Decoy room") and hasClickAction()).assertDoesNotExist()
        compose.onNodeWithContentDescription("Channel message").assertDoesNotExist()
        compose.onNode(liveRosterList).performScrollToNode(hasTestTag("live-selectable-channel"))
        val selectableRow = compose.onNodeWithTag("live-selectable-channel")
        val staleClick = checkNotNull(selectableRow.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        val movedRoster = roster.copy(channel = 2, members = listOf(roster.members.single().copy(channel = 2)))
        compose.runOnUiThread {
            firstUpdates.add { movedRoster }
            // The worker reaches its next read after posting the move. This block still owns the main thread.
            check(movePublished.await(5, TimeUnit.SECONDS))
            checkedChannels.clear()
            staleClick()
            assertEquals(listOf(roster.channel), checkedChannels)
            assertEquals(null, selected.value)
        }
        compose.assertRosterRowsDisplayed("Decoy room", "Initial listener")
        firstUpdates.add { roster }
        check(returnPublished.await(5, TimeUnit.SECONDS))
        compose.onNode(liveRosterList).performScrollToNode(hasTestTag("live-selectable-channel"))
        selectableRow.performClick()
        compose.assertRosterHidden()
        compose.onNodeWithContentDescription("Channel message").assertDoesNotExist()
        compose.onNodeWithText("Send").assertDoesNotExist()
        val stop = compose.onNodeWithContentDescription("Stop connection").assertIsDisplayed()
        val staleStop = compose.runOnIdle { mountedStop }
        stop.performClick()

        compose.waitUntil(timeoutMillis = 5_000) { compose.onNodeWithText("Disconnected").isDisplayed() }
        assertEquals(1, opens.get())
        assertEquals(1, stops.get())
        assertEquals(1, ends.get())

        compose.onNodeWithText("Connect muted").performClick()
        compose.waitUntil(timeoutMillis = 5_000) { compose.onNodeWithTag("live-location").isDisplayed() }
        compose.assertRosterRowsDisplayed("Sample room", "Replacement listener", "Initial listener")
        compose.onNode(liveRosterList).performScrollToNode(hasTestTag("live-selectable-channel"))
        selectableRow.performClick()
        stop.assertIsDisplayed()
        val replacement = checkNotNull(currentSession.get())
        compose.runOnIdle {
            // Replay the mounted client's callback past the chat screen's issuer check.
            staleStop()
            assertSame(replacement, currentSession.get())
        }
        assertEquals(2, opens.get())
        assertEquals(1, stops.get())
        assertEquals(1, ends.get())

        stop.assertIsDisplayed().performClick()
        compose.waitUntil(timeoutMillis = 5_000) { compose.onNodeWithText("Disconnected").isDisplayed() }
        assertEquals(2, opens.get())
        assertEquals(2, stops.get())
        assertEquals(2, ends.get())
    }

    @Test
    fun stopRejectsStaleClickAndSameChannelReconnectAcceptsFreshClick() {
        val port = TestPort()
        val selections = mutableListOf<Long>()
        compose.setContent {
            LiveClient(
                port = port,
                selectableChannel = { state -> state.channels.singleOrNull()?.id },
                onChannelSelected = { selections.add(it) },
                connectedContent = null,
            )
        }
        val first = connect(port)
        val firstOwner = TestOwner()
        first.events.connected(firstOwner, snapshot("Initial listener"))
        val selectable = hasTestTag("live-selectable-channel")
        compose.onNode(liveRosterList).performScrollToNode(selectable)
        val row = compose.onNode(selectable)
        val staleClick = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        val stop = compose.onNodeWithText("Stop connection")
        val stopClick = checkNotNull(stop.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        compose.runOnIdle {
            stopClick()
            // Replay the old action while its row is still attached.
            staleClick()
            assertEquals(emptyList<Long>(), selections)
        }
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, firstOwner.closes.get())

        val second = connect(port)
        val secondOwner = TestOwner()
        second.events.connected(secondOwner, snapshot("Replacement listener"))
        compose.onNode(liveRosterList).performScrollToNode(selectable)
        compose.onNode(selectable).performClick()
        assertEquals(listOf(1L), compose.runOnIdle { selections.toList() })
        compose.onNodeWithText("Stop connection").performClick()
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, secondOwner.closes.get())
    }

    @Test
    fun browserSelectionIsSingleUseAcrossDeclineChatAndBrowserReturn() {
        val port = TestPort()
        val issuer = LiveChatSession()
        val inChat = mutableStateOf(false)
        var navigate = false
        var duringEligibility: () -> Unit = {}
        var duringSelection: () -> Unit = {}
        lateinit var currentStop: () -> Unit
        val selections = mutableListOf<Long>()
        compose.setContent {
            LiveClient(
                port = port,
                selectableChannel = { state ->
                    duringEligibility()
                    state.channels.singleOrNull()?.id
                },
                onChannelSelected = {
                    selections.add(it)
                    if (navigate) inChat.value = true
                    duringSelection()
                },
                connectedContent = null,
                selectionIssuer = { events -> issuer.takeIf { port.requests.singleOrNull()?.events === events } },
                attemptContent = { disconnect, _ ->
                    if (inChat.value) {
                        SideEffect { currentStop = disconnect }
                        Layout({}, Modifier.testTag("mounted-chat")) { _, constraints ->
                            layout(constraints.maxWidth, constraints.maxHeight) {}
                        }
                        true
                    } else false
                },
            )
        }
        val owner = TestOwner()
        connect(port).events.connected(owner, snapshot("Sample listener"))
        val selectable = hasTestTag("live-selectable-channel")
        val row = compose.onNode(selectable)
        fun choose(openChat: Boolean, count: Int): () -> Boolean {
            compose.onNode(liveRosterList).performScrollToNode(selectable)
            val click = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
            compose.runOnIdle {
                navigate = openChat
                duringEligibility = { duringEligibility = {}; click() }
                duringSelection = { duringSelection = {}; click() }
                click()
                click() // The old row is still attached here, even when chat was requested.
                assertEquals(List(count) { 1L }, selections)
            }
            return click
        }

        choose(openChat = false, count = 1)
        val oldClick = choose(openChat = true, count = 2)
        compose.onNodeWithTag("mounted-chat").assertIsDisplayed()
        row.assertDoesNotExist()
        compose.runOnIdle {
            oldClick()
            assertEquals(listOf(1L, 1L), selections)
            inChat.value = false
        }
        compose.onNode(liveRosterList).assertIsDisplayed()
        compose.runOnIdle {
            oldClick()
            assertEquals(listOf(1L, 1L), selections)
        }
        choose(openChat = true, count = 3)
        compose.onNodeWithTag("mounted-chat").assertIsDisplayed()
        assertEquals(1, compose.runOnIdle { port.requests.size })
        assertEquals(0, owner.closes.get())
        compose.runOnIdle { currentStop() }
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, owner.closes.get())
    }

    @Test
    fun staleChatStopCannotDisconnectSamePortSameChannelReconnect() {
        val port = TestPort()
        val chatSession = mutableStateOf(LiveChatSession())
        lateinit var renderedStop: () -> Unit
        compose.setContent {
            LiveClient(
                port = port,
                selectableChannel = { null },
                onChannelSelected = {},
                connectedContent = { disconnect ->
                    SideEffect { renderedStop = disconnect }
                    val request = port.requests.last()
                    val issuer = chatSession.value
                    fun isStopOwnerCurrent() = port.requests.lastOrNull() === request &&
                        renderedStop === disconnect && chatSession.value === issuer
                    InteractiveChannelChatScreen(
                        conversation = null,
                        admittedScope = null,
                        session = issuer,
                        currentSession = { chatSession.value },
                        currentText = { LiveChatTextSnapshot(null, null, null) },
                        textDestination = null,
                        activeCall = null,
                        onSend = { _, _ -> error("Send requires chat access") },
                        isStopOwnerCurrent = ::isStopOwnerCurrent,
                        onStop = { source ->
                            if (source === issuer && isStopOwnerCurrent()) {
                                disconnect()
                                true
                            } else false
                        },
                        recoverFailedDraft = { _, _, _ -> null },
                    )
                },
            )
        }

        val roster = snapshot("Sample listener")
        val firstOwner = TestOwner()
        connect(port).events.connected(firstOwner, roster)
        val stop = compose.onNodeWithContentDescription("Stop connection")
        stop.assertIsDisplayed()
        val staleStop = compose.runOnIdle { renderedStop }
        stop.performClick()
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, firstOwner.closes.get())

        val second = connect(port)
        val secondOwner = TestOwner()
        compose.runOnIdle {
            staleStop()
            assertEquals(0, second.cancels)
            chatSession.value = LiveChatSession()
        }
        second.events.connected(secondOwner, roster)
        stop.assertIsDisplayed()
        // Replay the callback supplied to the old chat, past the chat screen's issuer check.
        compose.runOnIdle { staleStop() }
        assertEquals(0, secondOwner.closes.get())
        stop.assertIsDisplayed().performClick()
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, secondOwner.closes.get())
    }

    @Test
    fun cachedSelectionSurvivesUnchangedPlacementButRejectsQueuedMoveAwayAndBack() {
        val port = TestPort()
        val selections = mutableListOf<Long>()
        compose.setContent {
            LiveClient(
                port = port,
                selectableChannel = { state ->
                    state.channels.singleOrNull { it.id == 1L && it.members.any(LiveMember::self) }?.id
                },
                onChannelSelected = { selections.add(it) },
                connectedContent = null,
            )
        }
        val request = connect(port)
        val initial = snapshot("Initial listener")
        val decoy = LiveChannel(2, null, "Decoy room", emptyList())
        val roster = initial.copy(channels = initial.channels + decoy)
        request.events.connected(TestOwner(), roster)
        val selectable = hasTestTag("live-selectable-channel")
        compose.onNode(liveRosterList).performScrollToNode(selectable)
        val row = compose.onNode(selectable)
        val cachedClick = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        val room = initial.channels.single()
        val renamed = room.members.single().copy(name = "Renamed listener")
        val unchangedPlacement = roster.copy(channels = listOf(room.copy(members = listOf(renamed)), decoy))
        val moved = roster.copy(
            channels = listOf(room.copy(members = emptyList()), decoy.copy(members = listOf(renamed))),
        )

        compose.mainClock.autoAdvance = false
        try {
            compose.runOnIdle {
                request.events.snapshot(unchangedPlacement)
                cachedClick()
                assertEquals(emptyList<Long>(), selections)
            }
            // The posted delivery runs before this action, with recomposition still paused.
            compose.runOnUiThread {
                cachedClick()
                assertEquals(listOf(1L), selections)
                selections.clear()
            }
        } finally {
            compose.mainClock.autoAdvance = true
        }
        compose.assertRosterRowsDisplayed("Sample room", "Renamed listener")
        compose.onNode(liveRosterList).performScrollToNode(selectable)
        val beforeMove = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        compose.runOnIdle {
            // Both callbacks queue while the main thread is still inside this block.
            request.events.snapshot(moved)
            request.events.snapshot(unchangedPlacement)
            beforeMove()
            assertEquals(emptyList<Long>(), selections)
        }
        row.performClick()
        assertEquals(listOf(1L), compose.runOnIdle { selections.toList() })
    }

    @Test
    fun cachedPeerDependentSelectionRejectsSingleAndCoalescedDepartures() {
        val port = TestPort()
        val selections = mutableListOf<Long>()
        var evaluatedRoster: LiveSessionState? = null
        val peer = LiveMember(2, "Sample peer", self = false)
        val peerAbsent = snapshot("Sample listener")
        val room = peerAbsent.channels.single()
        val peerPresent = peerAbsent.copy(channels = listOf(room.copy(members = room.members + peer)))
        compose.setContent {
            LiveClient(
                port = port,
                selectableChannel = { state ->
                    assertEquals(Looper.getMainLooper(), Looper.myLooper())
                    evaluatedRoster = state
                    state.channels.singleOrNull { channel -> channel.members.any { it.id == peer.id } }?.id
                },
                onChannelSelected = { selections.add(it) },
                connectedContent = null,
            )
        }

        val request = connect(port)
        request.events.connected(TestOwner(), peerPresent)
        val selectable = hasTestTag("live-selectable-channel")
        compose.onNode(liveRosterList).performScrollToNode(selectable)
        val row = compose.onNode(selectable)
        val cachedClick = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)

        // Let each posted roster delivery run while the original clickable stays attached.
        compose.mainClock.autoAdvance = false
        try {
            compose.runOnUiThread {
                request.events.snapshot(peerAbsent)
                cachedClick()
                assertEquals(peerPresent, evaluatedRoster)
                assertEquals(emptyList<Long>(), selections)
            }
            compose.runOnUiThread {
                cachedClick()
                assertEquals(peerAbsent, evaluatedRoster)
                assertEquals(emptyList<Long>(), selections)
                request.events.snapshot(peerPresent)
            }
            compose.runOnUiThread {
                cachedClick()
                assertEquals(peerPresent, evaluatedRoster)
                assertEquals(emptyList<Long>(), selections)
            }
        } finally {
            compose.mainClock.autoAdvance = true
        }
        compose.onNode(liveRosterList).performScrollToNode(selectable)
        row.performClick()
        compose.runOnIdle {
            assertEquals(listOf(room.id), selections)
            selections.clear()
        }

        val regrantedClick = checkNotNull(row.fetchSemanticsNode().config[SemanticsActions.OnClick].action)
        compose.runOnIdle {
            request.events.snapshot(peerAbsent)
            request.events.snapshot(peerPresent)
            regrantedClick()
            assertEquals(emptyList<Long>(), selections)
        }

        row.performClick()
        assertEquals(listOf(room.id), compose.runOnIdle { selections.toList() })

        request.events.snapshot(peerAbsent)
        compose.assertRosterRowsDisplayed("Sample room", "Sample listener", "Sample peer")
        compose.onNode(liveRosterList).performScrollToNode(hasText(room.name) and hasText("Current channel"))
        row.assertDoesNotExist()
    }

    @Test
    fun pauseStopPortReplacementAndDisposalRetireTheOwnedSession() {
        val first = TestPort()
        val replacement = TestPort()
        val port = mutableStateOf<NativeSessionPort?>(first, referentialEqualityPolicy())
        val host = compose.runOnUiThread {
            TestLifecycleOwner().apply { lifecycle.currentState = Lifecycle.State.RESUMED }
        }
        compose.setContent {
            CompositionLocalProvider(LocalLifecycleOwner provides host) {
                port.value?.let { LiveClient(it) }
            }
        }

        val interrupted = connect(first)
        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.STARTED }
        assertEquals(1, compose.runOnIdle { interrupted.cancels })
        // A stale click during pause cannot start a new admission.
        compose.onNodeWithText("Connect muted").performClick()
        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.RESUMED }
        assertEquals(1, compose.runOnIdle { first.requests.size })

        val beforeStop = connect(first)
        lateinit var acknowledgeClose: (CloseResult) -> Unit
        val oldOwner = TestOwner { acknowledgeClose = it }
        beforeStop.events.connected(oldOwner, snapshot("Before stop"))
        compose.assertRosterRowsDisplayed("Sample room", "Before stop")
        compose.runOnIdle {
            beforeStop.events.snapshot(snapshot("Queued before stop"))
            host.lifecycle.currentState = Lifecycle.State.CREATED
        }
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()
        compose.assertRosterHidden("Before stop")
        assertEquals(1, oldOwner.closes.get())
        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.RESUMED }
        compose.onNodeWithText("Connect muted").assertDoesNotExist()
        assertEquals(2, compose.runOnIdle { first.requests.size })
        compose.assertRosterHidden("Queued before stop")
        acknowledgeClose(CloseResult.STOPPED)
        compose.onNodeWithText("Disconnected").assertIsDisplayed()

        val replaced = connect(first)
        compose.runOnIdle { port.value = replacement }
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, compose.runOnIdle { replaced.cancels })
        assertEquals(0, compose.runOnIdle { replacement.requests.size })

        val current = connect(replacement)
        val newOwner = TestOwner()
        current.events.connected(newOwner, snapshot("Replacement listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Replacement listener")
        val stale = TestOwner()
        replaced.events.connected(stale, snapshot("Replaced listener"))
        assertEquals(1, stale.closes.get())
        compose.assertRosterRowsDisplayed("Sample room", "Replacement listener", "Replaced listener")

        compose.runOnIdle { port.value = null }
        compose.waitForIdle()
        assertEquals(1, newOwner.closes.get())
        current.events.snapshot(snapshot("Disposed listener"))
        compose.runOnIdle { port.value = replacement }
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        compose.assertRosterHidden("Disposed listener")
        assertEquals(1, compose.runOnIdle { replacement.requests.size })
    }

    @Test
    fun mountedResumeReconcilesRejectedStopAcknowledgement() {
        val port = TestPort()
        val queue = RejectingUiQueue()
        val host = mountWithQueue(port, queue)
        lateinit var acknowledgeClose: (CloseResult) -> Unit
        val owner = TestOwner { acknowledgeClose = it }
        connect(port).events.connected(owner, snapshot("Initial listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Initial listener")
        compose.onNodeWithText("Stop connection").performClick()
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()
        compose.onNodeWithText("Stop connection").assertDoesNotExist()
        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.STARTED }

        queue.rejectNext()
        acknowledgeClose(CloseResult.STOPPED)
        assertEquals(1, queue.rejections.get())
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()

        compose.runOnIdle { host.lifecycle.currentState = Lifecycle.State.RESUMED }
        compose.onNodeWithText("Disconnected").assertIsDisplayed()
        assertEquals(1, owner.closes.get())
        assertEquals(1, compose.runOnIdle { port.requests.size })
    }

    @Test
    fun mountedResumeClearsRejectedRosterAndWaitsForRetirement() {
        val port = TestPort()
        val queue = RejectingUiQueue()
        val host = mountWithQueue(port, queue)
        lateinit var acknowledgeClose: (CloseResult) -> Unit
        val owner = TestOwner { acknowledgeClose = it }
        val request = connect(port)
        request.events.connected(owner, snapshot("Initial listener"))
        compose.assertRosterRowsDisplayed("Sample room", "Initial listener")

        queue.rejectNext()
        request.events.snapshot(snapshot("Undeliverable listener"))
        assertEquals(1, queue.rejections.get())
        assertEquals(1, owner.closes.get())
        compose.assertRosterRowsDisplayed("Sample room", "Initial listener", "Undeliverable listener")

        compose.runOnIdle {
            host.lifecycle.currentState = Lifecycle.State.STARTED
            host.lifecycle.currentState = Lifecycle.State.RESUMED
        }
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()
        compose.assertRosterHidden("Initial listener", "Undeliverable listener")
        compose.onNodeWithText("Connect muted").assertDoesNotExist()

        queue.rejectNext()
        acknowledgeClose(CloseResult.STOPPED)
        assertEquals(2, queue.rejections.get())
        compose.onNodeWithText("Disconnecting").assertIsDisplayed()
        compose.runOnIdle {
            host.lifecycle.currentState = Lifecycle.State.STARTED
            host.lifecycle.currentState = Lifecycle.State.RESUMED
        }
        compose.onNodeWithText("Connection failed").assertIsDisplayed()
        assertEquals(1, owner.closes.get())
        assertEquals(1, compose.runOnIdle { port.requests.size })
    }

    private fun mountWithQueue(port: TestPort, queue: Executor): TestLifecycleOwner {
        val host = compose.runOnUiThread {
            TestLifecycleOwner().apply { lifecycle.currentState = Lifecycle.State.RESUMED }
        }
        compose.setContent {
            CompositionLocalProvider(LocalLifecycleOwner provides host) {
                LiveClient(port, { null }, {}, null, callbackQueue = queue)
            }
        }
        return host
    }

    private fun connect(port: TestPort): Request {
        compose.onNodeWithText("Connect muted").performClick()
        compose.onNodeWithText("Cancel connection").assertIsDisplayed()
        return compose.runOnIdle { port.requests.last() }
    }

    private fun snapshot(listener: String) = LiveSessionState(
        phase = LinkPhase.Connected,
        channels = listOf(LiveChannel(1, null, "Sample room", listOf(LiveMember(1, listener, true)))),
        muted = true,
    )

    private class TestLifecycleOwner : LifecycleOwner {
        override val lifecycle = LifecycleRegistry(this)
    }

    private class RejectingUiQueue : Executor {
        private val main = Handler(Looper.getMainLooper())
        private val rejectNextPost = AtomicBoolean()
        val rejections = AtomicInteger()

        fun rejectNext() {
            check(rejectNextPost.compareAndSet(false, true))
        }

        override fun execute(command: Runnable) {
            if (rejectNextPost.compareAndSet(true, false) || !main.post(command)) {
                rejections.incrementAndGet()
                throw RejectedExecutionException()
            }
        }
    }

    // Different owners can use equal configuration.
    private data class TestPort(val configuration: Int = 1) : NativeSessionPort {
        val requests = mutableListOf<Request>()

        override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            return Request(events).also { requests.add(it) }
        }
    }

    private class Request(val events: NativeSessionPort.Events) : NativeSessionPort.Admission {
        var cancels = 0
            private set

        override fun cancel() {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            cancels++
        }

        override fun close(onClosed: (CloseResult) -> Unit) {
            cancel()
            onClosed(CloseResult.STOPPED)
        }
    }

    private class TestOwner(
        val acknowledge: ((CloseResult) -> Unit) -> Unit = { it(CloseResult.STOPPED) },
    ) : NativeSessionPort.Owner {
        val closes = AtomicInteger()

        override fun close(onClosed: (CloseResult) -> Unit) {
            closes.incrementAndGet()
            acknowledge(onClosed)
        }
    }
}

private val liveRosterList = SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex)

internal fun SemanticsNodeInteractionsProvider.assertRosterRowsDisplayed(
    channel: String,
    member: String,
    vararg staleLabels: String,
) {
    val roster = onNode(liveRosterList)
    if (staleLabels.isNotEmpty()) {
        // Check the location at the top, then the channel and member rows that reuse the old keys.
        roster.performScrollToIndex(0)
        staleLabels.forEach { onNodeWithText(it).assertDoesNotExist() }
    }
    for (row in listOf(hasText(channel) and hasText("Current channel"), hasText(member))) {
        roster.performScrollToNode(row)
        onNode(row).assertIsDisplayed()
        staleLabels.forEach { onNodeWithText(it).assertDoesNotExist() }
    }
}

internal fun SemanticsNodeInteractionsProvider.assertRosterHidden(vararg labels: String) {
    onNode(liveRosterList).assertDoesNotExist()
    labels.forEach { onNodeWithText(it).assertDoesNotExist() }
}
