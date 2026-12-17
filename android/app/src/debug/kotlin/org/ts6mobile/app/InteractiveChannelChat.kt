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
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatMessage.Outgoing
import org.ts6mobile.feature.LiveChatMessage.VerifiedRemote
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatScope
import org.ts6mobile.feature.LiveChatSendStatus

/**
 * Use on the UI thread and read [conversation] for the initial projection.
 * Executors enqueue in order or throw on rejection. Share the off-UI serial worker across admissions.
 * The session owner retires the admission before session changes and fences claimed native work.
 */
internal class InteractiveChannelChat private constructor(
    val scope: LiveChatScope,
    owner: VerifiedInteractiveOwner,
    private val serialWorker: Executor,
    private val ui: Executor,
    private val onConversationChanged: (LiveChatConversation?) -> Unit,
) : AutoCloseable {
    /**
     * Exclusive capability for an explicitly authorized interactive session and roster.
     * Keep these properties fixed. Send targets this channel. Take verifies the sole remote
     * member of this roster because ChannelTextPort supplies text without author identity.
     */
    interface VerifiedInteractiveOwner : ChannelTextPort {
        val channel: LiveChatChannel
        val channelName: String
        val localName: String
        val remoteName: String
    }

    private class Work(val send: Boolean) {
        var claimed = false
    }

    private val lock = Any()
    private var admittedConversation: LiveChatConversation? =
        LiveChatConversation(scope, owner.channelName, owner.localName, owner.remoteName)
    private var port: ChannelTextPort? = owner
    private val history = mutableListOf<LiveChatMessage>()
    private var requestId: LiveChatRequestId? = LiveChatRequestId(1)
    private var sending: Work? = null
    private var polling: Work? = null

    val conversation: LiveChatConversation?
        get() = synchronized(lock) {
            if (port == null) return@synchronized null
            admittedConversation?.copy(
                requestId = requestId.takeIf { sending == null },
                messages = Collections.unmodifiableList(ArrayList(history)),
            )
        }

    /** A true Stop lets the session owner stop the connection. A true Send consumes its grant. */
    fun onEvent(event: LiveChannelChatEvent): Boolean =
        event.scope == scope && when (event) {
            is LiveChannelChatEvent.Send -> submit(event)
            is LiveChannelChatEvent.Stop -> expire()
        }

    /** Queue one independent read. The caller chooses when to poll again. */
    fun poll(expectedScope: LiveChatScope): Boolean {
        val work = synchronized(lock) {
            if (expectedScope != scope || port == null || polling != null) return false
            Work(send = false).also { polling = it }
        }
        return dispatch(work)
    }

    /** Pass null on disconnect or authorization loss. A changed roster requires fresh admission. */
    fun updateScope(currentScope: LiveChatScope?, confirmedMuted: Boolean, rosterChanged: Boolean) {
        if (currentScope != scope || !confirmedMuted || rosterChanged) close()
    }

    override fun close() { expire() }

    private fun expire(): Boolean {
        synchronized(lock) {
            if (admittedConversation == null) return false
            clearLocked()
        }
        publish()
        return true
    }

    private fun clearLocked() {
        admittedConversation = null
        port = null
        history.clear()
        requestId = null
        sending = null
        polling = null
    }

    private fun submit(event: LiveChannelChatEvent.Send): Boolean {
        if (!event.text.isValidInteractiveChannelText() || event.text.isBlank()) return false
        val work = synchronized(lock) {
            if (port == null || sending != null || event.requestId != requestId) return false
            val consumed = event.requestId.value
            requestId = if (consumed < Long.MAX_VALUE) LiveChatRequestId(consumed + 1) else null
            appendLocked(Outgoing(event.text, LiveChatSendStatus.Pending))
            Work(send = true).also { sending = it }
        }
        publish()
        dispatch(work)
        return true
    }

    private fun dispatch(work: Work): Boolean {
        return try {
            serialWorker.execute { run(work) }
            true
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                if (work.claimed) return true
                if (!isCurrentLocked(work)) return false
                if (work.send) finishSendLocked(LiveChatSendStatus.Failed) else polling = null
            }
            if (work.send) publish()
            false
        }
    }

    private fun run(work: Work) {
        val (activePort, text) = synchronized(lock) {
            if (!isCurrentLocked(work) || work.claimed) return
            val text = if (work.send) history[pendingIndexLocked()].text else null
            work.claimed = true
            checkNotNull(port) to text
        }
        if (text == null) return receive(work, activePort)
        val status = try {
            if (activePort.sendChannel(text)) LiveChatSendStatus.AcceptedLocally else LiveChatSendStatus.Failed
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            LiveChatSendStatus.Uncertain
        }
        post(work) {
            finishSendLocked(status)
            true
        }
    }

    private fun receive(work: Work, activePort: ChannelTextPort) {
        val message = try {
            activePort.takeChannel()?.takeIf { it.isValidInteractiveChannelText() }?.let(::VerifiedRemote)
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            // Fence queued sends immediately if the read can no longer vouch for this admission.
            synchronized(lock) {
                if (!isCurrentLocked(work)) return
                port = null
            }
            post(work, retiring = true) {
                clearLocked()
                true
            }
            return
        }
        post(work) {
            polling = null
            if (message != null) appendLocked(message)
            message != null
        }
    }

    private fun post(work: Work, retiring: Boolean = false, applyLocked: () -> Boolean) {
        if (!synchronized(lock) { isCurrentLocked(work, retiring) }) return
        try {
            ui.execute {
                val changed = synchronized(lock) { isCurrentLocked(work, retiring) && applyLocked() }
                if (changed) publish()
            }
        } catch (_: RejectedExecutionException) {
            synchronized(lock) { if (isCurrentLocked(work, retiring)) clearLocked() }
        }
    }

    private fun finishSendLocked(status: LiveChatSendStatus) {
        val index = pendingIndexLocked()
        history[index] = (history[index] as Outgoing).copy(status = status)
        sending = null
    }

    private fun appendLocked(message: LiveChatMessage) {
        if (history.size == HistoryLimit) history.removeAt(if (pendingIndexLocked() == 0) 1 else 0)
        history.add(message)
    }

    private fun publish() = onConversationChanged(conversation)
    private fun isCurrentLocked(work: Work, retiring: Boolean = false) =
        (retiring || port != null) && work === (if (work.send) sending else polling)
    private fun pendingIndexLocked() = history.indexOfLast { it is Outgoing && it.status == LiveChatSendStatus.Pending }

    companion object {
        private const val HistoryLimit = 64
        private val epochs = AtomicLong()

        fun admit(
            owner: VerifiedInteractiveOwner?,
            confirmedMuted: Boolean,
            serialWorker: Executor,
            ui: Executor,
            onConversationChanged: (LiveChatConversation?) -> Unit,
        ): InteractiveChannelChat? {
            if (!confirmedMuted || owner == null) return null
            val scope = LiveChatScope(LiveChatEpoch(epochs.updateAndGet { Math.addExact(it, 1L) }), owner.channel)
            return InteractiveChannelChat(scope, owner, serialWorker, ui, onConversationChanged)
        }
    }
}

// Match the checked ChannelTextPort consumer's strict encoding and byte bounds.
private const val MaxInteractiveChannelTextBytes = 4096

private fun String.isValidInteractiveChannelText(): Boolean {
    if (isEmpty() || length > MaxInteractiveChannelTextBytes || '\u0000' in this) return false
    return try {
        Charsets.UTF_8.newEncoder().encode(CharBuffer.wrap(this)).remaining() <= MaxInteractiveChannelTextBytes
    } catch (_: CharacterCodingException) {
        false
    }
}
