package org.ts6mobile.feature

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DemoSessionTest {
    private val adapter = DemoSessionAdapter
    private val campfire = DemoRoomIds.Campfire

    @Test
    fun deniedMovePreservesCurrentVoiceAndListenOnlyJoin() {
        val start = adapter.submit(adapter.initial(), Intent.Join(campfire))
        assertEquals(campfire, start.call?.room)
        assertEquals(Mic.Off, start.call?.mic)

        val denied = adapter.submit(start, Intent.Join(DemoRoomIds.Observatory))
        assertEquals(start.call, denied.call)
        assertEquals(Outcome.JoinDenied, denied.outcome)
    }

    @Test
    fun permissionGrantRequiresAnotherExplicitUnmute() {
        val joined = adapter.submit(adapter.initial(), Intent.Join(campfire))
        val denied = adapter.submit(joined, Intent.ToggleMic)
        assertEquals(Mic.Off, denied.call?.mic)
        assertEquals(Outcome.MicDenied, denied.outcome)

        val granted = adapter.submit(denied, Intent.MicPermission(true))
        assertEquals(Mic.Off, granted.call?.mic)
        val speaking = adapter.submit(granted, Intent.ToggleMic)
        assertEquals(Mic.On, speaking.call?.mic)
        val revoked = adapter.submit(speaking, Intent.MicPermission(false))
        assertEquals(Mic.Off, revoked.call?.mic)
    }

    @Test
    fun stoppingOrLosingConnectionInvalidatesConsent() {
        val joined = adapter.submit(adapter.initial(), Intent.Join(campfire))
        val requested = adapter.submit(joined, Intent.RequestShare(ShareOptions()))
        val request = requireNotNull(requested.consent)
        assertFalse(request.options.audio)
        assertNull(requested.call?.share)
        val active = adapter.submit(requested, Intent.ConfirmShare(request.id))
        assertEquals(request.options, active.call?.share)

        val stopped = adapter.submit(active, Intent.StopShare)
        val stale = adapter.submit(stopped, Intent.ConfirmShare(request.id))
        assertNull(stale.call?.share)
        assertEquals(campfire, stale.call?.room)

        val offline = adapter.submit(active, Intent.GoOffline)
        val reconnected = adapter.submit(offline, Intent.Reconnect)
        assertNull(offline.call)
        assertNull(reconnected.call)
        assertNull(adapter.submit(reconnected, Intent.ConfirmShare(request.id)).call)
    }

    @Test
    fun interruptionMutesTheCallAndRequiresFreshShareConsent() {
        val joined = adapter.submit(adapter.initial().copy(micAllowed = true), Intent.Join(campfire))
        val speaking = adapter.submit(joined, Intent.ToggleMic)
        val requested = adapter.submit(speaking, Intent.RequestShare(ShareOptions(audio = true)))
        val consent = requireNotNull(requested.consent)
        val sharing = adapter.submit(requested, Intent.ConfirmShare(consent.id))
        assertEquals(Mic.On, sharing.call?.mic)
        assertEquals(consent.options, sharing.call?.share)

        val interrupted = adapter.submit(sharing, Intent.InterruptTransmission)
        assertEquals(Call(campfire), interrupted.call)

        val interruptedConsent = adapter.submit(requested, Intent.InterruptTransmission)
        assertEquals(Call(campfire), interruptedConsent.call)
        assertNull(interruptedConsent.consent)
        assertNull(adapter.submit(interruptedConsent, Intent.ConfirmShare(consent.id)).call?.share)
        val renewed = adapter.submit(interrupted, Intent.RequestShare(ShareOptions()))
        val freshConsent = requireNotNull(renewed.consent)
        assertTrue(freshConsent.id > consent.id)
        assertEquals(freshConsent.options, adapter.submit(renewed, Intent.ConfirmShare(freshConsent.id)).call?.share)
    }

    @Test
    fun leavingRevokesPendingConsentBeforeRejoining() {
        val joined = adapter.submit(adapter.initial().copy(micAllowed = true), Intent.Join(campfire))
        val speaking = adapter.submit(joined, Intent.ToggleMic)
        val requested = adapter.submit(speaking, Intent.RequestShare(ShareOptions()))
        val consent = requireNotNull(requested.consent)

        val left = adapter.submit(requested, Intent.Leave)
        assertNull(left.call)
        assertNull(left.consent)
        val rejoined = adapter.submit(left, Intent.Join(campfire))
        assertEquals(Call(campfire), adapter.submit(rejoined, Intent.ConfirmShare(consent.id)).call)
    }

    @Test
    fun sendsStayInTheirScopeAndOfflineSendNeverAppearsAccepted() {
        val initial = adapter.initial()
        val accepted = adapter.submit(initial, Intent.Send(DemoThreadIds.Mira, "Meet at dusk"))
        assertEquals("Meet at dusk", adapter.messages(accepted, DemoThreadIds.Mira).last().body)
        assertEquals(adapter.messages(initial, DemoThreadIds.Campfire), adapter.messages(accepted, DemoThreadIds.Campfire))

        val offline = adapter.submit(accepted, Intent.GoOffline)
        val denied = adapter.submit(offline, Intent.Send(DemoThreadIds.Campfire, "Try later"))
        assertEquals(Outcome.Offline, denied.outcome)
        assertEquals(adapter.messages(initial, DemoThreadIds.Campfire), adapter.messages(denied, DemoThreadIds.Campfire))
        assertTrue(adapter.messages(denied, DemoThreadIds.Mira).any { it.body == "Meet at dusk" })
    }

    @Test
    fun unreadCountsAgreeWithTheIncomingFixtureMessagesAndClearOnRead() {
        val initial = adapter.initial()
        val mira = adapter.threads.first { it.id == DemoThreadIds.Mira }
        assertEquals(2, mira.unreadCount(initial))
        for (thread in adapter.threads) {
            val messages = adapter.messages(initial, thread.id)
            assertEquals(messages.count { it.isUnreadIncoming }, thread.unreadCount(initial))
        }
        val sent = adapter.submit(initial, Intent.Send(mira.id, "Meet at dusk"))
        val history = adapter.messages(sent, mira.id)
        assertEquals(listOf("mira-1", "mira-3"), history.filter { it.isUnreadIncoming }.map { it.id })
        assertFalse(history.last().isUnreadIncoming)
        assertEquals(0, mira.unreadCount(adapter.submit(sent, Intent.Read(mira.id))))
    }

    @Test
    fun inboxSearchFindsOlderChannelMessageAfterReadingWithoutSending() {
        val read = adapter.submit(adapter.initial(), Intent.Read(DemoThreadIds.Campfire))

        assertTrue(read.sent.isEmpty())
        assertEquals(
            listOf(DemoThreadIds.Campfire),
            adapter.findInboxThreads(read, "Which trail are we taking?").map { it.id },
        )
    }

    @Test
    fun movingRoomsClearsSharingAndRestrictsChannelSends() {
        val joined = adapter.submit(adapter.initial(), Intent.Join(campfire))
        val requested = adapter.submit(joined, Intent.RequestShare(ShareOptions(audio = true)))
        val consent = requireNotNull(requested.consent)
        val sharing = adapter.submit(requested, Intent.ConfirmShare(consent.id))
        assertTrue(sharing.call?.share?.audio == true)

        val moved = adapter.submit(sharing, Intent.Join(DemoRoomIds.Lobby))
        assertEquals(DemoRoomIds.Lobby, moved.call?.room)
        assertNull(moved.call?.share)
        val denied = adapter.submit(moved, Intent.Send(DemoThreadIds.Campfire, "Wrong room"))
        assertEquals(Outcome.RoomRequired, denied.outcome)
        val accepted = adapter.submit(denied, Intent.Send(DemoThreadIds.Lobby, "I am in Lobby"))
        assertEquals("I am in Lobby", adapter.messages(accepted, DemoThreadIds.Lobby).last().body)
    }

    @Test
    fun cancelledConsentAndUnsupportedRoomsNeverActivateSharing() {
        val lobby = adapter.submit(adapter.initial(), Intent.Join(DemoRoomIds.Lobby))
        val denied = adapter.submit(lobby, Intent.RequestShare(ShareOptions()))
        assertEquals(Outcome.ShareUnavailable, denied.outcome)
        assertNull(denied.consent)

        val joined = adapter.submit(denied, Intent.Join(campfire))
        val requested = adapter.submit(joined, Intent.RequestShare(ShareOptions()))
        val consent = requireNotNull(requested.consent)
        val cancelled = adapter.submit(requested, Intent.CancelConsent)
        assertNull(adapter.submit(cancelled, Intent.ConfirmShare(consent.id)).call?.share)
    }

    @Test
    fun deafenAndRouteChangeCloseTheMicUntilAnotherExplicitUnmute() {
        val joined = adapter.submit(adapter.initial().copy(micAllowed = true), Intent.Join(campfire))
        val speaking = adapter.submit(joined, Intent.ToggleMic)
        val deafened = adapter.submit(speaking, Intent.ToggleDeafen)
        assertEquals(Mic.Off, deafened.call?.mic)
        assertTrue(deafened.call?.deafened == true)

        val undeafened = adapter.submit(deafened, Intent.ToggleDeafen)
        assertEquals(Mic.Off, undeafened.call?.mic)
        assertFalse(undeafened.call?.deafened == true)

        val resumed = adapter.submit(undeafened, Intent.ToggleMic)
        val rerouted = adapter.submit(resumed, Intent.ToggleRoute)
        assertEquals(Mic.Off, rerouted.call?.mic)
        assertFalse(rerouted.call?.speakerRoute == true)
    }
}
