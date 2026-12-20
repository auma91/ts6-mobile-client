package org.ts6mobile.app

import android.app.Application
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.atomic.AtomicReference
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
        val files = retainedPhase("Prepare retained lab input") {
            val target = ApplicationProvider.getApplicationContext<Application>()
            RetainedLabFiles(target.noBackupFilesDir.toPath())
        }
        AutoCloseable { retainedPhase("Remove retained lab input", files::close) }.use {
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
