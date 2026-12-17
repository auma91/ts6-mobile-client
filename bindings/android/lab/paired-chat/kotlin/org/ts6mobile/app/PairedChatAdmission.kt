package org.ts6mobile.app

import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.MutedSnapshot

private const val PairProofBytes = 32

/** Verify the pair on the owner worker before the harness can report readiness. */
internal fun preparePairedChat(
    native: AttemptInterface,
    epoch: LiveChatEpoch,
    requestId: LiveChatRequestId,
    exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
    isCancelled: () -> Boolean,
): LabChannelChat.Current? {
    if (isCancelled() || !bindProof(native, exchangePairProof, isCancelled) || isCancelled()) return null
    val ready = native.awaitChatReady() ?: return null
    if (isCancelled()) return null
    return project(ready.snapshot, ready.peer, epoch, requestId)
}

private fun bindProof(
    native: AttemptInterface,
    exchangePairProof: (ByteArray, isCancelled: () -> Boolean) -> ByteArray?,
    isCancelled: () -> Boolean,
): Boolean {
    val local = native.awaitPairProof() ?: return false
    try {
        if (local.size != PairProofBytes || isCancelled()) return false
        val peer = exchangePairProof(local, isCancelled) ?: return false
        try {
            return peer.size == PairProofBytes && !isCancelled() && native.bindPairProof(peer)
        } finally {
            peer.fill(0)
        }
    } finally {
        local.fill(0)
    }
}

private fun project(
    snapshot: MutedSnapshot,
    peer: Long,
    epoch: LiveChatEpoch,
    requestId: LiveChatRequestId,
): LabChannelChat.Current? {
    val session = MutedRoster(
        rooms = snapshot.rooms.map { MutedRoster.Room(it.id, it.parent, it.name) },
        members = snapshot.members.map { MutedRoster.Member(it.id, it.channel, it.name) },
        local = snapshot.local,
        channel = snapshot.channel,
        muted = snapshot.muted,
    ).toLiveSessionState() ?: return null
    val room = session.channels.singleOrNull { it.id == snapshot.channel } ?: return null
    if (room.members.size != 2 || room.members.none { !it.self && it.id == peer }) return null
    val placement = LabChannelChat.Placement(
        LiveChatScope(epoch, LiveChatChannel(room.id)),
        LabChannelChat.MemberHandle(snapshot.local),
        LabChannelChat.MemberHandle(peer),
    )
    return LabChannelChat.Current(session, true, LabChannelChat.Admission(placement, requestId))
}
