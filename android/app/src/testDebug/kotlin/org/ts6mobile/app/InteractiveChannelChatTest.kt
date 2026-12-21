package org.ts6mobile.app

import androidx.compose.runtime.snapshots.Snapshot
import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.FutureTask
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.feature.LiveChannelChatEvent.Send
import org.ts6mobile.feature.LiveChannelChatEvent.Stop
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatMessage.Outgoing
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSendStatus.AcceptedLocally
import org.ts6mobile.feature.LiveChatSendStatus.Failed
import org.ts6mobile.feature.LiveChatSendStatus.Pending
import org.ts6mobile.feature.LiveChatSession

class InteractiveChannelChatTest {
    private val worker = Queue()
    private val ui = Queue()
    private val conversations = mutableListOf<LiveChatConversation?>()
    private var observe: (LiveChatConversation?) -> Unit = {}
    private val port = TestPort()
    private val chat = requireNotNull(admit(port))

    @Test
    fun admissionRequiresVerifiedOwnerAndRefusesEverySend() {
        assertNull(admit(null))
        assertNull(admit(port, selectedChannel = LiveChatChannel(6)))
        assertEquals(LiveChatConversation(chat.scope, "Atrium", "Listener", "Peer", session = chat.session), chat.conversation)
        val wrongChannel = chat.scope.copy(channel = LiveChatChannel(6))
        assertFalse(chat.onEvent(Stop(wrongChannel)))
        assertFalse(chat.poll(wrongChannel))
        assertFalse(chat.onEvent(send().copy(scope = wrongChannel)))
        for (id in listOf(1L, 2L, Long.MAX_VALUE)) {
            assertFalse(chat.onEvent(send().copy(requestId = LiveChatRequestId(id))))
        }
        assertTrue(worker.isEmpty())
        assertTrue(conversations.isEmpty())
        assertTrue(chat.onEvent(Stop(chat.scope)))
    }

    private enum class IssuerChange { Scheduling, Worker, Delivery }

    @Test
    fun changedIssuerFencesNewQueuedAndPostedReads() {
        for (newIssuer in listOf(null, LiveChatSession())) {
            for (stage in IssuerChange.values()) {
                val owner = TestPort()
                val active = requireNotNull(admit(owner))
                val count = conversations.size
                owner.incoming.addLast("old message")
                if (stage == IssuerChange.Scheduling) owner.connection.session = newIssuer
                val queued = stage != IssuerChange.Scheduling
                assertEquals(queued, active.poll(active.scope))
                if (queued) {
                    if (stage == IssuerChange.Worker) owner.connection.session = newIssuer
                    worker.runNext()
                    if (stage == IssuerChange.Delivery) owner.connection.session = newIssuer
                    assertEquals(count, conversations.size)
                    assertNull(active.conversation)
                    ui.runNext()
                }
                assertNull(active.conversation)
                assertSame(active.session, owner.session)
                assertEquals(if (stage == IssuerChange.Delivery) 1 else 0, owner.takes)
                assertEquals(count, conversations.size)
                assertTrue(worker.isEmpty())
                assertTrue(ui.isEmpty())
            }
        }
    }

    @Test
    fun sendOnlyDenialAtAdmissionCanRegrantOnlyToAnOptedInSender() {
        val allowed = requireNotNull(port.destination).copy(sendAccess = TextAccess.Allowed)
        port.destination = allowed.copy(sendAccess = TextAccess.Denied)
        val receiver = object : InteractiveChannelChat.VerifiedInteractiveOwner by port {}
        val readOnly = listOf(
            requireNotNull(admit(port)),
            requireNotNull(admit(receiver, sendEnabled = true, connection = port.connection)),
        )
        val active = requireNotNull(admit(port, sendEnabled = true))
        val admissions = readOnly + active
        assertTrue(admissions.all { it.conversation != null && it.conversation?.requestId == null })
        assertFalse(active.onEvent(send(active)))
        port.destination = allowed
        admissions.forEach { it.updateScope(it.scope, rosterChanged = false) }
        assertTrue(readOnly.all { it.conversation?.requestId == null && !it.onEvent(send(it)) })
        assertTrue(worker.isEmpty())
        assertTrue(port.sendAttempts.isEmpty())

        val first = grant(active)
        assertEquals(LiveChatRequestId(1), first.requestId)
        port.sendResult = { true }
        assertTrue(active.onEvent(first))
        drain()
        assertEquals(listOf(first.text), port.sent)
        assertTrue(active.onEvent(Stop(active.scope)))
    }

    @Test
    fun admissionRequiresExplicitAccessForTheSelectedChannelAndSettledPlacement() {
        val owner = TestPort()
        val allowed = requireNotNull(owner.destination)
        for (unavailable in listOf(
            null,
            allowed.copy(readAccess = TextAccess.Unknown),
            allowed.copy(readAccess = TextAccess.Unknown, sendAccess = TextAccess.Allowed),
            allowed.copy(readAccess = TextAccess.Denied),
            allowed.copy(readAccess = TextAccess.MembershipRequired),
            allowed.copy(readAccess = TextAccess.MembershipRequired, actualSettledChannel = LiveChatChannel(6)),
            allowed.copy(actualSettledChannel = null),
            allowed.copy(selectedChannel = LiveChatChannel(6)),
        )) {
            owner.destination = unavailable
            assertNull(admit(owner))
            assertNull(admit(owner, sendEnabled = true))
        }
        assertEquals(0, owner.takes)
        assertTrue(worker.isEmpty())
    }

    @Test
    fun readsExplicitlyAllowedSelectionWhileSettledInAnotherChannel() {
        val actual = LiveChatChannel(6)
        val owner = TestPort().also {
            it.destination = requireNotNull(it.destination).copy(actualSettledChannel = actual)
            it.incoming.addLast("selected channel message")
        }
        val active = requireNotNull(admit(owner))
        assertFalse(active.poll(active.scope.copy(channel = actual)))
        active.updateScope(active.scope, rosterChanged = false)
        assertTrue(active.poll(active.scope))
        drain()
        assertEquals(listOf(VerifiedRemote("selected channel message")), active.conversation?.messages)
        assertEquals(listOf(owner.scope.channel), owner.readTargets)
        assertTrue(active.onEvent(Stop(active.scope)))
    }

    @Test
    fun pollsIndependentlyAndWaitsForDeliveryBeforePollingAgain() {
        assertTrue(chat.poll(chat.scope))
        assertFalse(chat.poll(chat.scope))
        worker.runNext()
        assertFalse(chat.poll(chat.scope))
        ui.runNext()
        assertTrue(conversations.isEmpty())
        poll("remote one")
        poll("remote two")
        assertEquals(listOf(VerifiedRemote("remote one"), VerifiedRemote("remote two")), messages())
        assertEquals(3, port.takes)
        assertTrue(conversations.all { it != null && it.requestId == null })
        assertFalse(chat.onEvent(send()))
        assertTrue(worker.isEmpty())
    }

    @Test
    fun keepsTheLatest64MessagesAndPublishesImmutableSnapshots() {
        poll("remote 0")
        val first = requireNotNull(chat.conversation)
        for (index in 1..69) poll("remote $index")
        assertEquals((6..69).map { VerifiedRemote("remote $it") }, messages())
        assertEquals(listOf(VerifiedRemote("remote 0")), first.messages)
        val mutation = runCatching { (first.messages as MutableList<LiveChatMessage>).clear() }
        assertTrue(mutation.exceptionOrNull() is UnsupportedOperationException)
    }
    @Test
    fun enforcesStrictUtf8AndByteLimitsOnReceive() {
        val boundary = "\uD83D\uDE00".repeat(1024)
        for (invalid in listOf("", "a\u0000b", "\uD800", "\uDC00", boundary + "x", "x".repeat(4097))) {
            poll(invalid)
            assertTrue(messages().isEmpty())
            assertTrue(conversations.isEmpty())
        }
        poll(boundary)
        assertEquals(listOf(VerifiedRemote(boundary)), messages())
    }

    @Test
    fun rosterChangeRevokesReadsAndPreservesOneStop() {
        assertInvalidation(canStop = true) { active, _ -> changeRoster(active) }
        assertInvalidation(canStop = true) { active, owner ->
            owner.destination = null
            active.updateScope(active.scope, rosterChanged = false)
            changeRoster(active)
        }
    }

    @Test
    fun destinationLossRevokesReadsAndPreservesOneStop() {
        val allowed = requireNotNull(port.destination)
        for (unavailable in listOf(
            allowed.copy(readAccess = TextAccess.Denied),
            allowed.copy(readAccess = TextAccess.MembershipRequired, actualSettledChannel = LiveChatChannel(6)),
            allowed.copy(actualSettledChannel = null),
        )) {
            assertInvalidation(canStop = true) { active, owner ->
                owner.destination = unavailable
                active.updateScope(active.scope, rosterChanged = false)
            }
        }
    }

    @Test
    fun readRevalidatesScopeAndDestinationWithoutAnUpdate() {
        val invalidate = listOf<(TestPort) -> Unit>(
            { it.scope = it.scope.copy(epoch = LiveChatEpoch(20)) },
            { it.destination = null },
            { it.destination = requireNotNull(it.destination).copy(actualSettledChannel = null) },
            { it.destination = requireNotNull(it.destination).copy(readAccess = TextAccess.Unknown) },
            {
                it.destination = requireNotNull(it.destination).copy(
                    readAccess = TextAccess.Unknown, sendAccess = TextAccess.Allowed,
                )
            },
            { it.destination = requireNotNull(it.destination).copy(selectedChannel = LiveChatChannel(6)) },
        )
        for (revoke in invalidate) {
            for (stage in ReadStage.values()) {
                val owner = TestPort()
                val active = requireNotNull(admit(owner))
                val count = conversations.size
                owner.incoming.addLast("stale result")
                if (stage == ReadStage.Claimed) owner.beforeTake = { revoke(owner) }
                assertTrue(active.poll(active.scope))
                if (stage == ReadStage.Queued) revoke(owner)
                worker.runNext()
                if (stage == ReadStage.Posted) revoke(owner)
                ui.runNext()
                assertEquals(if (stage == ReadStage.Queued) 0 else 1, owner.takes)
                assertEquals(if (stage == ReadStage.Posted) 0 else 1, owner.incoming.size)
                assertNull(active.conversation)
                assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
                assertFalse(active.poll(active.scope))
                assertTrue(active.onEvent(Stop(active.scope)))
                assertFalse(active.onEvent(Stop(active.scope)))
            }
        }
    }

    @Test
    fun disconnectReplacementCloseAndConsumedStopRetireReadsAndStop() {
        val retirements = listOf<(InteractiveChannelChat) -> Unit>(
            { it.updateScope(null, rosterChanged = false) },
            { it.updateScope(it.scope.copy(channel = LiveChatChannel(6)), rosterChanged = false) },
            { it.close() },
            { assertTrue(it.onEvent(Stop(it.scope))) },
        )
        for (retire in retirements) {
            assertInvalidation(canStop = false) { active, _ -> retire(active) }
            assertInvalidation(canStop = false) { active, _ ->
                changeRoster(active)
                retire(active)
            }
        }
    }
    @Test
    fun sameChannelReplacementRejectsOldEventsAndFencesThePostedRead() {
        port.incoming.addLast("old posted message")
        assertTrue(chat.poll(chat.scope))
        worker.runNext()
        val replacement = requireNotNull(admit(TestPort()))
        assertEquals(chat.scope.channel, replacement.scope.channel)
        assertNotEquals(chat.scope.epoch, replacement.scope.epoch)
        chat.updateScope(replacement.scope, rosterChanged = false)
        ui.runNext()
        assertNull(chat.conversation)
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertFalse(replacement.onEvent(send()))
        assertFalse(replacement.onEvent(Stop(chat.scope)))
        assertFalse(replacement.poll(chat.scope))
        assertTrue(replacement.onEvent(Stop(replacement.scope)))
    }

    @Test
    fun readFailureRevokesImmediatelyAndAllowsOneStopBeforeOrAfterUiDelivery() {
        for (stopBeforeDelivery in listOf(false, true)) {
            val active = requireNotNull(admit(TestPort().also { it.readFails = true }))
            val count = conversations.size
            assertTrue(active.poll(active.scope))
            worker.runNext()
            assertNull(active.conversation)
            assertEquals(count, conversations.size)
            active.updateScope(active.scope, rosterChanged = false)
            assertFalse(active.poll(active.scope))
            assertFalse(active.onEvent(send(active)))

            val stop = Stop(active.scope)
            if (stopBeforeDelivery) assertTrue(active.onEvent(stop))
            ui.runNext()
            assertEquals(!stopBeforeDelivery, active.onEvent(stop))
            assertFalse(active.onEvent(stop))
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
        }
    }
    @Test
    fun disconnectFencesAPostedReadFailureNotification() {
        port.readFails = true
        assertTrue(chat.poll(chat.scope))
        worker.runNext()
        chat.updateScope(null, rosterChanged = false)
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
        ui.runNext()
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
        assertFalse(chat.onEvent(Stop(chat.scope)))
    }
    @Test
    fun rejectedWorkerReadCannotRunOrBlockASeparateRetry() {
        worker.reject = true
        assertFalse(chat.poll(chat.scope))
        worker.reject = false
        assertTrue(chat.poll(chat.scope))
        worker.runNext()
        assertEquals(0, port.takes)
        assertTrue(ui.isEmpty())
        drain()
        assertEquals(1, port.takes)
        assertTrue(conversations.isEmpty())
    }
    @Test
    fun rejectedUiDeliveryRevokesReadsAndFencesTheRejectedTask() {
        for (readFails in listOf(false, true)) {
            val count = conversations.size
            val owner = TestPort().also {
                it.readFails = readFails
                it.incoming.addLast("undeliverable")
            }
            val active = requireNotNull(admit(owner))
            ui.reject = true
            assertTrue(active.poll(active.scope))
            worker.runNext()
            ui.reject = false
            assertNull(active.conversation)
            assertFalse(active.poll(active.scope))
            ui.runNext()
            assertEquals(count, conversations.size)
            assertTrue(active.onEvent(Stop(active.scope)))
            assertFalse(active.onEvent(Stop(active.scope)))
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
        }
    }
    @Test
    fun throwingObserverCannotStrandReadsOrInterruptStop() {
        observe = { error("synthetic observer failure") }
        poll("first")
        poll("second")
        assertEquals(listOf(VerifiedRemote("first"), VerifiedRemote("second")), messages())
        assertTrue(chat.onEvent(Stop(chat.scope)))
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertNull(chat.conversation)
        assertNull(conversations.last())
    }

    @Test
    fun reentrantStopFromThrowingObserverFencesTheNextRead() {
        val stop = Stop(chat.scope)
        observe = { projection ->
            if (projection != null) assertTrue(chat.poll(chat.scope))
            assertEquals(projection != null, chat.onEvent(stop))
            error("synthetic observer failure")
        }
        poll("observed")
        worker.runNext()
        assertEquals(1, port.takes)
        assertTrue(ui.isEmpty())
        assertNull(chat.conversation)
        assertFalse(chat.onEvent(stop))
        assertEquals(2, conversations.size)
        assertNull(conversations.last())
    }

    @Test
    fun receiveOnlyProjectionsKeepTheIssuingSessionUntilReplacement() {
        assertSame(port.session, chat.session)
        assertSame(port.session, chat.conversation?.session)
        poll("first")
        poll("second")
        assertEquals(2, conversations.size)
        for (projection in conversations) assertSame(chat.session, projection?.session)
        assertSame(chat.session, chat.conversation?.session)

        chat.updateScope(chat.scope, rosterChanged = true)
        assertNull(chat.conversation)
        chat.close()
        val readmitted = requireNotNull(admit(port))
        assertSame(chat.session, readmitted.session)
        assertSame(port.session, readmitted.conversation?.session)
        assertTrue(chat.scope != readmitted.scope)
        assertFalse(readmitted.onEvent(Stop(chat.scope)))
        assertFalse(readmitted.poll(chat.scope))
        assertTrue(readmitted.onEvent(Stop(readmitted.scope)))

        val replacementOwner = TestPort()
        val replacement = requireNotNull(admit(replacementOwner))
        assertNotSame(chat.session, replacement.session)
        assertSame(replacementOwner.session, replacement.conversation?.session)
    }

    @Test
    fun oldBridgeRejectsItsOwnStopAfterConnectionReplacementWithOrWithoutTextAccess() {
        for (textRevoked in listOf(false, true)) {
            val connection = TestConnection()
            val oldOwner = TestPort(connection)
            val old = requireNotNull(admit(oldOwner))
            val stop = Stop(old.scope)
            val count = conversations.size
            oldOwner.incoming.addLast("old posted message")
            assertTrue(old.poll(old.scope))
            worker.runNext()
            if (textRevoked) {
                oldOwner.destination = null
                old.updateScope(old.scope, rosterChanged = false)
                assertNull(old.conversation)
            }

            connection.session = LiveChatSession()
            val replacement = requireNotNull(admit(TestPort(connection)))
            val replacementProjection = replacement.conversation
            assertSame(old.session, oldOwner.session)
            assertNotSame(old.session, replacement.session)
            assertNull(admit(oldOwner))
            assertFalse(old.onEvent(stop))
            assertFalse(old.onEvent(stop))
            assertFalse(old.poll(old.scope))
            assertNull(old.conversation)
            ui.runNext()
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
            assertFalse(replacement.onEvent(stop))
            assertSame(replacementProjection, replacement.conversation)
            assertTrue(replacement.onEvent(Stop(replacement.scope)))
        }
    }

    @Test
    fun stopRechecksTheIssuerAfterReentrantReplacementDuringTheClearNotification() {
        val stop = Stop(chat.scope)
        val replacement = LiveChatSession()
        observe = { projection ->
            assertNull(projection)
            port.connection.session = replacement
            assertFalse(chat.onEvent(stop))
        }

        assertFalse(chat.onEvent(stop))
        assertFalse(chat.onEvent(stop))
        assertSame(chat.session, port.session)
        assertSame(replacement, port.connection.session)
        assertNull(chat.conversation)
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
    }

    @Test
    fun stopRejectsScopeReplacementDuringTheClearNotificationOnTheSameConnection() {
        val replacement = requireNotNull(admit(port))
        val stop = Stop(chat.scope)
        observe = { chat.updateScope(replacement.scope, rosterChanged = false) }

        assertFalse(chat.onEvent(stop))
        assertFalse(chat.onEvent(stop))
        assertSame(chat.session, replacement.conversation?.session)
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
    }

    @Test
    fun sameConnectionCanStopOnceAfterTextAccessIsRevoked() {
        port.destination = null
        chat.updateScope(chat.scope, rosterChanged = false)
        assertNull(chat.conversation)
        assertFalse(chat.poll(chat.scope))
        assertSame(chat.session, port.connection.session)
        assertFalse(chat.onEvent(Stop(chat.scope.copy(channel = LiveChatChannel(6)))))
        assertTrue(chat.onEvent(Stop(chat.scope)))
        assertFalse(chat.onEvent(Stop(chat.scope)))
        assertEquals(listOf<LiveChatConversation?>(null), conversations)
    }

    @Test
    fun rejectedReadDeliveryFencesRetainedCallbackAndClearsOnceOnUi() {
        val uiThread = Thread.currentThread()
        for (trigger in ClearTrigger.values()) {
            val owner = TestPort()
            val active = requireNotNull(admit(owner))
            val stop = Stop(active.scope)
            observe = { projection ->
                assertSame(uiThread, Thread.currentThread())
                if (projection == null) active.updateScope(active.scope, rosterChanged = false)
            }
            owner.incoming.addLast("visible message")
            assertTrue(active.poll(active.scope))
            drain()
            val visible = requireNotNull(conversations.last())
            assertEquals(listOf(VerifiedRemote("visible message")), visible.messages)
            val count = conversations.size

            owner.incoming.addLast("stale message")
            ui.reject = true
            assertTrue(active.poll(active.scope))
            val delivery = FutureTask<Unit> { worker.runNext() }
            Thread(delivery).start()
            delivery.get()
            ui.reject = false
            assertNull(active.conversation)
            assertFalse(active.poll(active.scope))
            assertFalse(active.onEvent(send(active)))
            assertEquals(count, conversations.size)

            val replacement = requireNotNull(admit(owner))
            val replacementProjection = replacement.conversation
            ui.runNext()
            assertEquals(count, conversations.size)
            when (trigger) {
                ClearTrigger.Scope -> active.updateScope(active.scope, rosterChanged = false)
                ClearTrigger.Stop -> assertTrue(active.onEvent(stop))
                ClearTrigger.Close -> active.close()
                ClearTrigger.Replacement -> active.updateScope(replacement.scope, rosterChanged = false)
            }
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
            assertEquals(trigger == ClearTrigger.Scope, active.onEvent(stop))
            assertFalse(active.onEvent(stop))
            active.close()
            assertEquals(count + 1, conversations.size)
            assertSame(replacementProjection, replacement.conversation)
        }
    }

    private enum class ClearTrigger { Scope, Stop, Close, Replacement }

    @Test
    fun denialCrossingRegrantFencesUnusedAndQueuedSends() {
        for (queued in listOf(false, true)) {
            val owner = TestPort()
            val active = enableSending(owner)
            val allowed = requireNotNull(owner.destination)
            val denied = allowed.copy(sendAccess = TextAccess.Denied)
            owner.destination = denied
            active.updateScope(active.scope, rosterChanged = false)

            lateinit var crossed: Send
            owner.beforeDestination = {
                owner.beforeDestination = {}
                owner.destination = allowed
                active.updateScope(active.scope, rosterChanged = false)
                crossed = grant(active, "draft across regrant")
                if (queued) assertTrue(active.onEvent(crossed))
                owner.destination = denied
            }
            active.updateScope(active.scope, rosterChanged = false)
            assertNull(active.conversation?.requestId)
            assertEquals(
                if (queued) listOf(Outgoing(crossed.text, Failed)) else emptyList(),
                active.conversation?.messages,
            )
            assertEquals(
                crossed.text.takeIf { queued },
                active.recoverFailedDraft(crossed.scope, crossed.requestId),
            )

            owner.destination = allowed
            active.updateScope(active.scope, rosterChanged = false)
            if (queued) worker.runNext()
            assertTrue(owner.sendAttempts.isEmpty())
            assertTrue(worker.isEmpty())
            assertTrue(ui.isEmpty())
            assertFalse(active.onEvent(crossed))
            val fresh = grant(active, crossed.text)
            assertNotEquals(crossed.requestId, fresh.requestId)
            assertTrue(active.onEvent(fresh))
            drain()
            assertEquals(listOf(fresh.text), owner.sent)
            assertEquals(Outgoing(fresh.text, AcceptedLocally), active.conversation?.messages?.last())
            assertTrue(active.onEvent(Stop(active.scope)))
        }
    }

    @Test
    fun submitObservesDenialAndRetiresTheUnusedGrantWithoutLosingAFailedDraft() {
        val active = enableSending()
        val failed = grant(active, "recoverable draft")
        port.sendResult = { false }
        assertTrue(active.onEvent(failed))
        drain()
        val unused = grant(active, failed.text)
        val allowed = requireNotNull(port.destination)
        port.destination = allowed.copy(sendAccess = TextAccess.Denied)
        assertFalse(active.onEvent(unused))
        assertNull(active.conversation?.requestId)
        assertEquals(failed.text, active.recoverFailedDraft(failed.scope, failed.requestId))

        port.destination = allowed
        assertFalse(active.onEvent(unused))
        assertEquals(failed.text, active.recoverFailedDraft(failed.scope, failed.requestId))
        assertFalse(active.onEvent(unused))
        assertTrue(worker.isEmpty())
        assertEquals(1, port.sendAttempts.size)
        val fresh = grant(active, failed.text)
        assertNotEquals(unused.requestId, fresh.requestId)
        port.sendResult = { true }
        assertTrue(active.onEvent(fresh))
        drain()
        assertEquals(Outgoing(failed.text, AcceptedLocally), active.conversation?.messages?.last())
        assertTrue(active.onEvent(Stop(active.scope)))
    }

    @Test
    fun revokedUncertaintySurvivesTextClearDuringSendAsStatusOnly() {
        val active = enableSending()
        poll("prior message", active)
        val event = grant(active, "outgoing message")
        port.sendResult = {
            port.destination = null
            active.updateScope(active.scope, rosterChanged = true)
            throw InteractiveChannelChat.RevokedSendUncertain()
        }
        assertTrue(active.onEvent(event))
        worker.runNext()
        assertNull(conversations.last())
        val notice = LiveChatConversation(
            active.scope, "", "", "",
            session = active.session,
            revokedSendUncertain = true,
        )
        assertEquals(notice, active.conversation)
        ui.runNext()
        assertEquals(notice, conversations.last())
        active.updateScope(active.scope, rosterChanged = true)
        assertEquals(notice, active.conversation)
        assertFalse(active.poll(active.scope))
        assertFalse(active.onEvent(event))
        assertNull(active.recoverFailedDraft(event.scope, event.requestId))
        assertTrue(active.onEvent(Stop(active.scope)))
        assertNull(conversations.last())
    }

    @Test
    fun revokedUncertaintyIsFencedByReplacementIssuerOrScope() {
        for (sameIssuer in listOf(false, true)) {
            val owner = TestPort()
            val active = enableSending(owner)
            val allowed = owner.destination
            val event = grant(active)
            owner.sendResult = {
                owner.destination = null
                throw InteractiveChannelChat.RevokedSendUncertain()
            }
            assertTrue(active.onEvent(event))
            worker.runNext()
            val count = conversations.size
            val replacement = if (sameIssuer) {
                owner.destination = allowed
                enableSending(owner).also { active.updateScope(it.scope, rosterChanged = false) }
            } else {
                owner.connection.session = LiveChatSession()
                enableSending(TestPort(owner.connection))
            }
            val replacementProjection = replacement.conversation
            assertNull(active.conversation)
            ui.runNext()
            assertNull(active.conversation)
            assertEquals(if (sameIssuer) listOf<LiveChatConversation?>(null) else emptyList(), conversations.drop(count))
            assertSame(replacementProjection, replacement.conversation)
        }
    }

    @Test
    fun issuerLookupDuringPublicationCannotRestoreRevokedTextOrNotifyAReplacement() {
        for (replaceIssuer in listOf(false, true)) {
            val owner = TestPort()
            owner.destination = requireNotNull(owner.destination).copy(sendAccess = TextAccess.Allowed)
            var checksUntilPublication = 0
            var duringLookup: () -> Unit = {}
            val currentSession = {
                if (checksUntilPublication > 0 && --checksUntilPublication == 0) duringLookup()
                owner.connection.session
            }
            lateinit var active: InteractiveChannelChat
            active = requireNotNull(InteractiveChannelChat.admit(
                owner, currentSession, owner.scope.channel, worker, ui, sendEnabled = true,
                onConversationChanged = { conversations.add(active.conversation) },
            ))
            val count = conversations.size
            owner.incoming.addLast("sample message")
            assertTrue(active.poll(active.scope))
            worker.runNext()
            owner.beforeDestination = {
                owner.beforeDestination = {}
                // Reenter at publication, after the issuer check that follows authorization.
                checksUntilPublication = 2
            }
            var lookedUpAfterDelivery = false
            duringLookup = {
                lookedUpAfterDelivery = true
                if (replaceIssuer) {
                    owner.connection.session = LiveChatSession()
                } else {
                    active.updateScope(active.scope, rosterChanged = true)
                }
            }
            ui.runNext()

            assertTrue(lookedUpAfterDelivery)
            if (replaceIssuer) {
                assertEquals(count, conversations.size)
            } else {
                assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
                assertNull(active.conversation)
                assertTrue(active.onEvent(Stop(active.scope)))
                assertFalse(active.onEvent(Stop(active.scope)))
            }
        }
    }

    @Test
    fun replacementBetweenInvalidationAndPullCannotDiscloseTextOrGrant() {
        val owner = port
        owner.destination = requireNotNull(owner.destination).copy(sendAccess = TextAccess.Allowed)
        val replacementIssuer = LiveChatSession()
        var replaceOnInvalidation = false
        lateinit var active: InteractiveChannelChat
        active = requireNotNull(InteractiveChannelChat.admit(
            owner, { owner.connection.session }, owner.scope.channel, worker, ui, sendEnabled = true,
            onConversationChanged = {
                if (replaceOnInvalidation) owner.connection.session = replacementIssuer
                conversations.add(active.conversation)
            },
        ))
        poll("visible sample", active)
        val visible = requireNotNull(conversations.single())
        val grant = grant(active)
        assertSame(owner.session, visible.session)
        assertEquals(listOf(VerifiedRemote("visible sample")), visible.messages)
        assertEquals(grant.requestId, visible.requestId)

        owner.incoming.addLast("queued sample")
        assertTrue(active.poll(active.scope))
        worker.runNext()
        assertSame(owner.session, owner.connection.session)
        replaceOnInvalidation = true
        ui.runNext()

        assertSame(replacementIssuer, owner.connection.session)
        assertEquals(listOf(visible, null), conversations)
        assertNull(active.conversation)
        assertFalse(active.onEvent(grant))
        assertTrue(owner.sent.isEmpty())
        val replacement = requireNotNull(admit(TestPort(owner.connection)))
        assertSame(replacementIssuer, replacement.conversation?.session)
        assertEquals(emptyList<LiveChatMessage>(), replacement.conversation?.messages)
    }

    @Test
    fun pullFailsClosedOnLookupExceptionsAndReentrantRevocationWithoutConsumingStop() {
        port.destination = requireNotNull(port.destination).copy(sendAccess = TextAccess.Allowed)
        var beforeLookup: () -> Unit = {}
        val currentSession = {
            beforeLookup()
            port.connection.session
        }
        val active = requireNotNull(InteractiveChannelChat.admit(
            port, currentSession, port.scope.channel, worker, ui, sendEnabled = true,
            onConversationChanged = {},
        ))
        poll("same-session sample", active)
        val visible = requireNotNull(active.conversation)
        assertEquals(listOf(VerifiedRemote("same-session sample")), visible.messages)
        val grant = grant(active)

        beforeLookup = { error("synthetic lookup failure") }
        assertNull(active.conversation)
        beforeLookup = { throw InterruptedException() }
        try {
            assertNull(active.conversation)
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
        beforeLookup = {}
        assertSame(visible, active.conversation)

        beforeLookup = {
            beforeLookup = {}
            active.updateScope(active.scope, rosterChanged = true)
        }
        assertNull(active.conversation)
        assertFalse(active.onEvent(grant))
        assertFalse(active.poll(active.scope))
        assertTrue(active.onEvent(Stop(active.scope)))
        assertFalse(active.onEvent(Stop(active.scope)))
    }

    @Test
    fun invalidationPullSeesWorkerDenialOrRevocationBeforeObservation() {
        val uiThread = Thread.currentThread()
        for (revokeRead in listOf(false, true)) {
            val owner = TestPort()
            val allowed = requireNotNull(owner.destination).copy(sendAccess = TextAccess.Allowed)
            owner.destination = allowed
            var beforePull: () -> Unit = {}
            lateinit var active: InteractiveChannelChat
            val observed = mutableListOf<LiveChatConversation?>()
            active = requireNotNull(InteractiveChannelChat.admit(
                owner, { owner.connection.session }, owner.scope.channel, worker, ui, sendEnabled = true,
                onConversationChanged = {
                    assertSame(uiThread, Thread.currentThread())
                    beforePull()
                    observed.add(active.conversation)
                },
            ))
            val grant = grant(active)
            val incoming = VerifiedRemote("sample before denial")
            owner.incoming.addLast(incoming.text)
            assertTrue(active.poll(active.scope))
            worker.runNext()
            beforePull = {
                beforePull = {}
                assertEquals(listOf(incoming), active.conversation?.messages)
                assertEquals(grant.requestId, active.conversation?.requestId)
                owner.destination = if (revokeRead) null else allowed.copy(sendAccess = TextAccess.Denied)
                assertTrue(active.poll(active.scope))
                ui.reject = revokeRead
                try {
                    val delivery = FutureTask<Unit> { worker.runNext() }
                    Thread(delivery).start()
                    delivery.get(5, TimeUnit.SECONDS)
                } finally {
                    ui.reject = false
                }
            }
            ui.runNext()

            val pulled = observed.single()
            if (revokeRead) {
                assertNull(pulled)
            } else {
                val readable = requireNotNull(pulled)
                assertSame(owner.session, readable.session)
                assertEquals(active.scope, readable.scope)
                assertEquals(listOf(incoming), readable.messages)
                assertNull(readable.requestId)
            }
            assertFalse(active.onEvent(grant))
            ui.runNext()
            assertEquals(if (revokeRead) listOf(null) else listOf(pulled, pulled), observed)
            assertTrue(active.onEvent(Stop(active.scope)))
            assertFalse(active.onEvent(Stop(active.scope)))
            assertNull(observed.last())
        }
    }

    @Test
    fun rejectedRevokedUncertaintyInvalidatesTheProjectionWithoutAnObserverCallback() {
        val active = enableSending()
        port.sendResult = { throw InteractiveChannelChat.RevokedSendUncertain() }
        assertTrue(active.onEvent(grant(active)))
        val pending = requireNotNull(conversations.single())
        val reads = mutableSetOf<Any>()
        Snapshot.observe(readObserver = { reads.add(it) }) { assertSame(pending, active.conversation) }
        assertTrue(reads.isNotEmpty())

        var invalidated = false
        val observer = Snapshot.registerApplyObserver { changed, _ ->
            if (changed.any { it in reads }) invalidated = true
        }
        try {
            ui.reject = true
            val delivery = FutureTask<Unit> { worker.runNext() }
            Thread(delivery).start()
            delivery.get()
        } finally {
            observer.dispose()
            ui.reject = false
        }

        assertTrue(invalidated)
        assertEquals(listOf(pending), conversations)
        assertEquals(
            LiveChatConversation(active.scope, "", "", "", session = active.session, revokedSendUncertain = true),
            active.conversation,
        )
        ui.runNext()
        assertEquals(listOf(pending), conversations)
        assertTrue(active.onEvent(Stop(active.scope)))
        assertFalse(active.onEvent(Stop(active.scope)))
        assertEquals(listOf(pending, null), conversations)
    }

    private enum class SendCheck { BeforeDispatch, Queued, OwnerSubmission }
    private enum class ReadStage { Queued, Claimed, Posted }
    private fun assertInvalidation(canStop: Boolean, invalidate: (InteractiveChannelChat, TestPort) -> Unit) {
        for (stage in ReadStage.values()) {
            val owner = TestPort()
            val active = requireNotNull(admit(owner))
            val count = conversations.size
            owner.incoming.addLast("stale result")
            if (stage == ReadStage.Claimed) owner.beforeTake = { invalidate(active, owner) }
            assertTrue(active.poll(active.scope))
            if (stage == ReadStage.Queued) invalidate(active, owner)
            worker.runNext()
            if (stage == ReadStage.Posted) {
                invalidate(active, owner)
                ui.runNext()
            }
            active.updateScope(active.scope, rosterChanged = false)
            assertNull(active.conversation)
            assertEquals(if (stage == ReadStage.Queued) 0 else 1, owner.takes)
            assertTrue(ui.isEmpty())
            assertFalse(active.onEvent(send(active)))
            assertFalse(active.poll(active.scope))
            assertEquals(canStop, active.onEvent(Stop(active.scope)))
            assertFalse(active.onEvent(Stop(active.scope)))
            assertEquals(listOf<LiveChatConversation?>(null), conversations.drop(count))
        }
    }
    private fun changeRoster(active: InteractiveChannelChat) {
        active.updateScope(active.scope, rosterChanged = true)
    }
    private fun admit(
        owner: InteractiveChannelChat.VerifiedInteractiveOwner?,
        selectedChannel: LiveChatChannel = LiveChatChannel(5),
        sendEnabled: Boolean = false,
        connection: TestConnection? = (owner as? TestPort)?.connection,
    ): InteractiveChannelChat? {
        lateinit var active: InteractiveChannelChat
        active = InteractiveChannelChat.admit(owner, { connection?.session }, selectedChannel, worker, ui, sendEnabled) {
            val projection = active.conversation
            conversations.add(projection)
            observe(projection)
        } ?: return null
        return active
    }

    private fun enableSending(owner: TestPort = port): InteractiveChannelChat {
        owner.destination = requireNotNull(owner.destination).copy(sendAccess = TextAccess.Allowed)
        owner.sendResult = { true }
        return requireNotNull(admit(owner, sendEnabled = true))
    }

    private fun grant(active: InteractiveChannelChat, text: String = "explicit send") =
        Send(active.scope, requireNotNull(active.conversation?.requestId), text)

    private fun send(active: InteractiveChannelChat = chat) =
        Send(active.scope, LiveChatRequestId(1), "refused send")
    private fun messages() = requireNotNull(chat.conversation).messages
    private fun poll(text: String, active: InteractiveChannelChat = chat) {
        port.incoming.addLast(text)
        assertTrue(active.poll(active.scope))
        drain()
    }
    private fun drain() {
        worker.runNext()
        ui.runNext()
    }
    private class Queue : Executor {
        private val tasks = ArrayDeque<Runnable>()
        var reject = false
        override fun execute(command: Runnable) {
            tasks.addLast(command)
            if (reject) throw RejectedExecutionException()
        }

        fun runNext() = tasks.removeFirst().run()

        fun runNextTwice() {
            val task = tasks.removeFirst()
            repeat(2) { task.run() }
        }

        fun isEmpty() = tasks.isEmpty()
    }
    private class TestConnection {
        @Volatile var session: LiveChatSession? = LiveChatSession()
    }

    private class TestPort(val connection: TestConnection = TestConnection()) :
        InteractiveChannelChat.VerifiedInteractiveSender {
        override val session = requireNotNull(connection.session)
        override var scope = LiveChatScope(LiveChatEpoch(19), LiveChatChannel(5))
        override val channelName = "Atrium"
        override val localName = "Listener"
        override val remoteName = "Peer"
        var destination: TextDestination? = TextDestination(scope.channel, scope.channel, TextAccess.Allowed)
        val incoming = ArrayDeque<String>()
        val readTargets = mutableListOf<LiveChatChannel>()
        var beforeTake: () -> Unit = {}
        var readFails = false
        val takes get() = readTargets.size
        var rosterVerified = true
        val sendAttempts = mutableListOf<Pair<LiveChatScope, LiveChatChannel>>()
        val sent = mutableListOf<String>()
        var beforeDestination: () -> Unit = {}
        var beforeSend: () -> Unit = {}
        var sendResult: () -> Boolean = { throw AssertionError("unexpected send") }

        override fun textDestination(scope: LiveChatScope, target: LiveChatChannel): TextDestination? {
            beforeDestination()
            return destination.takeIf { rosterVerified && scope == this.scope && target == this.scope.channel }
        }

        override fun sendChannel(scope: LiveChatScope, target: LiveChatChannel, text: String): Boolean {
            sendAttempts.add(scope to target)
            beforeSend()
            val current = textDestination(scope, target)
            if (current == null || current.selectedChannel != target || current.actualSettledChannel == null ||
                current.readAccess != TextAccess.Allowed || current.sendAccess != TextAccess.Allowed
            ) return false
            sent.add(text)
            return sendResult()
        }

        override fun takeChannel(scope: LiveChatScope, target: LiveChatChannel): String? {
            readTargets.add(target)
            beforeTake()
            check(!readFails) { "synthetic read failure" }
            val current = textDestination(scope, target)
            check(current != null && current.selectedChannel == target && current.actualSettledChannel != null &&
                current.readAccess == TextAccess.Allowed)
            return incoming.pollFirst()
        }
    }
}
