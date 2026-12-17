package org.ts6mobile.feature

enum class LinkPhase { Disconnected, Connecting, Connected, Disconnecting, Failed }

data class LiveMember(val id: Long, val name: String, val self: Boolean) {
    override fun toString(): String = "LiveMember(redacted)"
}

data class LiveChannel(
    val id: Long,
    val parent: Long?,
    val name: String,
    val members: List<LiveMember>,
) {
    override fun toString(): String = "LiveChannel(redacted)"
}

/** IDs are positive, session-local handles. Connected has parent-first channels and one self. */
data class LiveSessionState(
    val phase: LinkPhase,
    val channels: List<LiveChannel> = emptyList(),
    /** Only affirmative evidence from the current native owner permits a connected view. */
    val muted: Boolean = false,
) {
    override fun toString(): String = "LiveSessionState(phase=$phase, muted=$muted)"
}
