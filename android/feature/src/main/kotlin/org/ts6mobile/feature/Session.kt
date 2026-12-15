package org.ts6mobile.feature

internal enum class RoomId { Lobby, Campfire, AfterHours, Observatory, QuietCorner }
internal enum class ThreadId { Server, Lobby, Campfire, AfterHours, QuietCorner, Mira, Jonah, Sage, Finley, River, Luca }
internal enum class Portrait { Mira, Jonah, Sage, Finley, River, Luca, Kai }
internal enum class Mic { Off, On }
internal enum class Source(val label: String) { App("One app"), Display("Entire screen") }
internal enum class Quality(val label: String) { Auto("Auto"), Standard("Standard") }
internal enum class Outcome(val message: String) {
    JoinDenied("Access denied. This room is restricted to organizers."),
    Offline("The demo server is offline."),
    MicDenied("Demo microphone permission is off. You can still listen."),
    ShareUnavailable("Screen sharing is unavailable in this demo room."),
    RoomRequired("Join this demo room to send messages."),
}

internal data class Member(val name: String, val portrait: Portrait, val detail: String = "Member")

internal data class Room(
    val id: RoomId,
    val title: String,
    val group: String,
    val thread: ThreadId?,
    val members: List<Member>,
    val restricted: Boolean = false,
    val supportsShare: Boolean = false,
    val demoSpeaker: Portrait? = null,
    val demoStreamName: String? = null,
    val previewMembers: Boolean = false,
)

internal data class Thread(
    val id: ThreadId,
    val title: String,
    val scope: String,
    val portrait: Portrait? = null,
    val recency: String = "",
    val unread: Int = 0,
)

internal data class Message(
    val id: String,
    val sender: Member,
    val time: String,
    val body: String,
    val local: Boolean = false,
    val fromSelf: Boolean = false,
)

internal data class ShareOptions(
    val source: Source = Source.App,
    val quality: Quality = Quality.Auto,
    val audio: Boolean = false,
)

internal data class Consent(val id: Long, val room: RoomId, val options: ShareOptions)

internal data class Call(
    val room: RoomId,
    val mic: Mic = Mic.Off,
    val deafened: Boolean = false,
    val speakerRoute: Boolean = true,
    val share: ShareOptions? = null,
)

internal data class SessionState(
    val online: Boolean = true,
    val call: Call? = null,
    val consent: Consent? = null,
    val micAllowed: Boolean = false,
    val outcome: Outcome? = null,
    val revision: Long = 0,
    val sent: Map<ThreadId, List<Message>> = emptyMap(),
    val read: Set<ThreadId> = emptySet(),
)

internal sealed interface Intent {
    data class Join(val room: RoomId) : Intent
    data object Leave : Intent
    data object ToggleMic : Intent
    data class MicPermission(val allowed: Boolean) : Intent
    data object ToggleDeafen : Intent
    data object ToggleRoute : Intent
    data class RequestShare(val options: ShareOptions) : Intent
    data class ConfirmShare(val id: Long) : Intent
    data object CancelConsent : Intent
    data object StopShare : Intent
    data object GoOffline : Intent
    data object Reconnect : Intent
    data object ClearOutcome : Intent
    data class Send(val thread: ThreadId, val body: String) : Intent
    data class Read(val thread: ThreadId) : Intent
}

/** Presentation port for the isolated Android preview. Its demo implementation is synchronous. */
internal interface SessionAdapter {
    val serverName: String
    val serverChatGroup: String
    val identity: Member
    val rooms: List<Room>
    val threads: List<Thread>
    fun initial(): SessionState
    fun submit(state: SessionState, intent: Intent): SessionState
    fun messages(state: SessionState, thread: ThreadId): List<Message>
}

internal fun SessionAdapter.findInboxThreads(state: SessionState, query: String): List<Thread> {
    val term = query.trim()
    return threads.filter { thread ->
        if (term.isEmpty()) {
            thread.portrait != null || state.sent[thread.id]?.isNotEmpty() == true
        } else {
            thread.title.contains(term, ignoreCase = true) ||
                messages(state, thread.id).any { it.body.contains(term, ignoreCase = true) }
        }
    }
}

internal object DemoSessionAdapter : SessionAdapter {
    override val serverName = "Northstar"
    override val serverChatGroup = "Server"
    override val identity = Member("Kai", Portrait.Kai, "Channel operator")
    private val mira = Member("Mira", Portrait.Mira, "Channel operator")
    private val jonah = Member("Jonah", Portrait.Jonah)
    private val sage = Member("Sage", Portrait.Sage)
    private val finley = Member("Finley", Portrait.Finley)
    private val river = Member("River", Portrait.River)
    private val luca = Member("Luca", Portrait.Luca)
    private val self = identity.copy(name = "You", detail = "Member")

    override val rooms = listOf(
        Room(RoomId.Lobby, "Lobby", serverChatGroup, ThreadId.Lobby, listOf(sage, finley, river, luca), demoSpeaker = Portrait.Sage),
        Room(
            RoomId.Campfire, "Campfire", "Game nights", ThreadId.Campfire, listOf(mira, jonah),
            supportsShare = true, demoSpeaker = Portrait.Mira, demoStreamName = "Mira’s sample screen", previewMembers = true,
        ),
        Room(RoomId.AfterHours, "After hours", "Game nights", ThreadId.AfterHours, emptyList()),
        Room(RoomId.Observatory, "Observatory", "Game nights", null, emptyList(), restricted = true),
        Room(RoomId.QuietCorner, "Quiet corner", "Hangouts", ThreadId.QuietCorner, emptyList()),
    )

    override val threads = listOf(
        Thread(ThreadId.Mira, "Mira", "Private chat", Portrait.Mira, "1m", 2),
        Thread(ThreadId.Jonah, "Jonah", "Private chat", Portrait.Jonah, "3m"),
        Thread(ThreadId.Sage, "Sage", "Private chat", Portrait.Sage, "16m"),
        Thread(ThreadId.Finley, "Finley", "Private chat", Portrait.Finley, "1h"),
        Thread(ThreadId.River, "River", "Private chat", Portrait.River, "4h"),
        Thread(ThreadId.Luca, "Luca", "Private chat", Portrait.Luca, "6h"),
        Thread(ThreadId.Server, "Server chat", "Server chat"),
        Thread(ThreadId.Lobby, "Lobby", "Channel chat"),
        Thread(ThreadId.Campfire, "Campfire", "Channel chat"),
        Thread(ThreadId.AfterHours, "After hours", "Channel chat"),
        Thread(ThreadId.QuietCorner, "Quiet corner", "Channel chat"),
    )

    private val history = mapOf(
        ThreadId.Mira to listOf(
            Message("mira-1", mira, "9:36", "Same group for the next hike?"),
            Message("mira-2", self, "9:37", "We’re meeting in Campfire.", fromSelf = true),
            Message("mira-3", mira, "9:41", "Count me in!"),
        ),
        ThreadId.Jonah to listOf(Message("jonah-1", jonah, "9:39", "West ridge?")),
        ThreadId.Sage to listOf(Message("sage-1", sage, "9:26", "I found the map.")),
        ThreadId.Finley to listOf(Message("finley-1", self, "8:41", "Nice shot!", fromSelf = true)),
        ThreadId.River to listOf(Message("river-1", river, "5:41", "New time works.")),
        ThreadId.Luca to listOf(Message("luca-1", luca, "3:41", "See you there.")),
        ThreadId.Server to listOf(Message("server-1", mira, "9:35", "Welcome to $serverName. Meet in Campfire tonight.")),
        ThreadId.Lobby to listOf(Message("lobby-1", sage, "9:36", "I left a spare map in the lodge.")),
        ThreadId.Campfire to listOf(
            Message("campfire-1", mira, "9:38", "Which trail are we taking?"),
            Message("campfire-2", self, "9:39", "I’ll show you the view from the top.", fromSelf = true),
            Message("campfire-3", jonah, "9:40", "Wait, is that the west ridge?"),
            Message("campfire-4", self, "9:40", "Yep. Sunset is at 7.", fromSelf = true),
            Message("campfire-5", mira, "9:41", "Count me in!"),
        ),
    )

    override fun initial() = SessionState()

    override fun messages(state: SessionState, thread: ThreadId): List<Message> =
        history[thread].orEmpty() + state.sent[thread].orEmpty()

    override fun submit(state: SessionState, intent: Intent): SessionState {
        val next = state.copy(outcome = null, revision = state.revision + 1)
        val call = state.call
        return when (intent) {
            is Intent.Join -> {
                val target = rooms.first { it.id == intent.room }
                when {
                    !state.online -> next.copy(outcome = Outcome.Offline)
                    target.restricted -> next.copy(outcome = Outcome.JoinDenied)
                    call?.room == target.id -> next
                    else -> next.copy(call = Call(target.id), consent = null)
                }
            }
            Intent.Leave -> next.copy(call = null, consent = null)
            Intent.ToggleMic -> when {
                call == null -> next
                call.mic == Mic.On -> next.copy(call = call.copy(mic = Mic.Off))
                !state.micAllowed || call.deafened -> next.copy(outcome = Outcome.MicDenied)
                else -> next.copy(call = call.copy(mic = Mic.On))
            }
            is Intent.MicPermission -> next.copy(
                micAllowed = intent.allowed,
                call = if (intent.allowed) call else call?.copy(mic = Mic.Off),
            )
            Intent.ToggleDeafen -> next.copy(call = call?.copy(deafened = !call.deafened, mic = Mic.Off))
            Intent.ToggleRoute -> next.copy(call = call?.copy(speakerRoute = !call.speakerRoute, mic = Mic.Off))
            is Intent.RequestShare -> when {
                !state.online -> next.copy(outcome = Outcome.Offline)
                call == null || rooms.none { it.id == call.room && it.supportsShare } ->
                    next.copy(outcome = Outcome.ShareUnavailable)
                call.share != null -> next
                else -> next.copy(consent = Consent(next.revision, call.room, intent.options))
            }
            is Intent.ConfirmShare -> {
                val consent = state.consent
                if (state.online && consent != null && consent.id == intent.id && call != null && call.room == consent.room) {
                    next.copy(call = call.copy(share = consent.options), consent = null)
                } else {
                    next
                }
            }
            Intent.CancelConsent -> next.copy(consent = null, outcome = state.outcome)
            Intent.StopShare -> next.copy(call = call?.copy(share = null), consent = null)
            Intent.GoOffline -> next.copy(online = false, call = null, consent = null, outcome = Outcome.Offline)
            Intent.Reconnect -> next.copy(online = true)
            Intent.ClearOutcome -> next
            is Intent.Send -> {
                val body = intent.body.trim()
                val room = rooms.firstOrNull { it.thread == intent.thread }
                when {
                    !state.online -> next.copy(outcome = Outcome.Offline)
                    room != null && call?.room != room.id -> next.copy(outcome = Outcome.RoomRequired)
                    body.isEmpty() -> next
                    else -> {
                        val message = Message("local-${next.revision}", self, "Now", body, local = true, fromSelf = true)
                        next.copy(sent = next.sent + (intent.thread to (next.sent[intent.thread].orEmpty() + message)))
                    }
                }
            }
            is Intent.Read -> next.copy(read = next.read + intent.thread)
        }
    }
}
