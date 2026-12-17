package org.ts6mobile.app

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.SystemClock.elapsedRealtime
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.OpenOption
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardOpenOption.READ
import java.nio.file.StandardOpenOption.WRITE
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.FutureTask
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LiveChannelChatEvent
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatMessage
import org.ts6mobile.feature.LiveChatRequestId
import org.ts6mobile.feature.LiveChatSendStatus

private const val AndroidCheck = "TS6 native Android check"
private const val WindowsReply = "TS6 native Windows reply"
private const val ProofSize = 32
private const val MaxRecord = 1280
private const val ExternalWait = 25_000L
private const val AttemptLimit = 90_000L
private const val CleanupReserve = 5_000L
private const val MainCleanupWait = 500L

/** Explicit entry point for disposable instrumentation. */
internal object PairedChatDriver {
    enum class Outcome { VERIFIED_AND_STOPPED, FAILED, UNVERIFIED_RELEASE }

    fun run(context: Context, epoch: LiveChatEpoch, request: LiveChatRequestId): Outcome {
        check(Looper.myLooper() != Looper.getMainLooper()) { "Paired driver requires a worker thread" }
        val deadline = elapsedRealtime() + AttemptLimit
        val activeUntil = deadline - CleanupReserve
        val files = try { PairedChatFiles(context.noBackupFilesDir.toPath(), activeUntil) }
        catch (_: Exception) { return Outcome.FAILED }
        val main = Handler(Looper.getMainLooper())
        val ui = Executor { if (!main.post(it)) throw RejectedExecutionException("Main queue unavailable") }
        val worker = Executors.newSingleThreadExecutor { Thread(it, "paired-chat-dispatch") }
        val retired = CountDownLatch(1)
        val end = AtomicReference<CloseResult?>()
        val owner = PairedNativeChat(epoch, request, files::takeRecord, files::exchangeProof, files::awaitGo) {
            end.set(it)
            retired.countDown()
        }
        var chat: LabChannelChat? = null // Main thread only.
        var projectionScheduled = false

        fun drive(): Boolean {
            var readyPlacement: LabChannelChat.Placement? = null
            if (!waitFor(activeUntil, { retired.count == 0L }) {
                    readyPlacement = owner.current().admission?.placement
                    readyPlacement != null
                }) return false
            files.requireNoEarlyFinish()
            val replyUntil = externalDeadline(activeUntil)
            projectionScheduled = true
            onMain(ui, replyUntil) {
                val projection = checkNotNull(LabChannelChat.create(owner::current, owner, worker, ui, owner::close) {})
                chat = projection
                projection.refresh()
                check(owner.current().admission?.placement == readyPlacement)
                val conversation = checkNotNull(projection.state.conversation)
                check(conversation.scope.epoch == epoch && conversation.requestId == request)
                projection.onEvent(LiveChannelChatEvent.Send(conversation.scope, request, AndroidCheck))
            }
            if (!waitFor(replyUntil, { retired.count == 0L }) {
                    files.requireNoEarlyFinish()
                    onMain(ui, replyUntil) { checkNotNull(chat).pollForReply() }
                }) return false
            files.publishReceived()
            val finishUntil = externalDeadline(activeUntil)
            return waitFor(finishUntil, { retired.count == 0L }) {
                onMain(ui, finishUntil) {
                    // Refresh checks the ready scope, local handle and verified peer against current().
                    chat?.refresh()
                    check(chat?.state?.admittedScope != null)
                }
                files.takeFinish()
            }
        }

        var started = false
        var finished = false
        var interrupted = false
        var usedFallback = false
        var cleaned: Boolean
        val stoppedOnMain = AtomicBoolean()
        fun fenceOwnerAndDispatch() {
            try { if (started) owner.close() } finally { worker.shutdownNow() }
        }
        try {
            if (Thread.currentThread().isInterrupted) throw InterruptedException()
            if (files.isFresh() && elapsedRealtime() < activeUntil) {
                owner.start()
                started = true
                finished = drive()
            }
        } catch (_: InterruptedException) {
            interrupted = true
        } catch (_: Exception) {
            // Return only a typed outcome from the private harness.
        } finally {
            interrupted = Thread.interrupted() || interrupted
            val cleanupStarted = elapsedRealtime()
            val cleanupUntil = minOf(deadline, cleanupStarted + CleanupReserve) - 500
            if (projectionScheduled) {
                val closeResult = closePairedProjection(
                    postToMain = main::post,
                    mainUntil = minOf(cleanupUntil, cleanupStarted + MainCleanupWait),
                    closeProjection = {
                        try {
                            chat?.let { projection ->
                                projection.refresh()
                                projection.state.admittedScope?.let { scope ->
                                    projection.onEvent(LiveChannelChatEvent.Stop(scope))
                                    stoppedOnMain.set(true)
                                }
                            }
                        } catch (_: Exception) {
                            // An incomplete main-thread Stop cannot count as success.
                        } finally {
                            try {
                                chat?.close()
                            } finally {
                                chat = null
                            }
                        }
                    },
                    fenceOwnerAndDispatch = ::fenceOwnerAndDispatch,
                )
                interrupted = closeResult.interrupted || interrupted
                usedFallback = closeResult.usedFallback
            } else {
                fenceOwnerAndDispatch()
            }
            if (started) interrupted = awaitCleanup(retired, cleanupUntil) || interrupted
            cleaned = files.cleanup()
            if (interrupted) Thread.currentThread().interrupt()
        }
        return when {
            started && (retired.count != 0L || end.get() == CloseResult.UNVERIFIED_RELEASE) -> Outcome.UNVERIFIED_RELEASE
            finished && stoppedOnMain.get() && cleaned && !interrupted && !usedFallback &&
                end.get() == CloseResult.STOPPED &&
                elapsedRealtime() <= deadline -> Outcome.VERIFIED_AND_STOPPED
            else -> Outcome.FAILED
        }
    }
}

internal data class PairedProjectionClose(val usedFallback: Boolean, val interrupted: Boolean)

internal fun closePairedProjection(
    postToMain: (Runnable) -> Boolean,
    mainUntil: Long,
    closeProjection: () -> Unit,
    fenceOwnerAndDispatch: () -> Unit,
): PairedProjectionClose {
    val completed = CountDownLatch(1)
    val posted = postToMain(Runnable {
        try { closeProjection() } finally {
            try { fenceOwnerAndDispatch() } finally { completed.countDown() }
        }
    })
    val interrupted = posted && awaitCleanup(completed, mainUntil)
    val usedFallback = !posted || completed.count != 0L
    // Fence on the driver worker now. A queued main close can still clear the projection later.
    if (usedFallback) fenceOwnerAndDispatch()
    return PairedProjectionClose(usedFallback, interrupted)
}

private fun LabChannelChat.pollForReply(): Boolean {
    refresh()
    val messages = checkNotNull(state.conversation).messages
    val outgoing = messages.firstOrNull() as? LiveChatMessage.Outgoing
    if (outgoing?.status == LiveChatSendStatus.Pending) return false
    check(outgoing?.status == LiveChatSendStatus.AcceptedLocally && !receiveUncertain) { "Paired exchange failed" }
    val reply = messages.filterIsInstance<LiveChatMessage.VerifiedRemote>().singleOrNull()
    if (reply == null) {
        poll()
        return false
    }
    check(reply.text == WindowsReply) { "Paired exchange failed" }
    return true
}

/** File protocol used only under the target app's private no-backup directory. */
internal class PairedChatFiles(private val root: Path, private val activeUntil: Long) {
    private val record = root.resolve("owner.bin")
    private val proof = root.resolve("proof.bin")
    private val peer = root.resolve("peer.bin")
    private val ready = root.resolve("ready")
    private val go = root.resolve("go")
    private val received = root.resolve("received")
    private val finish = root.resolve("finish")
    private val markers = listOf(proof, peer, ready, go, received, finish)
    private val temporary = mutableSetOf<Path>()
    private var recordTaken = false
    private var closed = false

    fun isFresh(): Boolean = Files.isRegularFile(record, NOFOLLOW_LINKS) &&
        Files.newDirectoryStream(root).use { entries -> entries.all { it.fileName == record.fileName } }

    @Synchronized
    fun takeRecord(): ByteArray? {
        if (recordTaken || closed) return null
        recordTaken = true
        return consume(record, 1, MaxRecord)
    }

    fun exchangeProof(local: ByteArray, cancelled: () -> Boolean): ByteArray? {
        if (local.size != ProofSize || cancelled()) return null
        check(!exists(peer) && !exists(go) && !exists(finish)) { "Unexpected paired signal" }
        if (!publish(proof, local)) return null
        var transferred = false
        try {
            if (!waitFor(externalDeadline(activeUntil), cancelled) { exists(peer) }) return null
            val bytes = consume(peer, ProofSize, ProofSize) ?: return null
            if (cancelled()) {
                bytes.fill(0)
                return null
            }
            transferred = true
            return bytes
        } finally {
            if (!transferred) {
                try { deleteFile(peer) } finally { deleteFile(proof) }
            }
        }
    }

    fun awaitGo(cancelled: () -> Boolean): Boolean {
        if (cancelled()) return false
        check(!exists(go) && !exists(finish)) { "Unexpected paired signal" }
        if (!publish(ready, ByteArray(0))) return false
        // The host publishes go after both peers have reported readiness.
        return waitFor(externalDeadline(activeUntil), cancelled) {
            requireNoEarlyFinish()
            consume(go, 0, 0) != null
        }
    }

    fun requireNoEarlyFinish() = check(!exists(finish)) { "Unexpected paired signal" }

    fun publishReceived() {
        requireNoEarlyFinish()
        check(publish(received, ByteArray(0))) { "Paired exchange closed" }
    }

    fun takeFinish(): Boolean = consume(finish, 0, 0) != null

    @Synchronized
    fun cleanup(): Boolean {
        closed = true
        var clean = true
        for (path in markers + temporary.toList()) {
            try { deleteFile(path) } catch (_: Exception) { clean = false }
        }
        try { consume(record, 1, MaxRecord)?.fill(0) } catch (_: Exception) { clean = false }
        return clean
    }

    @Synchronized
    private fun publish(path: Path, content: ByteArray): Boolean {
        if (closed) return false
        check(!exists(path)) { "Unexpected paired signal" }
        val staging = Files.createTempFile(root, ".paired-", null)
        temporary.add(staging)
        try {
            Files.write(staging, content)
            Files.move(staging, path, ATOMIC_MOVE)
        } finally {
            Files.deleteIfExists(staging)
            temporary.remove(staging)
        }
        return true
    }

    @Synchronized
    private fun consume(path: Path, minimum: Int, maximum: Int): ByteArray? {
        if (!exists(path)) return null
        var bytes: ByteArray? = null
        try {
            check(Files.isRegularFile(path, NOFOLLOW_LINKS)) { "Invalid paired input" }
            val options: Set<OpenOption> =
                if (path == record) setOf(READ, WRITE, NOFOLLOW_LINKS) else setOf(READ, NOFOLLOW_LINKS)
            FileChannel.open(path, options).use { channel ->
                val size = channel.size()
                check(size in minimum.toLong()..maximum.toLong()) { "Invalid paired input" }
                val content = ByteArray(size.toInt()).also { bytes = it }
                val buffer = ByteBuffer.wrap(content)
                try {
                    while (buffer.hasRemaining()) check(channel.read(buffer) > 0) { "Incomplete paired read" }
                    check(channel.size() == size) { "Changed paired input" }
                } finally {
                    if (path == record) {
                        channel.position(0)
                        val zeros = ByteBuffer.allocate(content.size)
                        while (zeros.hasRemaining()) check(channel.write(zeros) > 0) { "Incomplete paired wipe" }
                        channel.force(true)
                    }
                }
            }
            Files.delete(path)
            return bytes
        } catch (failure: Exception) {
            bytes?.fill(0)
            deleteFile(path)
            throw failure
        }
    }

    private fun exists(path: Path) = Files.exists(path, NOFOLLOW_LINKS)

    private fun deleteFile(path: Path) {
        check(!Files.isDirectory(path, NOFOLLOW_LINKS)) { "Unexpected paired entry" }
        Files.deleteIfExists(path)
    }
}

private fun externalDeadline(activeUntil: Long) = minOf(activeUntil, elapsedRealtime() + ExternalWait)

private fun <T> onMain(ui: Executor, until: Long, action: () -> T): T {
    val remaining = until - elapsedRealtime()
    check(remaining > 0) { "Paired wait expired" }
    val task = FutureTask<T> {
        check(elapsedRealtime() < until) { "Paired wait expired" }
        action()
    }
    ui.execute(task)
    return try { task.get(minOf(remaining, ExternalWait), MILLISECONDS) } finally { task.cancel(false) }
}

private fun waitFor(until: Long, cancelled: () -> Boolean, ready: () -> Boolean): Boolean {
    while (!cancelled() && elapsedRealtime() < until) {
        if (Thread.currentThread().isInterrupted) throw InterruptedException()
        if (ready()) return !cancelled() && elapsedRealtime() < until
        val remaining = until - elapsedRealtime()
        if (remaining > 0) Thread.sleep(minOf(40L, remaining))
    }
    return false
}

private fun awaitCleanup(retired: CountDownLatch, until: Long): Boolean {
    var interrupted = false
    while (retired.count != 0L && elapsedRealtime() < until) {
        try { retired.await((until - elapsedRealtime()).coerceAtLeast(0), MILLISECONDS) }
        catch (_: InterruptedException) { interrupted = true }
    }
    return interrupted
}
