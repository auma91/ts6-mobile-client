package org.ts6mobile.app

import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.snapshots.Snapshot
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
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatMessage.Outgoing
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSendStatus
import org.ts6mobile.feature.LiveChatSession

internal enum class TextAccess { Allowed, MembershipRequired, Denied, Unknown }

internal data class TextDestination(
    val selectedChannel: LiveChatChannel,
    /** Absent while placement is unsettled, including during a pending move. */
    val actualSettledChannel: LiveChatChannel?,
    /** Authority verified by the Android owner for the scoped channel and roster. */
    val readAccess: TextAccess,
    /** Send evidence for the selected channel. Map Rust `TextDestination.access` here. */
    val sendAccess: TextAccess = TextAccess.Unknown,
)

/**
 * Use on the UI thread and read [conversation] for the initial projection.
 * The UI executor delivers results on that thread. Share the off-UI serial worker across admissions.
 * The session owner retires the admission before changing sessions and fences claimed native work.
 */
internal class InteractiveChannelChat private constructor(
    val scope: LiveChatScope,
    val session: LiveChatSession,
    owner: VerifiedInteractiveOwner,
    currentSession: () -> LiveChatSession?,
    private val ownerScope: LiveChatScope,
    sendEnabled: Boolean,
    initialSendAccess: TextAccess,
    private val serialWorker: Executor,
    private val ui: Executor,
    private val onConversationChanged: () -> Unit,
) : AutoCloseable {
    /**
     * Bound to one session and selected channel. The owner verifies the remote author against
     * the named roster and fences claimed work when that roster or session is retired.
     * Keep the scope and display names fixed for this admission. Keep the issuer stable across
     * text gaps and regrants on the same trusted connection.
     */
    interface VerifiedInteractiveOwner {
        val session: LiveChatSession
        val scope: LiveChatScope
        val channelName: String
        val localName: String
        val remoteName: String

        /**
         * Nonblocking evidence for the supplied scope and target. Return null if the scope is stale.
         * Verify read authority independently of send permission and audio state.
         */
        fun textDestination(scope: LiveChatScope, target: LiveChatChannel): TextDestination?

        /**
         * Nonblocking. Atomically recheck scope, target and read authority with the selected channel's dequeue.
         * Throw if the route is no longer valid. Return null for an empty authorized queue.
         */
        fun takeChannel(scope: LiveChatScope, target: LiveChatChannel): String?
    }

    interface VerifiedInteractiveSender : VerifiedInteractiveOwner {
        /**
         * Nonblocking. Atomically recheck roster, scope, target, settled placement and both text
         * permissions with submission to the explicit target. Return false for a definite rejection
         * and true for local acceptance. Throw if the outcome is unknown.
         */
        fun sendChannel(scope: LiveChatScope, target: LiveChatChannel, text: String): Boolean
    }

    /** A submitted send became uncertain and its owner lost the chat route. */
    internal class RevokedSendUncertain : IllegalStateException("Chat send outcome uncertain")

    private sealed class Work {
        var claimed = false

        class Read : Work()

        class Send(val event: LiveChannelChatEvent.Send) : Work() {
            val message = Outgoing(event.text, LiveChatSendStatus.Pending)
            var dispatched = false
        }
    }

    private val lock = Any()
    private var activeOwner: VerifiedInteractiveOwner? = owner
    private var currentSessionLookup: (() -> LiveChatSession?)? = currentSession
    private var nextRequestId = if (sendEnabled) LiveChatRequestId(1) else null
    private var sendDenied = initialSendAccess != TextAccess.Allowed
    private var sendAccessRevision = 0L
    // Apply worker observations immediately and publish them on the UI thread.
    private var sendAccessChanged = false
    private var projection: LiveChatConversation? = LiveChatConversation(
        scope, owner.channelName, owner.localName, owner.remoteName,
        requestId = nextRequestId.takeUnless { sendDenied },
        session = session,
    )
    private var pendingRead: Work.Read? = null
    private var pendingSend: Work.Send? = null
    // Keep only the request identity if text is revoked before the native result returns.
    private var dispatchedRequest: LiveChatRequestId? = null
    private var revokedSendNotice: LiveChatConversation? = null
    private var failedDraft: LiveChannelChatEvent.Send? = null
    private var clearPending = false
    private var retired = false
    private var invalidationVersion = 0L
    private val uiDeliveryRejected = mutableStateOf(false)

    val conversation: LiveChatConversation?
        get() {
            // A rejected UI post withdraws the projection without notifying the UI observer.
            uiDeliveryRejected.value
            val current = synchronized(lock) { projection ?: revokedSendNotice } ?: return null
            return current.takeIf {
                issuerIsCurrent() && synchronized(lock) { !retired && (projection ?: revokedSendNotice) === it }
            }
        }

    /**
     * A true Stop acknowledges this scope once. The session owner must target [session]
     * and verify it is still current when applying the stop. A true Send consumes its grant.
     */
    fun onEvent(event: LiveChannelChatEvent): Boolean =
        event.scope == scope && when (event) {
            is LiveChannelChatEvent.Stop -> stop()
            is LiveChannelChatEvent.Send -> submit(event)
        }

    private fun stop(): Boolean {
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

    /** Recover the latest definite failure for its original admission and request. */
    fun recoverFailedDraft(expectedScope: LiveChatScope, requestId: LiveChatRequestId): String? {
        if (expectedScope != scope) return null
        val (owner, draft) = synchronized(lock) {
            val current = failedDraft ?: return null
            if (current.requestId != requestId) return null
            (activeOwner ?: return null) to current
        }
        if (readableDestinationOnUi(owner) == null) return null
        return synchronized(lock) { draft.text.takeIf { failedDraft === draft } }
    }

    /** Queue one independent read. Poll again explicitly after delivery. */
    fun poll(expectedScope: LiveChatScope): Boolean {
        if (expectedScope != scope || !issuerIsCurrent()) return false
        val read = synchronized(lock) {
            if (activeOwner == null || pendingRead != null) return false
            Work.Read().also { pendingRead = it }
        }
        return dispatch(read)
    }

    private fun submit(event: LiveChannelChatEvent.Send): Boolean {
        if (!event.text.isValidInteractiveChannelText() || event.text.isBlank()) return false
        val sender = synchronized(lock) {
            if (projection?.requestId != event.requestId) return false
            activeOwner as? VerifiedInteractiveSender ?: return false
        }
        if (readableDestinationOnUi(sender)?.sendAccess != TextAccess.Allowed) return false
        val send = synchronized(lock) {
            val current = projection ?: return false
            if (activeOwner !== sender || current.requestId != event.requestId) return false
            Work.Send(event).also {
                failedDraft = null
                projection = current.copy(requestId = null, messages = appendLocked(current.messages, it.message))
                pendingSend = it
            }
        }
        publish()

        // The observer may stop or revoke the admission, or the owner's route may have changed.
        if (!synchronized(lock) { isCurrentLocked(send) }) return false
        val destination = readableDestinationOnUi(sender)
        if (destination?.sendAccess != TextAccess.Allowed) {
            synchronized(lock) {
                if (!isCurrentLocked(send)) return false
                if (destination == null) revokeLocked() else finishSendLocked(send, LiveChatSendStatus.Failed)
            }
            publish()
            return false
        }
        return dispatch(send)
    }

    private fun dispatch(work: Work): Boolean {
        if (!synchronized(lock) { isCurrentLocked(work) }) return false
        return try {
            serialWorker.execute { run(work) }
            true
        } catch (_: RejectedExecutionException) {
            val currentIssuer = work is Work.Send && issuerIsCurrent()
            synchronized(lock) {
                if (work.claimed) return true
                if (!isCurrentLocked(work)) return false
                when (work) {
                    is Work.Read -> pendingRead = null
                    is Work.Send -> if (currentIssuer) finishSendLocked(work, LiveChatSendStatus.Failed) else revokeLocked()
                }
            }
            if (work is Work.Read) return false
            publish()
            currentIssuer
        }
    }

    /** Keep the current session scope on permanent chat revocation. Pass null on disconnect. */
    fun updateScope(currentScope: LiveChatScope?, rosterChanged: Boolean) {
        if (currentScope != scope) {
            close()
            return
        }
        val owner = synchronized(lock) { activeOwner }
        val revoke = rosterChanged || (owner != null && readableDestination(owner) == null)
        val changed = synchronized(lock) {
            (revoke || clearPending) && revokeLocked()
        }
        publish(changed)
    }

    private fun updateSendAccessLocked(access: TextAccess): Boolean {
        val current = projection ?: return false
        val denied = access != TextAccess.Allowed
        if (denied != sendDenied) {
            sendDenied = denied
            sendAccessRevision++
        }
        val send = pendingSend
        if (sendDenied && send != null && !send.dispatched) {
            finishSendLocked(send, LiveChatSendStatus.Failed)
            return true
        }
        if (send != null) return false
        // Retire an unused grant once and withhold its successor until regrant.
        val offered = current.requestId
        if (sendDenied && offered != null) nextRequestId = offered.next()
        val requestId = nextRequestId.takeUnless { sendDenied }
        if (requestId == offered) return false
        projection = current.copy(requestId = requestId)
        return true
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
        dispatchedRequest = null
        val hadNotice = revokedSendNotice != null
        revokedSendNotice = null
        return revokeLocked() || hadNotice
    }

    private fun sessionLookup(): (() -> LiveChatSession?)? =
        synchronized(lock) { if (retired) null else currentSessionLookup }

    private fun issuerIsCurrent(): Boolean = sessionLookup()?.matchesSession(session) == true

    private fun readableDestinationOnUi(owner: VerifiedInteractiveOwner): TextDestination? {
        val destination = readableDestination(owner) ?: return null
        publish(changed = false)
        return destination.takeIf { issuerIsCurrent() && owner.scope == ownerScope }
    }

    private fun readableDestination(owner: VerifiedInteractiveOwner): TextDestination? {
        val revision = synchronized(lock) {
            if (activeOwner !== owner) return null
            sendAccessRevision
        }
        if (!issuerIsCurrent()) return null
        val destination = owner.readableDestination(ownerScope, session) ?: return null
        if (!issuerIsCurrent()) return null
        return synchronized(lock) {
            if (activeOwner !== owner) return null
            // A lookup crossing an access change can revoke the current grant, but cannot renew it.
            if (revision != sendAccessRevision && destination.sendAccess == TextAccess.Allowed) {
                return@synchronized destination.copy(sendAccess = TextAccess.Unknown)
            }
            sendAccessChanged = updateSendAccessLocked(destination.sendAccess) || sendAccessChanged
            destination
        }
    }

    private fun revokeLocked(failedWork: Work? = null): Boolean {
        val changed = projection != null || pendingRead != null || pendingSend != null || clearPending
        activeOwner = null
        projection = null
        pendingRead = failedWork as? Work.Read
        pendingSend = failedWork as? Work.Send
        failedDraft = null
        clearPending = false
        sendAccessChanged = false
        return changed
    }

    private fun isCurrentLocked(work: Work): Boolean = when (work) {
        is Work.Read -> pendingRead === work
        is Work.Send -> pendingSend === work
    }

    private fun run(work: Work) {
        val owner = synchronized(lock) {
            if (!isCurrentLocked(work) || work.claimed) return
            val admittedOwner = activeOwner ?: return
            work.claimed = true
            admittedOwner
        }
        when (work) {
            is Work.Read -> receive(work, owner)
            is Work.Send -> send(work, owner as VerifiedInteractiveSender)
        }
    }

    private fun send(work: Work.Send, owner: VerifiedInteractiveSender) {
        val destination = readableDestination(owner)
        if (destination == null) {
            revokeWork(work)
            post(work) { false }
            return
        }
        val allowed = destination.sendAccess == TextAccess.Allowed
        val requestId = work.event.requestId
        val current = synchronized(lock) {
            isCurrentLocked(work).also {
                if (it && allowed) {
                    work.dispatched = true
                    dispatchedRequest = requestId
                }
            }
        }
        if (!current) {
            post(work) { false }
            return
        }
        val status = if (allowed) {
            try {
                if (owner.sendChannel(ownerScope, scope.channel, work.message.text)) {
                    LiveChatSendStatus.AcceptedLocally
                } else {
                    LiveChatSendStatus.Failed
                }
            } catch (_: RevokedSendUncertain) {
                postRevokedSendUncertain(requestId, owner.session === session && owner.scope == ownerScope)
                return
            } catch (failure: Exception) {
                if (failure is InterruptedException) Thread.currentThread().interrupt()
                LiveChatSendStatus.Uncertain
            }
        } else {
            LiveChatSendStatus.Failed
        }
        synchronized(lock) {
            if (dispatchedRequest == requestId) dispatchedRequest = null
        }
        post(work) {
            finishSendLocked(work, status)
            true
        }
    }

    private fun postRevokedSendUncertain(requestId: LiveChatRequestId, ownerMatches: Boolean) {
        val current = ownerMatches && issuerIsCurrent()
        synchronized(lock) {
            if (dispatchedRequest != requestId) return
            clearPending = revokeLocked() || current
            if (current) {
                revokedSendNotice = LiveChatConversation(
                    scope, "", "", "",
                    session = session,
                    revokedSendUncertain = true,
                )
            }
        }
        try {
            ui.execute {
                val sameIssuer = issuerIsCurrent()
                val changed = synchronized(lock) {
                    if (dispatchedRequest != requestId) return@execute
                    dispatchedRequest = null
                    if (!sameIssuer) revokedSendNotice = null
                    clearPending.also { clearPending = false }
                }
                if (sameIssuer) publish(changed, currentIssuerOnly = true)
            }
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                if (dispatchedRequest != requestId) return
                dispatchedRequest = null
            }
            Snapshot.withMutableSnapshot { uiDeliveryRejected.value = true }
        }
    }

    private fun receive(read: Work.Read, owner: VerifiedInteractiveOwner) {
        val message = try {
            if (readableDestination(owner) != null) {
                if (synchronized(lock) { pendingRead !== read }) return
                owner.takeChannel(ownerScope, scope.channel)
                    ?.takeIf { it.isValidInteractiveChannelText() }?.let(::VerifiedRemote)
            } else {
                revokeWork(read)
                null
            }
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            revokeWork(read)
            null
        }
        post(read) {
            pendingRead = null
            val current = projection ?: return@post false
            if (message == null) return@post false
            projection = current.copy(messages = appendLocked(current.messages, message))
            true
        }
    }

    private fun post(work: Work, applyLocked: () -> Boolean) {
        if (!synchronized(lock) { isCurrentLocked(work) || sendAccessChanged }) return
        try {
            ui.execute {
                val deliveringOwner = synchronized(lock) {
                    if (!isCurrentLocked(work) && !sendAccessChanged) return@execute
                    activeOwner
                }
                val authorized = deliveringOwner?.let(::readableDestination) != null
                val changed = synchronized(lock) {
                    if (!isCurrentLocked(work) && !sendAccessChanged) return@execute
                    when {
                        !authorized -> revokeLocked()
                        isCurrentLocked(work) -> applyLocked()
                        else -> false
                    }
                }
                publish(changed, currentIssuerOnly = true)
            }
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                if (!isCurrentLocked(work) && !sendAccessChanged) return
                // Fence even a callback retained by the executor. Only the UI may publish the clear.
                clearPending = revokeLocked()
            }
            Snapshot.withMutableSnapshot { uiDeliveryRejected.value = true }
        }
    }

    private fun revokeWork(work: Work) = synchronized(lock) {
        if (!isCurrentLocked(work)) return@synchronized
        // Fence other work now. Keep this task's null notification until delivery or retirement.
        revokeLocked(failedWork = work)
    }

    private fun finishSendLocked(send: Work.Send, status: LiveChatSendStatus) {
        val current = checkNotNull(projection)
        val history = ArrayList(current.messages)
        val index = history.indexOfFirst { it === send.message }
        history[index] = send.message.copy(status = status)
        nextRequestId = send.event.requestId.next()
        projection = current.copy(
            requestId = nextRequestId.takeUnless { sendDenied },
            messages = Collections.unmodifiableList(history),
        )
        pendingSend = null
        failedDraft = send.event.takeIf { status == LiveChatSendStatus.Failed }
    }

    private fun appendLocked(history: List<LiveChatMessage>, message: LiveChatMessage): List<LiveChatMessage> {
        val updated = ArrayList(history)
        if (updated.size == HistoryLimit) {
            // Keep the pending entry addressable until its local result is delivered.
            updated.removeAt(if (updated[0] === pendingSend?.message) 1 else 0)
        }
        updated.add(message)
        return Collections.unmodifiableList(updated)
    }

    private fun publish(changed: Boolean = true, currentIssuerOnly: Boolean = false) {
        val version = synchronized(lock) {
            if (!changed && !sendAccessChanged) return
            sendAccessChanged = false
            ++invalidationVersion
        }
        try {
            if (currentIssuerOnly) {
                if (!issuerIsCurrent()) return
                // A reentrant invalidation already notified the observer of the newer state.
                if (synchronized(lock) { retired || invalidationVersion != version }) return
            }
            onConversationChanged()
        } catch (failure: Exception) {
            // Observer failures cannot interrupt dispatch or the owner's Stop acknowledgement.
            if (failure is InterruptedException) Thread.currentThread().interrupt()
        }
    }

    companion object {
        private const val HistoryLimit = 64
        private val epochs = AtomicLong()

        fun admit(
            owner: VerifiedInteractiveOwner?,
            currentSession: () -> LiveChatSession?,
            selectedChannel: LiveChatChannel,
            serialWorker: Executor,
            ui: Executor,
            onConversationChanged: () -> Unit,
        ): InteractiveChannelChat? =
            admit(
                owner, currentSession, selectedChannel, serialWorker, ui,
                sendEnabled = false, onConversationChanged = onConversationChanged,
            )

        /**
         * [currentSession] reads the trusted connection issuer, or null when disconnected.
         * The lookup must be thread-safe and nonblocking on both the worker and UI threads.
         * Keep it independent of text access and free of references to the text owner or its native
         * handles. Each replacement connection must publish a new issuer.
         * [onConversationChanged] invalidates the UI. Read [conversation] from the current bridge
         * when handling the signal.
         */
        fun admit(
            owner: VerifiedInteractiveOwner?,
            currentSession: () -> LiveChatSession?,
            selectedChannel: LiveChatChannel,
            serialWorker: Executor,
            ui: Executor,
            sendEnabled: Boolean,
            onConversationChanged: () -> Unit,
        ): InteractiveChannelChat? {
            if (owner == null) return null
            val session = owner.session
            val ownerScope = owner.scope
            if (ownerScope.channel != selectedChannel || !currentSession.matchesSession(session)) return null
            val destination = owner.readableDestination(ownerScope, session) ?: return null
            if (!currentSession.matchesSession(session)) return null
            val sendCapable = sendEnabled && owner is VerifiedInteractiveSender
            val scope = LiveChatScope(LiveChatEpoch(epochs.updateAndGet { Math.addExact(it, 1L) }), selectedChannel)
            return InteractiveChannelChat(
                scope, session, owner, currentSession, ownerScope, sendCapable, destination.sendAccess,
                serialWorker, ui, onConversationChanged,
            )
        }
    }
}

private fun LiveChatRequestId.next(): LiveChatRequestId? =
    if (value < Long.MAX_VALUE) LiveChatRequestId(value + 1) else null

private fun (() -> LiveChatSession?).matchesSession(expectedSession: LiveChatSession): Boolean = try {
    this() === expectedSession
} catch (failure: Exception) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
    false
}

private fun InteractiveChannelChat.VerifiedInteractiveOwner.readableDestination(
    expectedScope: LiveChatScope,
    expectedSession: LiveChatSession,
): TextDestination? = try {
    val destination = if (session === expectedSession && scope == expectedScope) {
        textDestination(expectedScope, expectedScope.channel)
    } else null
    destination?.takeIf {
        session === expectedSession && scope == expectedScope && it.selectedChannel == expectedScope.channel &&
            it.actualSettledChannel != null && it.readAccess == TextAccess.Allowed
    }
} catch (failure: Exception) {
    if (failure is InterruptedException) Thread.currentThread().interrupt()
    null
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
