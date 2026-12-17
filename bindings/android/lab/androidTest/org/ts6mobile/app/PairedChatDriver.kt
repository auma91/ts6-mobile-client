package org.ts6mobile.app

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.SystemClock.elapsedRealtime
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
        val cleaned: Boolean
        val outcome = try {
            if (files.isFresh()) runAttempt(files, epoch, request, deadline, activeUntil) else Outcome.FAILED
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            Outcome.FAILED
        } catch (_: Exception) {
            Outcome.FAILED
        } finally {
            // Cover setup, including failures before the owner or dispatch worker can start.
            cleaned = files.cleanup()
        }
        if (outcome == Outcome.VERIFIED_AND_STOPPED &&
            (!cleaned || Thread.currentThread().isInterrupted || elapsedRealtime() > deadline)
        ) return Outcome.FAILED
        return outcome
    }

    private fun runAttempt(
        files: PairedChatFiles,
        epoch: LiveChatEpoch,
        request: LiveChatRequestId,
        deadline: Long,
        activeUntil: Long,
    ): Outcome {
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
            if (!waitForChatSignal(activeUntil, { retired.count == 0L }) {
                    readyPlacement = owner.current().admission?.placement
                    readyPlacement != null
                }) return false
            files.requireNoEarlyFinish()
            val replyUntil = chatExternalDeadline(activeUntil)
            val dispatch = PairedDispatch(owner, files, replyUntil, Thread.currentThread())
            projectionScheduled = true
            onMain(ui, replyUntil) {
                val projection = checkNotNull(LabChannelChat.create(owner::current, dispatch, worker, ui, owner::close) {})
                chat = projection
                projection.refresh()
                check(owner.current().admission?.placement == readyPlacement)
                val conversation = checkNotNull(projection.state.conversation)
                check(conversation.scope.epoch == epoch && conversation.requestId == request)
                projection.onEvent(LiveChannelChatEvent.Send(conversation.scope, request, AndroidCheck))
            }
            if (!waitForChatSignal(replyUntil, { retired.count == 0L }) {
                    files.requireNoEarlyFinish()
                    onMain(ui, replyUntil) { checkNotNull(chat).pollForReply() }
                }) return false
            files.publishReceived()
            val finishUntil = chatExternalDeadline(activeUntil)
            return waitForChatSignal(finishUntil, { retired.count == 0L }) {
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
        val stoppedOnMain = AtomicBoolean()
        fun fenceOwnerAndDispatch() {
            try { owner.close() } finally { worker.shutdownNow() }
        }
        try {
            if (Thread.currentThread().isInterrupted) throw InterruptedException()
            if (elapsedRealtime() < activeUntil) {
                owner.start()
                started = true
                finished = drive()
            }
        } catch (_: InterruptedException) {
            interrupted = true
        } catch (_: Exception) {
            // Return only a typed outcome from the private harness.
        } finally {
            files.cancel()
            if (interrupted) Thread.currentThread().interrupt()
            val cleanupStarted = elapsedRealtime()
            val cleanupUntil = minOf(deadline, cleanupStarted + CleanupReserve) - 500
            try {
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
                                try { chat?.close() } finally { chat = null }
                            }
                        },
                        fenceOwnerAndDispatch = ::fenceOwnerAndDispatch,
                        cancelled = !finished || interrupted || Thread.currentThread().isInterrupted,
                    )
                    interrupted = closeResult.interrupted || interrupted
                    usedFallback = closeResult.usedFallback
                } else {
                    fenceOwnerAndDispatch()
                }
                if (started) interrupted = awaitCleanup(retired, cleanupUntil) || interrupted
            } finally {
                if (interrupted) Thread.currentThread().interrupt()
            }
        }
        return when {
            started && (retired.count != 0L || end.get() == CloseResult.UNVERIFIED_RELEASE) -> Outcome.UNVERIFIED_RELEASE
            finished && stoppedOnMain.get() && !interrupted && !usedFallback &&
                end.get() == CloseResult.STOPPED &&
                elapsedRealtime() <= deadline -> Outcome.VERIFIED_AND_STOPPED
            else -> Outcome.FAILED
        }
    }
}

// Called on the send worker after both the main and worker queues.
internal class PairedDispatch(
    private val owner: ChannelTextPort,
    private val files: PairedChatFiles,
    private val until: Long,
    private val driver: Thread,
) : ChannelTextPort by owner {
    override fun sendChannel(text: String): Boolean {
        try {
            files.requireNoEarlyFinish()
        } catch (_: Exception) {
            return false
        }
        return !driver.isInterrupted && elapsedRealtime() < until && owner.sendChannel(text)
    }
}

internal data class PairedProjectionClose(val usedFallback: Boolean, val interrupted: Boolean)

internal fun closePairedProjection(
    postToMain: (Runnable) -> Boolean,
    mainUntil: Long,
    closeProjection: () -> Unit,
    fenceOwnerAndDispatch: () -> Unit,
    cancelled: Boolean = false,
): PairedProjectionClose {
    // Failure cannot leave a queued send eligible while waiting for main.
    if (cancelled) fenceOwnerAndDispatch()
    val completed = CountDownLatch(1)
    val posted = postToMain(Runnable {
        try { closeProjection() } finally {
            try { if (!cancelled) fenceOwnerAndDispatch() } finally { completed.countDown() }
        }
    })
    val interrupted = posted && awaitCleanup(completed, mainUntil)
    val usedFallback = !posted || completed.count != 0L
    // Fence on the driver worker now. A queued main close can still clear the projection later.
    if (usedFallback && !cancelled) fenceOwnerAndDispatch()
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

private fun <T> onMain(ui: Executor, until: Long, action: () -> T): T {
    val remaining = until - elapsedRealtime()
    check(remaining > 0) { "Paired wait expired" }
    val task = FutureTask<T> {
        check(elapsedRealtime() < until) { "Paired wait expired" }
        action()
    }
    ui.execute(task)
    return try { task.get(minOf(remaining, ChatExternalWait), MILLISECONDS) } finally { task.cancel(false) }
}

private fun awaitCleanup(retired: CountDownLatch, until: Long): Boolean {
    var interrupted = false
    while (retired.count != 0L && elapsedRealtime() < until) {
        try { retired.await((until - elapsedRealtime()).coerceAtLeast(0), MILLISECONDS) }
        catch (_: InterruptedException) { interrupted = true }
    }
    return interrupted
}
