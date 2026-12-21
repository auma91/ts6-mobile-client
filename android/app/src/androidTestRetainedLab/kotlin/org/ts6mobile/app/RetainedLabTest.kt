package org.ts6mobile.app

import android.os.Looper
import android.util.Log
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit.MILLISECONDS
import java.util.concurrent.TimeUnit.NANOSECONDS
import java.util.concurrent.TimeoutException
import uniffi.windows_compat.End
import uniffi.windows_compat.RetainedAttemptInterface

// Allow the SDK's 20-second admission window plus startup, UI delivery or retirement.
private const val LabAttemptTimeoutMillis = 30_000L

internal class RetainedLabAttempts(
    private val record: () -> ByteArray?,
    allocate: (Int) -> RetainedAdmission.Input?,
) {
    private val lock = Any()
    private var sealed = false
    private var current: LabAttemptPhases? = null
    private var demanded = false

    private val retained = RetainedAdmission(
        recordForAttempt = {
            val attempt = synchronized(lock) {
                current?.takeUnless { sealed || demanded }?.also { demanded = true }
            }
            attempt?.takeRecord(record)
        },
        newInput = { size ->
            val attempt = synchronized(lock) { checkNotNull(current) }
            attempt.newInput { allocate(size) }
        },
    )

    val adapter = Adapter()

    inner class Adapter {
        val port: NativeSessionPort = object : NativeSessionPort {
            override fun connectMuted(events: NativeSessionPort.Events): NativeSessionPort.Admission {
                val deliveryGate = events.rosterDeliveryGate
                return synchronized(lock) {
                    if (sealed) return@synchronized SealedAdmission
                    val attempt = checkNotNull(current)
                    check(attempt.admission == null && !demanded)
                    // The admission worker must acquire this lock before consuming the record.
                    retained.port.connectMuted(attempt.guard(events, deliveryGate)).also { attempt.admission = it }
                }
            }
        }

        // Direct access for synthetic record and allocation probes.
        fun openMuted() = retained.openMuted()
    }

    // Keep the demand's phase object current until its handle has retired.
    fun next(): LabAttemptPhases = synchronized(lock) {
        check(!sealed && current?.stopped != false)
        demanded = false
        LabAttemptPhases().also { current = it }
    }

    private fun seal() = synchronized(lock) {
        val admission = if (sealed) null else current?.admission
        val consumer = current?.seal()
        sealed = true
        Triple(current.takeIf { demanded }, admission, consumer)
    }

    private fun notifyFailure(consumer: NativeSessionPort.Events?) {
        if (consumer == null) return
        val dispatch = runCatching {
            Thread({
                if (runCatching(consumer::failed).isFailure) {
                    Log.e("RetainedLabTest", "Retained failure notification failed")
                }
            }, "retained-lab-failed").apply { isDaemon = true }.start()
        }
        if (dispatch.isFailure) {
            Log.e("RetainedLabTest", "Dispatching retained failure notification failed")
        }
    }

    fun retire(cleanup: RetainedLabCleanup, timeoutMillis: Long = LabAttemptTimeoutMillis, stopActivity: () -> Unit) {
        check(Looper.myLooper() !== Looper.getMainLooper())
        val deadline = System.nanoTime() + MILLISECONDS.toNanos(timeoutMillis)
        val (attempt, admission, consumer) = seal()
        val stopNeeded = attempt != null && !attempt.retired.isDone
        notifyFailure(consumer)
        AutoCloseable {
            if (attempt == null) return@AutoCloseable
            var timedOut = false
            retainedPhase({
                val phase = attempt.retirementFailure()
                if (timedOut) "$phase (retirement timed out)" else phase
            }) {
                val outcome = cleanup.awaitUntil(attempt.retired, deadline)
                timedOut = outcome == null
                check(outcome == LabRetirement.VERIFIED)
            }
        }.use {
            AutoCloseable {
                if (stopNeeded) stopActivityUntil(cleanup, deadline, stopActivity)
            }.use { cancelAdmission(admission) }
        }
    }

    private fun stopActivityUntil(cleanup: RetainedLabCleanup, deadline: Long, stopActivity: () -> Unit) {
        val stopped = CompletableFuture<Pair<Result<Unit>, Boolean>>()
        retainedPhase("Stop retained Activity") {
            Thread({
                val result = runCatching(stopActivity)
                stopped.complete(result to Thread.currentThread().isInterrupted)
            }, "retained-lab-stop").apply { isDaemon = true }.start()
        }
        val (result, interrupted) = cleanup.awaitUntil(stopped, deadline)
            ?: throw AssertionError("Stop retained Activity (retirement timed out)")
        if (interrupted) Thread.currentThread().interrupt()
        retainedPhase("Stop retained Activity") { result.getOrThrow() }
    }

    private fun cancelAdmission(admission: NativeSessionPort.Admission?) {
        if (admission == null) return
        retainedPhase("Cancel retained admission") {
            // Detach the event sink and reuse the serialized owner's Stop and End path.
            Thread(admission::cancel, "retained-lab-cancel").apply { isDaemon = true }.start()
        }
    }

    fun closeInputs(close: () -> Unit) {
        val (attempt, admission, consumer) = seal()
        notifyFailure(consumer)
        AutoCloseable { removeInputs(attempt?.retired, close) }.use { cancelAdmission(admission) }
    }

    private fun removeInputs(retired: CompletableFuture<LabRetirement>?, close: () -> Unit) {
        val outcome = retired?.getNow(null)
        if (retired == null || outcome?.canCloseInputs == true) {
            retainedPhase("Remove retained lab input", close)
        } else if (outcome == null) {
            // After a timeout, the existing admission worker can finish cleanup on late disposal.
            retired.thenAccept {
                if (it.canCloseInputs && runCatching(close).isFailure) {
                    Log.e("RetainedLabTest", "Deferred retained input cleanup failed")
                }
            }
        }
    }

    private object SealedAdmission : NativeSessionPort.Admission {
        override fun cancel() = Unit
        override fun close(onClosed: (NativeSessionPort.CloseResult) -> Unit) =
            onClosed(NativeSessionPort.CloseResult.STOPPED)
    }
}

// Disposal after a returned End permits file cleanup even when the SDK release is unverified.
internal enum class LabRetirement(val canCloseInputs: Boolean) {
    VERIFIED(true),
    DISPOSED(true),
    UNVERIFIED(false),
}

internal class RetainedLabCleanup {
    private var interrupted = false

    fun <T> step(block: () -> T): T {
        captureInterrupt()
        return try {
            block()
        } finally {
            captureInterrupt()
        }
    }

    fun <T> awaitUntil(completion: CompletableFuture<T>, deadline: Long): T? {
        check(Looper.myLooper() !== Looper.getMainLooper())
        captureInterrupt()
        try {
            while (true) {
                val remaining = deadline - System.nanoTime()
                if (remaining <= 0L) return completion.getNow(null)
                try {
                    return completion.get(remaining, NANOSECONDS)
                } catch (_: TimeoutException) {
                    return null
                } catch (_: InterruptedException) {
                    interrupted = true
                }
            }
        } finally {
            captureInterrupt()
        }
    }

    fun restoreInterrupt() {
        if (interrupted) Thread.currentThread().interrupt()
    }

    private fun captureInterrupt() {
        if (Thread.interrupted()) interrupted = true
    }
}

internal class LabAttemptPhases {
    private enum class OpenState { AVAILABLE, CLAIMED, SEALED }

    private val openState = java.util.concurrent.atomic.AtomicReference(OpenState.AVAILABLE)
    private val mayOpen: Boolean get() = openState.get() == OpenState.AVAILABLE
    private val sealed: Boolean get() = openState.get() == OpenState.SEALED
    private val opening = LabPhase("Open retained attempt")
    private val firstUpdate = LabPhase("Receive first retained update")
    private val stop = LabPhase("Request retained Stop")
    private val end = LabPhase("Verify retained End and disposal")
    // Set under the adapter lock before the worker can claim a record.
    var admission: NativeSessionPort.Admission? = null
    private var consumer: NativeSessionPort.Events? = null
    private var deliveryGate: RosterDeliveryGate? = null
    val retired = CompletableFuture<LabRetirement>()
    val stopped: Boolean get() = retired.isDone && end.complete

    fun rosterFailure(): String = when {
        !opening.complete -> opening.failure()
        !firstUpdate.complete -> firstUpdate.failure()
        else -> "Verify muted roster screen"
    }

    fun stopFailure(): String = when {
        !stop.complete -> stop.failure()
        !end.complete -> end.failure()
        else -> "Verify stopped screen"
    }

    fun retirementFailure(): String = if (opening.complete) end.failure() else opening.failure()

    fun seal(): NativeSessionPort.Events? {
        deliveryGate?.invalidate()
        openState.set(OpenState.SEALED)
        return consumer.also { consumer = null }
    }

    private fun cancelIfSealed(): Boolean {
        if (!sealed) return false
        admission?.cancel()
        return true
    }

    fun guard(events: NativeSessionPort.Events, deliveryGate: RosterDeliveryGate?): NativeSessionPort.Events {
        consumer = events
        this.deliveryGate = deliveryGate
        return object : NativeSessionPort.Events {
            override fun connected(owner: NativeSessionPort.Owner, snapshot: org.ts6mobile.feature.LiveSessionState) {
                if (!sealed) events.connected(owner, snapshot)
            }

            override fun snapshot(snapshot: org.ts6mobile.feature.LiveSessionState) {
                if (!sealed) events.snapshot(snapshot)
            }

            override fun failed() {
                if (!sealed) events.failed()
            }
        }
    }

    fun takeRecord(read: () -> ByteArray?): ByteArray? = try {
        val record = if (mayOpen) opening.call(read) else null
        if (record == null || !mayOpen) {
            record?.fill(0)
            retired.complete(LabRetirement.VERIFIED)
            null
        } else {
            record
        }
    } catch (failure: Throwable) {
        retired.complete(LabRetirement.VERIFIED)
        throw failure
    }

    fun newInput(allocate: () -> RetainedAdmission.Input?): RetainedAdmission.Input? {
        val input = try {
            if (mayOpen) opening.call(allocate) else null
        } catch (failure: Throwable) {
            // Allocation happens before any native open can acquire an owner.
            retired.complete(LabRetirement.VERIFIED)
            throw failure
        }
        if (input == null) {
            retired.complete(LabRetirement.VERIFIED)
            return null
        }
        return object : RetainedAdmission.Input {
            private var opened = false
            private var uncertainOpen = false
            private var inputDisposed = false

            override fun appendByte(index: Int, value: Byte) = mayOpen &&
                opening.call { input.appendByte(index, value) }

            override fun openRetained(): RetainedAdmission.Handle? {
                val handle = opening.call {
                    // Claim the open before entering the binding without holding a lock across it.
                    if (!openState.compareAndSet(OpenState.AVAILABLE, OpenState.CLAIMED)) return@call null
                    uncertainOpen = true
                    input.openRetained()
                }
                if (handle == null) {
                    uncertainOpen = false
                    return null
                }
                val attempt = handle.attempt
                var outcome: End? = null
                val observed = object : RetainedAttemptInterface {
                    override fun awaitNext() = firstUpdate.call {
                        if (cancelIfSealed()) return@call null
                        val update = attempt.awaitNext()
                        if (cancelIfSealed()) return@call null
                        if (update != null) firstUpdate.complete = true
                        update
                    }

                    override fun requestStop() = stop.call {
                        attempt.requestStop()
                        stop.complete = true
                    }

                    override fun awaitEnd(): End = end.call {
                        attempt.awaitEnd().also { outcome = it }
                    }
                }
                opened = true
                // Cancel a late handoff while the serialized admission still has no attached owner.
                cancelIfSealed()
                return RetainedAdmission.Handle(observed) {
                    var disposed = false
                    try {
                        end.call(handle.destroy)
                        disposed = true
                    } finally {
                        end.complete = inputDisposed && disposed && outcome == End.STOPPED
                        val result = when {
                            !inputDisposed || !disposed || outcome == null -> LabRetirement.UNVERIFIED
                            outcome == End.UNVERIFIED_RELEASE -> LabRetirement.DISPOSED
                            else -> LabRetirement.VERIFIED
                        }
                        retired.complete(result)
                    }
                }
            }

            override fun destroy() {
                try {
                    opening.call(input::destroy)
                    inputDisposed = true
                    opening.complete = opened
                } finally {
                    if (!opened) {
                        retired.complete(
                            if (inputDisposed && !uncertainOpen) LabRetirement.VERIFIED else LabRetirement.UNVERIFIED,
                        )
                    }
                }
            }
        }
    }
}

private class LabPhase(private val label: String) {
    @Volatile
    var complete = false
    @Volatile
    private var linkageClass: String? = null

    fun failure(): String = linkageClass?.let { "$label ($it)" } ?: label

    fun <T> call(block: () -> T): T = try {
        block()
    } catch (failure: LinkageError) {
        linkageClass = failure.javaClass.simpleName
        throw IllegalStateException()
    } catch (_: Throwable) {
        throw IllegalStateException()
    }
}
