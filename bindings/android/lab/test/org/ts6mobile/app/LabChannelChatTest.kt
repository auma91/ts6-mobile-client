package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveChannelChatEvent
import org.ts6mobile.feature.LiveChannelChatState
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSendStatus
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

class LabChannelChatTest {
    @Test
    fun opensOnlyWithExplicitAdmissionAndAnUnambiguousMutedPairInTheCurrentRoom() {
        val view = current()
        val room = view.session.channels.single()
        val peer = room.members.last()
        val cases = listOf(
            view.copy(isolatedPairEnabled = false),
            view.copy(admission = null),
            view.copy(session = view.session.copy(muted = false)),
            view.copy(session = view.session.copy(phase = LinkPhase.Connecting)),
            current(room.copy(id = 99)),
            current(room.copy(members = listOf(local, peer.copy(id = 99)))),
            current(room.copy(members = listOf(local.copy(self = false), peer.copy(self = true)))),
            current(room.copy(members = room.members + LiveMember(99, "Extra", false))),
            view.copy(session = view.session.copy(channels = listOf(room, room))),
            view.copy(session = view.session.copy(channels = listOf(room, LiveChannel(99, null, "Other", listOf(peer))))),
            view.copy(admission = admission.copy(placement = placement.copy(verifiedRemote = placement.local))),
        )
        for (invalid in cases) {
            val fixture = Fixture(invalid)
            assertNull(fixture.open())
            assertEquals(0, fixture.retirements)
            assertTrue(fixture.worker.isEmpty())
        }
    }

    @Test
    fun sendsOnceAndPublishesOnlyOneVerifiedRemoteAfterExplicitUiPolling() {
        val fixture = Fixture()
        val chat = checkNotNull(fixture.open())
        val initial = checkNotNull(chat.state.conversation)
        assertEquals("Lab", initial.channelName)
        assertEquals("Local", initial.localName)
        assertEquals("Peer", initial.remoteName)
        assertEquals(request, initial.requestId)
        assertFalse(chat.poll())

        chat.onEvent(send.copy(scope = scope.copy(channel = LiveChatChannel(99))))
        chat.onEvent(send.copy(requestId = LiveChatRequestId(99)))
        assertTrue(fixture.worker.isEmpty())
        chat.onEvent(send)
        chat.onEvent(send.copy(text = "Duplicate"))
        assertEquals(LiveChatSendStatus.Pending, chat.sendStatus())
        assertNull(chat.state.conversation?.requestId)
        assertTrue(fixture.port.sent.isEmpty())
        fixture.port.accept = {
            fixture.view = fixture.view.copy(admission = admission.copy(requestId = null))
            true
        }
        fixture.worker.runNext()
        chat.refresh()
        assertEquals(LiveChatSendStatus.Pending, chat.sendStatus())
        assertFalse(chat.poll())
        fixture.ui.runNext()
        assertEquals(LiveChatSendStatus.AcceptedLocally, chat.sendStatus())
        assertTrue(fixture.worker.isEmpty())

        assertTrue(chat.poll())
        assertFalse(chat.poll())
        fixture.worker.runNext()
        fixture.ui.runNext()
        assertEquals(1, chat.state.conversation?.messages?.size)
        fixture.port.reply = { "Verified response" }
        assertTrue(chat.poll())
        fixture.worker.runNext()
        assertEquals(1, chat.state.conversation?.messages?.size)
        fixture.ui.runNext()
        assertEquals(
            listOf(
                LiveChatMessage.Outgoing(send.text, LiveChatSendStatus.AcceptedLocally),
                LiveChatMessage.VerifiedRemote("Verified response"),
            ),
            chat.state.conversation?.messages,
        )
        assertFalse(chat.poll())
        chat.onEvent(send)
        assertEquals(listOf(send.text), fixture.port.sent)
        assertEquals(2, fixture.port.takes)
        assertTrue(fixture.worker.isEmpty())

        fixture.view = fixture.view.copy(session = LiveSessionState(LinkPhase.Disconnected))
        chat.refresh()
        assertEquals(LiveChannelChatState(), chat.state)
        assertEquals(chat.state, fixture.published.last())
        assertEquals(1, fixture.retirements)
    }

    @Test
    fun refreshUsesCurrentNamesAndAnObservedGrantRevocationCannotBeReplayed() {
        val fixture = Fixture()
        val chat = checkNotNull(fixture.open())
        fixture.view = current(LiveChannel(scope.channel.value, null, "Renamed", listOf(
            local.copy(name = "Same name"), remote.copy(name = "Same name"),
        ))).copy(admission = admission.copy(requestId = null))
        chat.refresh()
        val renamed = checkNotNull(chat.state.conversation)
        assertEquals("Renamed", renamed.channelName)
        assertEquals("Same name", renamed.localName)
        assertEquals("Same name", renamed.remoteName)
        assertNull(renamed.requestId)
        fixture.view = fixture.view.copy(admission = admission)
        chat.onEvent(send)
        assertTrue(fixture.worker.isEmpty())
        assertNull(chat.state.conversation?.requestId)
        assertEquals(0, fixture.retirements)
    }

    @Test
    fun refreshFencesAQueuedSendWhenTheGrantIsRevokedOrReplaced() {
        for (replacement in listOf(null, LiveChatRequestId(99))) {
            val fixture = Fixture()
            val chat = checkNotNull(fixture.open())
            chat.onEvent(send)
            assertEquals(LiveChatSendStatus.Pending, chat.sendStatus())

            fixture.view = fixture.view.copy(admission = admission.copy(requestId = replacement))
            chat.refresh()
            if (replacement != null) chat.onEvent(send.copy(requestId = replacement))
            fixture.view = current()
            chat.refresh()
            chat.onEvent(send)

            fixture.worker.runNext()
            fixture.ui.runNext()
            assertTrue(fixture.port.sent.isEmpty())
            assertEquals(LiveChatSendStatus.Failed, chat.sendStatus())
            assertNull(chat.state.conversation?.requestId)
            chat.onEvent(send)
            assertFalse(chat.poll())
            assertTrue(fixture.worker.isEmpty())

            chat.onEvent(LiveChannelChatEvent.Stop(scope))
            assertEquals(1, fixture.retirements)
        }
    }

    @Test
    fun matchingStopRetiresOnceAndDiscardsWorkBeforeTheWorkerRuns() {
        val fixture = Fixture()
        val chat = checkNotNull(fixture.open())
        chat.onEvent(send)
        chat.onEvent(LiveChannelChatEvent.Stop(scope.copy(epoch = LiveChatEpoch(99))))
        assertEquals(LiveChatSendStatus.Pending, chat.sendStatus())
        assertEquals(0, fixture.retirements)

        chat.onEvent(LiveChannelChatEvent.Stop(scope))
        chat.onEvent(LiveChannelChatEvent.Stop(scope))
        chat.close()
        fixture.worker.runNext()
        assertEquals(LiveChannelChatState(), chat.state)
        assertEquals(1, fixture.retirements)
        assertTrue(fixture.port.sent.isEmpty())
        assertTrue(fixture.ui.isEmpty())
    }

    @Test
    fun resultsRecheckPlacementAndPeerEvenWithoutAnInterveningRefresh() {
        for (replacement in listOf(
            current().copy(admission = admission.copy(placement = placement.copy(
                scope = scope.copy(epoch = LiveChatEpoch(99)),
            ))),
            current(LiveChannel(99, null, "Lab", listOf(local, remote))),
            current(LiveChannel(scope.channel.value, null, "Lab", listOf(local, remote.copy(id = 99)))),
        )) {
            val fixture = Fixture()
            val chat = checkNotNull(fixture.open())
            chat.onEvent(send)
            fixture.worker.runNext()
            fixture.view = replacement
            fixture.ui.runNext()
            assertEquals(LiveChannelChatState(), chat.state)
            assertEquals(chat.state, fixture.published.last())
            assertEquals(1, fixture.retirements)
            fixture.view = current()
            chat.refresh()
            chat.onEvent(send)
            assertFalse(chat.poll())
            assertTrue(fixture.worker.isEmpty())
        }
    }

    @Test
    fun stopsAfterRefusalOrAmbiguousSendWithoutRetrying() {
        val sends = listOf<Pair<() -> Boolean, LiveChatSendStatus>>(
            { false } to LiveChatSendStatus.Failed,
            { error("Synthetic send failure") } to LiveChatSendStatus.Uncertain,
        )
        for ((reply, status) in sends) {
            val fixture = Fixture().also { it.port.accept = reply }
            val chat = checkNotNull(fixture.open())
            chat.onEvent(send)
            fixture.worker.runNext()
            fixture.ui.runNext()
            assertEquals(status, chat.sendStatus())
            assertFalse(chat.poll())
            chat.onEvent(send)
            chat.onEvent(LiveChannelChatEvent.Stop(scope))
            assertEquals(1, fixture.retirements)
            assertEquals(LiveChannelChatState(), chat.state)
            assertEquals(listOf(send.text), fixture.port.sent)
        }
    }

    @Test
    fun receiveUncertaintyPreservesLocalAcceptanceAndKeepsStopAvailable() {
        val fixture = Fixture().also { it.port.reply = { error("Synthetic read failure") } }
        val chat = checkNotNull(fixture.open())
        chat.onEvent(send)
        fixture.worker.runNext()
        fixture.ui.runNext()
        assertTrue(chat.poll())
        fixture.worker.runNext()
        assertFalse(chat.receiveUncertain)
        val publications = fixture.published.size
        fixture.ui.runNext()
        assertTrue(chat.receiveUncertain)
        assertEquals(publications + 1, fixture.published.size)
        assertEquals(LiveChatSendStatus.AcceptedLocally, chat.sendStatus())
        assertFalse(chat.poll())
        chat.onEvent(LiveChannelChatEvent.Stop(scope))
        assertFalse(chat.receiveUncertain)
        assertEquals(1, fixture.retirements)
        assertEquals(LiveChannelChatState(), chat.state)
    }

    @Test
    fun dispatchRefusalAndMalformedInputConsumeTheGrantWithoutRetainingInput() {
        for (reject in listOf(false, true)) {
            val fixture = Fixture().also { it.worker.reject = reject }
            val chat = checkNotNull(fixture.open())
            val event = if (reject) send else send.copy(text = "x".repeat(4097))
            chat.onEvent(event)
            assertEquals(
                listOf(LiveChatMessage.Outgoing("", LiveChatSendStatus.Failed)),
                chat.state.conversation?.messages,
            )
            assertNull(chat.state.conversation?.requestId)
            fixture.worker.reject = false
            chat.onEvent(send)
            assertTrue(fixture.worker.isEmpty())
        }
    }

    private class Fixture(var view: LabChannelChat.Current = current()) {
        val worker = Queue()
        val ui = Queue()
        val port = Port()
        val published = mutableListOf<LiveChannelChatState>()
        var retirements = 0

        fun open() = LabChannelChat.create({ view }, port, worker, ui, { retirements++ }) { published.add(it) }
    }

    private class Queue : Executor {
        private val tasks = ArrayDeque<Runnable>()
        var reject = false

        override fun execute(command: Runnable) {
            if (reject) throw RejectedExecutionException()
            tasks.addLast(command)
        }

        fun isEmpty() = tasks.isEmpty()
        fun runNext() = tasks.removeFirst().run()
    }

    private class Port : ChannelTextPort {
        val sent = mutableListOf<String>()
        var takes = 0
        var accept: () -> Boolean = { true }
        var reply: () -> String? = { null }

        override fun sendChannel(text: String): Boolean {
            sent.add(text)
            return accept()
        }

        override fun takeChannel(): String? {
            takes++
            return reply()
        }
    }

    private fun LabChannelChat.sendStatus() =
        (state.conversation?.messages?.singleOrNull() as? LiveChatMessage.Outgoing)?.status

    private companion object {
        val scope = LiveChatScope(LiveChatEpoch(11), LiveChatChannel(21))
        val request = LiveChatRequestId(31)
        val local = LiveMember(41, "Local", true)
        val remote = LiveMember(51, "Peer", false)
        val placement = LabChannelChat.Placement(
            scope, LabChannelChat.MemberHandle(local.id), LabChannelChat.MemberHandle(remote.id),
        )
        val admission = LabChannelChat.Admission(placement, request)
        val send = LiveChannelChatEvent.Send(scope, request, "Synthetic message")

        fun current(room: LiveChannel = LiveChannel(scope.channel.value, null, "Lab", listOf(local, remote))) =
            LabChannelChat.Current(LiveSessionState(LinkPhase.Connected, listOf(room), muted = true), true, admission)
    }
}
