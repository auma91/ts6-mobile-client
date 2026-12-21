package org.ts6mobile.app

import java.nio.CharBuffer
import java.nio.charset.CharacterCodingException
import java.util.Collections
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicLong
import org.ts6mobile.feature.LiveChannelChatEvent
import org.ts6mobile.feature.LiveChatChannel
import org.ts6mobile.feature.LiveChatConversation
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSession

internal enum class TextAccess { Allowed, MembershipRequired, Denied, Unknown }

internal data class TextDestination(
    val selectedChannel: LiveChatChannel,
    /** Absent while placement is unsettled, including during a pending move. */
    val actualSettledChannel: LiveChatChannel?,
    val access: TextAccess,
)

/**
 * Use on the UI thread and read [conversation] for the initial receive-only projection.
 * The UI executor delivers results on that thread. Share the off-UI serial worker across admissions.
 * The session owner retires the admission before changing sessions and fences claimed native work.
 */
internal class InteractiveChannelChat private constructor(
    val scope: LiveChatScope,
    val session: LiveChatSession,
    owner: VerifiedInteractiveOwner,
    currentSession: () -> LiveChatSession?,
    private val ownerScope: LiveChatScope,
    private val serialWorker: Executor,
    private val ui: Executor,
    private val onConversationChanged: (LiveChatConversation?) -> Unit,
) : AutoCloseable {
    /**
     * Bound to one session and selected channel. The owner verifies the remote author against
     * the named roster and fences claimed work when that roster or session is retired.
     * Keep the scope and display names fixed for this admission and the issuer stable across text gaps and regrants.
     */
    interface VerifiedInteractiveOwner {
        val session: LiveChatSession
        val scope: LiveChatScope
        val channelName: String
        val localName: String
        val remoteName: String

        /** Nonblocking evidence for the supplied scope and target. Return null if the scope is stale. */
        fun textDestination(scope: LiveChatScope, target: LiveChatChannel): TextDestination?

        /**
         * Nonblocking. Atomically recheck scope, target and access with the selected channel's dequeue.
         * Throw if the route is no longer valid. Return null for an empty authorized queue.
         */
        fun takeChannel(scope: LiveChatScope, target: LiveChatChannel): String?
    }

    private class Read(var claimed: Boolean = false)

    private val lock = Any()
    private var activeOwner: VerifiedInteractiveOwner? = owner
    private var currentSessionLookup: (() -> LiveChatSession?)? = currentSession
    private var projection: LiveChatConversation? = LiveChatConversation(
        scope, owner.channelName, owner.localName, owner.remoteName, session = session,
    )
    private var pendingRead: Read? = null
    private var clearPending = false
    private var retired = false

    val conversation: LiveChatConversation?
        get() = synchronized(lock) { projection }

    /**
     * A true Stop acknowledges this scope once. The session owner must target [session]
     * and verify it is still current when applying the stop.
     */
    fun onEvent(event: LiveChannelChatEvent): Boolean {
        if (event !is LiveChannelChatEvent.Stop || event.scope != scope) return false
        val lookup = sessionLookup() ?: return false
        val wasCurrent = lookup.matchesSession(session)
        val changed = synchronized(lock) {
            if (retired) return false
            retireLocked()
        }
        try {
            if (changed) publish()
            // The clear observer may replace the connection or invalidate the scope.
            return wasCurrent && lookup.matchesSession(session) &&
                synchronized(lock) { currentSessionLookup != null }
        } finally {
            synchronized(lock) { currentSessionLookup = null }
        }
    }

    /** Queue one independent read. Poll again explicitly after delivery. */
    fun poll(expectedScope: LiveChatScope): Boolean {
        if (expectedScope != scope || !issuerIsCurrent()) return false
        val read = synchronized(lock) {
            if (activeOwner == null || pendingRead != null) return false
            Read().also { pendingRead = it }
        }
        return try {
            serialWorker.execute { receive(read) }
            true
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                if (!read.claimed && pendingRead === read) pendingRead = null
                read.claimed
            }
        }
    }

    /** Keep the current session scope on permanent chat revocation. Pass null on disconnect. */
    fun updateScope(currentScope: LiveChatScope?, rosterChanged: Boolean) {
        if (currentScope != scope) return close()
        val owner = synchronized(lock) { activeOwner }
        val revoke = rosterChanged || (owner != null && !canRead(owner))
        val changed = synchronized(lock) { (revoke || clearPending) && revokeLocked() }
        if (changed) publish()
    }

    override fun close() {
        val changed = synchronized(lock) {
            currentSessionLookup = null
            if (retired) return
            retireLocked()
        }
        if (changed) publish()
    }

    private fun retireLocked(): Boolean {
        retired = true
        return revokeLocked()
    }

    private fun sessionLookup(): (() -> LiveChatSession?)? =
        synchronized(lock) { if (retired) null else currentSessionLookup }

    private fun issuerIsCurrent(): Boolean = sessionLookup()?.matchesSession(session) == true

    private fun revokeLocked(keepRead: Read? = null): Boolean {
        val changed = projection != null || pendingRead != null || clearPending
        activeOwner = null
        projection = null
        pendingRead = keepRead
        clearPending = false
        return changed
    }

    private fun receive(read: Read) {
        val owner = synchronized(lock) {
            if (pendingRead !== read || read.claimed) return
            (activeOwner ?: return).also { read.claimed = true }
        }
        val message = try {
            if (canRead(owner)) {
                if (synchronized(lock) { pendingRead !== read }) return
                owner.takeChannel(ownerScope, scope.channel)
                    ?.takeIf { it.isValidInteractiveChannelText() }?.let(::VerifiedRemote)
            } else {
                revokeRead(read)
                null
            }
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            revokeRead(read)
            null
        }
        if (synchronized(lock) { pendingRead !== read }) return
        try {
            ui.execute {
                val deliveringOwner = synchronized(lock) {
                    if (pendingRead !== read) return@execute
                    activeOwner
                }
                val authorized = deliveringOwner != null && canRead(deliveringOwner)
                val changed = synchronized(lock) {
                    if (pendingRead !== read) return@execute
                    if (authorized) applyResultLocked(message) else revokeLocked()
                }
                if (changed) publish()
            }
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                if (pendingRead !== read) return
                // Fence even a callback retained by the executor. Only the UI may publish the clear.
                clearPending = revokeLocked()
            }
        }
    }

    private fun canRead(owner: VerifiedInteractiveOwner): Boolean =
        issuerIsCurrent() && owner.canRead(ownerScope, session) && issuerIsCurrent()

    private fun revokeRead(read: Read) = synchronized(lock) {
        // Keep the pending read to deliver the null notification unless it is retired first.
        pendingRead === read && revokeLocked(keepRead = read)
    }

    private fun applyResultLocked(message: VerifiedRemote?): Boolean {
        pendingRead = null
        val current = projection ?: return false
        if (message == null) return false
        val history = ArrayList(current.messages)
        if (history.size == HistoryLimit) history.removeAt(0)
        history.add(message)
        projection = current.copy(messages = Collections.unmodifiableList(history))
        return true
    }

    private fun publish() {
        try {
            onConversationChanged(conversation)
        } catch (failure: Exception) {
            // Observer failures cannot interrupt the owner's Stop acknowledgement.
            if (failure is InterruptedException) Thread.currentThread().interrupt()
        }
    }

    companion object {
        private const val HistoryLimit = 64
        private val epochs = AtomicLong()

        /**
         * [currentSession] reads the trusted connection issuer, or null when disconnected.
         * The lookup must be thread-safe and nonblocking on both the worker and UI threads.
         * Keep it independent of text access and free of references to the text owner or its native
         * handles. Each replacement connection must publish a new issuer.
         */
        fun admit(
            owner: VerifiedInteractiveOwner?,
            currentSession: () -> LiveChatSession?,
            selectedChannel: LiveChatChannel,
            serialWorker: Executor,
            ui: Executor,
            onConversationChanged: (LiveChatConversation?) -> Unit,
        ): InteractiveChannelChat? {
            if (owner == null) return null
            val session = owner.session
            val ownerScope = owner.scope
            if (ownerScope.channel != selectedChannel || !currentSession.matchesSession(session) ||
                !owner.canRead(ownerScope, session) ||
                !currentSession.matchesSession(session)
            ) return null
            val scope = LiveChatScope(LiveChatEpoch(epochs.updateAndGet { Math.addExact(it, 1L) }), selectedChannel)
            return InteractiveChannelChat(
                scope, session, owner, currentSession, ownerScope, serialWorker, ui, onConversationChanged,
            )
        }
    }
}

private fun (() -> LiveChatSession?).matchesSession(expectedSession: LiveChatSession): Boolean = try {
    this() === expectedSession
} catch (failure: Exception) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
    false
}

private fun InteractiveChannelChat.VerifiedInteractiveOwner.canRead(
    expectedScope: LiveChatScope,
    expectedSession: LiveChatSession,
): Boolean = try {
    val destination = if (session === expectedSession && scope == expectedScope) {
        textDestination(expectedScope, expectedScope.channel)
    } else null
    destination != null && session === expectedSession && destination.selectedChannel == expectedScope.channel &&
        destination.actualSettledChannel != null && destination.access == TextAccess.Allowed
} catch (failure: Exception) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
    false
}

// Match the strict encoding and byte bounds of the existing ChannelTextPort consumer.
private const val MaxInteractiveChannelTextBytes = 4096

private fun String.isValidInteractiveChannelText(): Boolean {
    if (isEmpty() || length > MaxInteractiveChannelTextBytes || '\u0000' in this) return false
    return try {
        Charsets.UTF_8.newEncoder().encode(CharBuffer.wrap(this)).remaining() <= MaxInteractiveChannelTextBytes
    } catch (_: CharacterCodingException) {
        false
    }
}
