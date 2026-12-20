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

/**
 * Use on the UI thread and read [conversation] for the initial receive-only projection.
 * The UI executor delivers results on that thread. Share the off-UI serial worker across admissions.
 * The session owner retires the admission before changing sessions and fences claimed native work.
 */
internal class InteractiveChannelChat private constructor(
    val scope: LiveChatScope,
    owner: VerifiedInteractiveOwner,
    private val serialWorker: Executor,
    private val ui: Executor,
    private val onConversationChanged: (LiveChatConversation?) -> Unit,
) : AutoCloseable {
    /**
     * Exclusive capability for an explicitly authorized interactive session, channel and roster.
     * Keep these properties fixed. Reads verify the sole remote member of this roster because
     * ChannelTextPort supplies text without an author identity.
     */
    interface VerifiedInteractiveOwner : ChannelTextPort {
        val channel: LiveChatChannel
        val channelName: String
        val localName: String
        val remoteName: String
    }

    private class Read {
        var claimed = false
    }

    private val lock = Any()
    private var port: ChannelTextPort? = owner
    private var projection: LiveChatConversation? =
        LiveChatConversation(scope, owner.channelName, owner.localName, owner.remoteName, requestId = null)
    private var pendingRead: Read? = null
    private var retired = false

    val conversation: LiveChatConversation?
        get() = synchronized(lock) { projection }

    /** A true Stop lets the session owner stop the current connection once. */
    fun onEvent(event: LiveChannelChatEvent): Boolean =
        event is LiveChannelChatEvent.Stop && event.scope == scope && retire()

    /** Queue one independent read. Poll again explicitly after delivery. */
    fun poll(expectedScope: LiveChatScope): Boolean {
        val read = synchronized(lock) {
            if (expectedScope != scope || port == null || pendingRead != null) return false
            Read().also { pendingRead = it }
        }
        return try {
            serialWorker.execute { receive(read) }
            true
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                if (read.claimed) return true
                if (pendingRead === read) pendingRead = null
                false
            }
        }
    }

    /** Keep the current session scope on permanent chat revocation. Pass null on disconnect. */
    fun updateScope(
        currentScope: LiveChatScope?,
        confirmedMuted: Boolean,
        rosterChanged: Boolean,
        chatAuthorized: Boolean = true,
    ) {
        when {
            currentScope != scope -> close()
            rosterChanged || !confirmedMuted || !chatAuthorized ->
                if (synchronized(lock) { revokeLocked() }) publish()
        }
    }

    override fun close() {
        retire()
    }

    private fun retire(): Boolean {
        val changed = synchronized(lock) {
            if (retired) return false
            retired = true
            revokeLocked()
        }
        if (changed) publish()
        return true
    }

    private fun revokeLocked(): Boolean {
        val changed = projection != null || pendingRead != null
        port = null
        projection = null
        pendingRead = null
        return changed
    }

    private fun receive(read: Read) {
        val activePort = synchronized(lock) {
            if (pendingRead !== read || read.claimed) return
            val admittedPort = port ?: return
            read.claimed = true
            admittedPort
        }
        val message = try {
            activePort.takeChannel()?.takeIf { it.isValidInteractiveChannelText() }?.let(::VerifiedRemote)
        } catch (failure: Exception) {
            if (failure is InterruptedException) Thread.currentThread().interrupt()
            synchronized(lock) {
                if (pendingRead !== read) return
                // Revoke immediately. The read still owns the null notification until delivery or retirement.
                port = null
                projection = null
            }
            null
        }
        if (synchronized(lock) { pendingRead !== read }) return
        try {
            ui.execute {
                if (synchronized(lock) { applyResultLocked(read, message) }) publish()
            }
        } catch (_: RejectedExecutionException) {
            synchronized(lock) {
                if (pendingRead !== read) return
                revokeLocked()
            }
        }
    }

    private fun applyResultLocked(read: Read, message: VerifiedRemote?): Boolean {
        if (pendingRead !== read) return false
        pendingRead = null
        val current = projection ?: return true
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
