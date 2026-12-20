package org.ts6mobile.app

import android.app.Application
import android.os.Bundle
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import uniffi.windows_compat.End
import uniffi.windows_compat.RetainedAttemptInterface
import uniffi.windows_compat.newLocalInput

// Allow the SDK's 20-second admission window plus startup and UI delivery.
private const val LabRosterTimeoutMillis = 30_000L

class RetainedLabTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test
    fun mutedReconnect() {
        val nonce = assumeRetainedLabRunSelected(InstrumentationRegistry.getArguments())
        val files = retainedPhase("Prepare retained lab input") {
            val target = ApplicationProvider.getApplicationContext<Application>()
            checkNotNull(RetainedLabFiles.claim(target.noBackupFilesDir.toPath(), nonce))
        }
        AutoCloseable { retainedPhase("Remove retained lab input", files::close) }.use {
            retainedPhase("Prepare retained lab input") { check(!Thread.currentThread().isInterrupted) }
            val phases = AtomicReference(LabAttemptPhases())
            val adapter = RetainedAdmission(
                recordForAttempt = { phases.get().opening.call(files::takeRecord) },
                newInput = { size -> phases.get().newInput(size) },
            )
            driveMutedJourney(
                compose,
                install = { RetainedSessionStartup.install(it, adapter) },
                beforeConnect = { phases.set(LabAttemptPhases()) },
                rosterTimeoutMillis = LabRosterTimeoutMillis,
                rosterFailurePhase = { phases.get().rosterFailure() },
                stopFailurePhase = { phases.get().stopFailure() },
            )
        }
    }
}

internal fun assumeRetainedLabRunSelected(arguments: Bundle): String {
    assumeTrue(
        "Retained lab requires explicit method selection",
        arguments.getString("class") == "org.ts6mobile.app.RetainedLabTest#mutedReconnect",
    )
    val nonce = arguments.getString("ts6RetainedRun")
    assumeTrue("Retained lab requires a valid run nonce", isRetainedLabRunNonce(nonce))
    return checkNotNull(nonce)
}

private class LabAttemptPhases {
    val opening = LabPhase("Open retained attempt")
    private val firstUpdate = LabPhase("Receive first retained update")
    private val stop = LabPhase("Request retained Stop")
    private val end = LabPhase("Verify retained End and disposal")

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

    fun newInput(size: Int): RetainedAdmission.Input? {
        val input = opening.call { newLocalInput(size) } ?: return null
        return object : RetainedAdmission.Input {
            private var opened = false

            override fun appendByte(index: Int, value: Byte) = opening.call { input.appendByte(index, value) }

            override fun openRetained(): RetainedAdmission.Handle? {
                val attempt = opening.call { input.openRetained() } ?: return null
                var endedStopped = false
                val observed = object : RetainedAttemptInterface {
                    override fun awaitNext() = firstUpdate.call {
                        attempt.awaitNext().also { if (it != null) firstUpdate.complete = true }
                    }

                    override fun requestStop() = stop.call {
                        attempt.requestStop()
                        stop.complete = true
                    }

                    override fun awaitEnd(): End = end.call {
                        attempt.awaitEnd().also { endedStopped = it == End.STOPPED }
                    }
                }
                opened = true
                return RetainedAdmission.Handle(observed) {
                    end.call {
                        attempt.destroy()
                        end.complete = endedStopped
                    }
                }
            }

            override fun destroy() = opening.call {
                input.destroy()
                opening.complete = opened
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
