package org.ts6mobile.app

import java.util.Collections
import org.ts6mobile.feature.LinkPhase
import org.ts6mobile.feature.LiveChannel
import org.ts6mobile.feature.LiveMember
import org.ts6mobile.feature.LiveSessionState

// Rust Control::replace_tree and roster::MAX_MEMBERS.
private const val MaxRooms = 4096
private const val MaxMembers = 4096

/** One confirmed native read. All handles are positive and scoped to this snapshot. */
internal data class MutedRoster(
    val rooms: List<Room>,
    val members: List<Member>,
    val local: Long,
    val channel: Long,
    val muted: Boolean,
) {
    data class Room(val id: Long, val parent: Long?, val name: String) {
        override fun toString(): String = "MutedRoster.Room(redacted)"
    }

    data class Member(val id: Long, val channel: Long, val name: String) {
        override fun toString(): String = "MutedRoster.Member(redacted)"
    }

    override fun toString(): String = "MutedRoster(redacted)"

    /** Keep the input stable during projection. Null rejects the whole snapshot. */
    fun toLiveSessionState(): LiveSessionState? {
        if (!muted || rooms.size > MaxRooms || members.size > MaxMembers) return null

        val membersByRoom = HashMap<Long, MutableList<LiveMember>>()
        for (room in rooms) {
            val parent = room.parent
            if (room.id <= 0 || room.id in membersByRoom) return null
            if (parent != null && parent !in membersByRoom) return null
            membersByRoom[room.id] = mutableListOf()
        }

        val memberIds = HashSet<Long>()
        for (member in members) {
            if (member.id <= 0 || !memberIds.add(member.id)) return null
            val visibleMembers = membersByRoom[member.channel] ?: return null
            val self = member.id == local
            if (self && member.channel != channel) return null
            visibleMembers.add(LiveMember(member.id, member.name, self))
        }
        if (local !in memberIds) return null

        val channels = rooms.map { room ->
            LiveChannel(
                room.id,
                room.parent,
                room.name,
                Collections.unmodifiableList(membersByRoom.getValue(room.id)),
            )
        }
        return LiveSessionState(LinkPhase.Connected, Collections.unmodifiableList(channels), muted)
    }
}
