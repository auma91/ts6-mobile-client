package org.ts6mobile.app

import java.util.concurrent.CompletableFuture
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.app.PairedChatTestData.Epoch
import org.ts6mobile.app.PairedChatTestData.ProofBytes
import org.ts6mobile.app.PairedChatTestData.Request
import org.ts6mobile.app.PairedChatTestData.awaitSignal
import org.ts6mobile.app.PairedChatTestData.isWiped
import org.ts6mobile.app.PairedChatTestData.snapshot
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.ChatReady
import uniffi.windows_compat.End

class PairedChatLifetimeTest {
    @Test
    fun stopDuringOpenIsForwardedToALateHandleBeforeRun() {
        val opening = PairedChatGate()
        val native = PairedChatFakeAttempt()
        val retired = CompletableFuture<CloseResult>()
        val ran = AtomicInteger()
        val threads = mutableListOf<Thread>()
        val lifetime = PairedChatLifetime(
            Any(), { byteArrayOf(1) },
            open = { _, attach ->
                opening.hold()
                attach(native, native::dispose)
                assertEquals(1, native.stops.get())
            },
            onRetired = { retired.complete(it) },
            newThread = { task, name -> Thread(task, name).also { threads.add(it) } },
        )
        lifetime.start({ ran.incrementAndGet(); true }, {})
        try {
            opening.entered.awaitSignal()
            lifetime.close {}
            threads.first().join(SECONDS.toMillis(5))
            assertFalse(threads.first().isAlive)
        } finally {
            opening.release.countDown()
        }
        assertEquals(CloseResult.STOPPED, retired.get(5, SECONDS))
        assertEquals(0, ran.get())
        assertEquals(1, native.stops.get())
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun throwingProjectionCallbacksCannotSkipStopOrDisposal() {
        val native = PairedChatFakeAttempt()
        val retired = CompletableFuture<CloseResult>()
        val lifetime = PairedChatLifetime(
            Any(), { byteArrayOf(1) }, { _, attach -> attach(native, native::dispose) },
            { retired.complete(it) },
        )
        lifetime.start({ true }, { error("withdrawal failed") })
        native.waitingForEnd.awaitSignal()
        lifetime.close { error("projection failed") }
        assertEquals(CloseResult.UNVERIFIED_RELEASE, retired.get(5, SECONDS))
        assertEquals(1, native.stops.get())
        assertEquals(1, native.endReads.get())
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun joinedHandleDoesNotAcceptSendsDuringProjectionWithdrawal() {
        val ended = PairedChatGate()
        val native = PairedChatFakeAttempt(end = { End.FAILED })
        val retired = CompletableFuture<CloseResult>()
        val lifetime = PairedChatLifetime(
            Any(), { byteArrayOf(1) }, { _, attach -> attach(native, native::dispose) },
            { retired.complete(it) },
        )
        lifetime.start({ true }, { ended.hold() })
        try {
            ended.entered.awaitSignal()
            val sent = CompletableFuture.supplyAsync { lifetime.send({ true }, { true }) }
            assertFalse(sent.get(2, SECONDS))
            assertEquals(0, native.disposals.get())
        } finally {
            ended.release.countDown()
        }
        assertEquals(CloseResult.FAILED, retired.get(5, SECONDS))
        assertFalse(lifetime.send({ true }, { true }))
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun failedWorkerStartupRetiresOnceWithoutOpeningNativeAttempt() {
        for (failedLaunch in 1..2) {
            val threads = mutableListOf<Thread>()
            val retirements = CopyOnWriteArrayList<CloseResult>()
            val recordReads = AtomicInteger()
            val lifetime = PairedChatLifetime(
                Any(),
                recordForAttempt = { recordReads.incrementAndGet(); byteArrayOf(1) },
                open = { _, _ -> error("unexpected native open") },
                onRetired = { retirements.add(it) },
                newThread = { task, name ->
                    val launch = threads.size + 1
                    object : Thread(task, name) {
                        override fun start() {
                            if (launch == 1 && failedLaunch == 1) throw SecurityException()
                            super.start()
                            if (launch == failedLaunch) throw OutOfMemoryError()
                        }
                    }.also { thread ->
                        thread.isDaemon = true
                        threads.add(thread)
                    }
                },
            )
            lifetime.start({ error("unexpected owner run") }, {})
            for (thread in threads) {
                thread.join(SECONDS.toMillis(5))
                assertFalse(thread.isAlive)
            }
            assertEquals(listOf(CloseResult.FAILED), retirements.toList())
            lifetime.close {}
            lifetime.start({ error("unexpected owner run") }, {})
            assertEquals(failedLaunch, threads.size)
            assertEquals(listOf(CloseResult.FAILED), retirements.toList())
            assertEquals(0, recordReads.get())
        }
    }

    @Test
    fun stopDuringProofExchangeWipesReturnedPeerProofWithoutBindingOrPublishing() {
        val exchange = PairedChatGate()
        val native = PairedChatFakeAttempt()
        Fixture(native, exchange = { _, peer, cancelled ->
            exchange.hold()
            assertTrue(cancelled())
            peer
        }).use { fixture ->
            try {
                exchange.entered.awaitSignal()
                fixture.lifetime.close {}
                native.stopped.awaitSignal()
                assertFalse(fixture.ready.isDone)
                exchange.release.countDown()
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertNull(fixture.ready.get(5, SECONDS))
                assertTrue(fixture.peerProof.isWiped())
                assertTrue(native.proof.isWiped())
                assertEquals(0, native.binds.get())
            } finally {
                exchange.release.countDown()
            }
        }
    }

    @Test
    fun proofBindingFailureWipesBothArraysAndRetiresWithoutReportingReady() {
        val native = PairedChatFakeAttempt(bind = { throw UnsatisfiedLinkError() })
        Fixture(native).use { fixture ->
            assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
            assertTrue(fixture.record.isWiped())
            assertTrue(fixture.peerProof.isWiped())
            assertTrue(native.proof.isWiped())
            assertFalse(fixture.ready.isDone)
            assertEquals(1, native.binds.get())
            assertEquals(0, native.readyReads.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun uncertainEndRetriesFailedStopBeforeDisposingAndReportsUnverifiedRelease() {
        val native = PairedChatFakeAttempt(
            end = { stopped.awaitSignal(); End.UNVERIFIED_RELEASE },
            stop = { if (stops.get() == 1) throw UnsatisfiedLinkError() },
            destroy = { assertEquals(2, stops.get()) },
        )
        Fixture(native).use { fixture ->
            checkNotNull(fixture.ready.get(5, SECONDS))
            fixture.lifetime.close {}
            assertEquals(CloseResult.UNVERIFIED_RELEASE, fixture.retired.get(5, SECONDS))
            assertEquals(2, native.stops.get())
            assertEquals(1, native.endReads.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun failureAfterOpenStillWipesRecordAndDisposesAttachedAttempt() {
        val native = PairedChatFakeAttempt()
        Fixture(native, open = { _, attach ->
            attach(native, native::dispose)
            throw UnsatisfiedLinkError()
        }).use { fixture ->
            assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
            assertTrue(fixture.record.isWiped())
            assertEquals(0, native.proofReads.get())
            assertEquals(1, native.stops.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun rejectsAndWipesWrongLengthNativeProofBeforeExchange() {
        for (size in listOf(ProofBytes - 1, ProofBytes + 1)) {
            val native = PairedChatFakeAttempt(proof = ByteArray(size) { 3 })
            val exchanges = AtomicInteger()
            Fixture(native, exchange = { _, peer, _ ->
                exchanges.incrementAndGet()
                peer
            }).use { fixture ->
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertTrue(native.proof.isWiped())
                assertEquals(0, exchanges.get())
                assertEquals(0, native.binds.get())
                assertEquals(0, native.readyReads.get())
                assertNull(fixture.ready.get(5, SECONDS))
            }
        }
    }

    @Test
    fun rejectsWrongLengthPeerProofBeforeBindingAndWipesBothArrays() {
        for (size in listOf(ProofBytes - 1, ProofBytes + 1)) {
            val native = PairedChatFakeAttempt()
            val peerProof = ByteArray(size) { 5 }
            Fixture(native, exchange = { _, _, _ -> peerProof }).use { fixture ->
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertTrue(native.proof.isWiped())
                assertTrue(peerProof.isWiped())
                assertEquals(0, native.binds.get())
                assertEquals(0, native.readyReads.get())
                assertNull(fixture.ready.get(5, SECONDS))
            }
        }
    }

    @Test
    fun rejectsUnmutedOrMismatchedPeerBeforeReportingReady() {
        val views = listOf(
            ChatReady(snapshot = snapshot().copy(muted = false), peer = 9),
            ChatReady(snapshot = snapshot(), peer = 7),
            ChatReady(snapshot = snapshot(), peer = 11),
        )
        for (view in views) {
            val native = PairedChatFakeAttempt(ready = { view })
            Fixture(native).use { fixture ->
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertNull(fixture.ready.get(5, SECONDS))
                assertEquals(0, native.sends.get())
            }
        }
    }

    private class Fixture(
        native: PairedChatFakeAttempt,
        exchange: (ByteArray, ByteArray, () -> Boolean) -> ByteArray? = { _, peer, _ -> peer },
        open: (ByteArray, (AttemptInterface, () -> Unit) -> Unit) -> Unit = { _, attach ->
            attach(native, native::dispose)
        },
    ) : AutoCloseable {
        val record = byteArrayOf(1, 2)
        val peerProof = ByteArray(ProofBytes) { 5 }
        val ready = CompletableFuture<LabChannelChat.Current?>()
        val retired = CompletableFuture<CloseResult>()
        val lifetime = PairedChatLifetime(Any(), { record }, open, { retired.complete(it) })

        init {
            lifetime.start(
                run = { attempt ->
                    val current = preparePairedChat(attempt, Epoch, Request, { local, cancelled ->
                        check(local === native.proof)
                        exchange(local, peerProof, cancelled)
                    }, lifetime::isCancelled)
                    ready.complete(current)
                    if (current == null) false else {
                        attempt.awaitVerifiedChat()
                        true
                    }
                },
                onEnded = {},
            )
        }

        override fun close() {
            lifetime.close {}
            retired.get(5, SECONDS)
        }
    }
}
