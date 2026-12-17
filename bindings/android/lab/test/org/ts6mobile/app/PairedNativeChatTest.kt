package org.ts6mobile.app

import java.util.concurrent.CompletableFuture
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatRequestId
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.ChatReady
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.NamedRoom
import uniffi.windows_compat.VisibleMember

class PairedNativeChatTest {
    @Test
    fun failedWorkerStartupRetiresOnceWithoutOpeningNativeAttempt() {
        for (failedLaunch in 1..2) {
            val threads = mutableListOf<Thread>()
            val retirements = CopyOnWriteArrayList<CloseResult>()
            val recordReads = AtomicInteger()
            val owner = PairedNativeChat.forTest(
                Epoch, Request, { recordReads.incrementAndGet(); byteArrayOf(1) },
                { _, _ -> error("unexpected exchange") },
                { error("unexpected ready") },
                { retirements.add(it) },
                open = { _, _ -> error("unexpected native open") },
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
            owner.start()
            for (thread in threads) {
                thread.join(SECONDS.toMillis(5))
                assertFalse(thread.isAlive)
            }
            assertEquals(listOf(CloseResult.FAILED), retirements.toList())
            owner.close()
            owner.start()
            assertEquals(failedLaunch, threads.size)
            assertEquals(listOf(CloseResult.FAILED), retirements.toList())
            assertEquals(0, recordReads.get())
            assertNull(owner.current().admission)
        }
    }

    @Test
    fun waitsForBothReadyThenSendsAndTakesExactTextOnce() {
        val barrier = Gate()
        val reply = Gate()
        val native = FakeAttempt(receive = { reply.hold(); Reply })
        Fixture(native, awaitBothReady = { barrier.hold(); true }).use { fixture ->
            try {
                barrier.entered.awaitSignal()
                assertTrue(fixture.record.isWiped())
                assertTrue(fixture.peerProof.isWiped())
                assertTrue(native.proof.isWiped())
                assertNull(fixture.owner.current().admission)
                assertFalse(fixture.owner.sendChannel(Challenge))
                assertEquals(0, native.sends.get())
                barrier.release.countDown()

                val current = fixture.admitted()
                assertTrue(current.session.muted)
                assertTrue(current.isolatedPairEnabled)
                val admission = checkNotNull(current.admission)
                assertEquals(4L, admission.placement.scope.channel.value)
                assertEquals(Epoch, admission.placement.scope.epoch)
                assertEquals(7L, admission.placement.local.value)
                assertEquals(9L, admission.placement.verifiedRemote.value)
                assertEquals(Request, admission.requestId)

                assertFalse(fixture.owner.sendChannel(Challenge.lowercase()))
                assertTrue(fixture.owner.sendChannel(Challenge))
                assertNull(fixture.owner.current().admission?.requestId)
                assertFalse(fixture.owner.sendChannel(Challenge))
                reply.entered.awaitSignal()
                assertNull(fixture.owner.takeChannel())
                reply.release.countDown()
                native.waitingForEnd.awaitSignal()
                assertEquals(Reply, fixture.owner.takeChannel())
                assertNull(fixture.owner.takeChannel())
                fixture.owner.start()
                assertEquals(1, native.proofReads.get())
                assertEquals(1, native.binds.get())
                assertEquals(1, native.readyReads.get())
                assertEquals(1, native.sends.get())
                assertEquals(1, native.replyReads.get())
            } finally {
                barrier.release.countDown()
                reply.release.countDown()
            }
        }
        assertEquals(1, native.stops.get())
        assertEquals(1, native.endReads.get())
        assertEquals(1, native.disposals.get())
    }

    @Test
    fun absentWrongOrThrowingReplyIsUncertainAndCanOnlyBeTakenOnce() {
        val replies = listOf<FakeAttempt.() -> String?>(
            { null }, { Challenge }, { throw UnsatisfiedLinkError() },
        )
        for (readReply in replies) {
            val native = FakeAttempt(receive = {
                replyAfterSend()
                readReply(this)
            })
            Fixture(native).use { fixture ->
                fixture.admitted()
                assertTrue(fixture.owner.sendChannel(Challenge))
                native.waitingForEnd.awaitSignal()
                assertThrows(IllegalStateException::class.java) { fixture.owner.takeChannel() }
                assertNull(fixture.owner.takeChannel())
                assertFalse(fixture.owner.sendChannel(Challenge))
                assertEquals(1, native.replyReads.get())
            }
        }
    }

    @Test
    fun refusalAndUncertainSendBothConsumeTheGrantWithoutExposingAReply() {
        for (throws in listOf(false, true)) {
            val native = FakeAttempt(send = {
                if (throws) throw UnsatisfiedLinkError()
                false
            })
            Fixture(native).use { fixture ->
                fixture.admitted()
                if (throws) {
                    assertThrows(IllegalStateException::class.java) { fixture.owner.sendChannel(Challenge) }
                } else {
                    assertFalse(fixture.owner.sendChannel(Challenge))
                }
                native.waitingForEnd.awaitSignal()
                assertNull(fixture.owner.current().admission)
                assertFalse(fixture.owner.sendChannel(Challenge))
                assertNull(fixture.owner.takeChannel())
                assertEquals(1, native.sends.get())
                assertEquals(1, native.replyReads.get())
            }
        }
    }

    @Test
    fun nativeOutcomeBeforeSendWithdrawsAdmissionAndRetiresWithoutUserStop() {
        for (outcome in listOf(null, Reply)) {
            val receiving = Gate()
            val ending = Gate()
            val native = FakeAttempt(
                receive = { receiving.hold(); outcome },
                end = { ending.hold(); End.FAILED },
            )
            Fixture(native).use { fixture ->
                try {
                    receiving.entered.awaitSignal()
                    assertEquals(Request, fixture.owner.current().admission?.requestId)

                    receiving.release.countDown()
                    ending.entered.awaitSignal()
                    assertNull(fixture.owner.current().admission)
                    assertNull(fixture.owner.takeChannel())
                    assertEquals(0, native.sends.get())
                    assertEquals(if (outcome == null) 0 else 1, native.stops.get())
                    assertEquals(0, native.disposals.get())

                    ending.release.countDown()
                    assertEquals(CloseResult.FAILED, fixture.retired.get(5, SECONDS))
                    assertEquals(1, native.replyReads.get())
                    assertEquals(1, native.endReads.get())
                    assertEquals(1, native.disposals.get())
                } finally {
                    receiving.release.countDown()
                    ending.release.countDown()
                }
            }
        }
    }

    @Test
    fun stopDuringProofExchangeWipesReturnedPeerProofWithoutBindingOrPublishing() {
        val exchange = Gate()
        val native = FakeAttempt()
        Fixture(native, exchange = { _, peer, cancelled ->
            exchange.hold()
            assertTrue(cancelled())
            peer
        }).use { fixture ->
            try {
                exchange.entered.awaitSignal()
                fixture.owner.close()
                native.stopped.awaitSignal()
                assertNull(fixture.owner.current().admission)
                exchange.release.countDown()
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertTrue(fixture.peerProof.isWiped())
                assertTrue(native.proof.isWiped())
                assertEquals(0, native.binds.get())
            } finally {
                exchange.release.countDown()
            }
        }
    }

    @Test
    fun lateBarrierApprovalAfterStopCannotPublishAdmission() {
        val barrier = Gate()
        val native = FakeAttempt()
        Fixture(native, awaitBothReady = { cancelled ->
            barrier.hold()
            assertTrue(cancelled())
            true
        }).use { fixture ->
            try {
                barrier.entered.awaitSignal()
                fixture.owner.close()
                native.stopped.awaitSignal()
                barrier.release.countDown()
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertNull(fixture.owner.current().admission)
                assertFalse(fixture.owner.sendChannel(Challenge))
                assertEquals(0, native.sends.get())
            } finally {
                barrier.release.countDown()
            }
        }
    }

    @Test
    fun rejectsAndWipesWrongLengthNativeProofBeforeExchange() {
        for (size in listOf(ProofBytes - 1, ProofBytes + 1)) {
            val native = FakeAttempt(proof = ByteArray(size) { 3 })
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
                assertNull(fixture.owner.current().admission)
            }
        }
    }

    @Test
    fun rejectsWrongLengthPeerProofBeforeBindingAndWipesBothArrays() {
        for (size in listOf(ProofBytes - 1, ProofBytes + 1)) {
            val native = FakeAttempt()
            val peerProof = ByteArray(size) { 5 }
            Fixture(native, exchange = { _, _, _ -> peerProof }).use { fixture ->
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertTrue(native.proof.isWiped())
                assertTrue(peerProof.isWiped())
                assertEquals(0, native.binds.get())
                assertEquals(0, native.readyReads.get())
                assertNull(fixture.owner.current().admission)
            }
        }
    }

    @Test
    fun proofBindingFailureWipesBothArraysAndRetiresWithoutReportingReady() {
        val native = FakeAttempt(bind = { throw UnsatisfiedLinkError() })
        Fixture(native, awaitBothReady = { error("unexpected ready") }).use { fixture ->
            assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
            assertTrue(fixture.record.isWiped())
            assertTrue(fixture.peerProof.isWiped())
            assertTrue(native.proof.isWiped())
            assertNull(fixture.owner.current().admission)
            assertEquals(1, native.binds.get())
            assertEquals(0, native.readyReads.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun rejectsUnmutedOrMismatchedPeerBeforeReportingReady() {
        val callbacks = AtomicInteger()
        val views = listOf(
            ChatReady(snapshot = snapshot().copy(muted = false), peer = 9),
            ChatReady(snapshot = snapshot(), peer = 7),
            ChatReady(snapshot = snapshot(), peer = 11),
        )
        for (view in views) {
            val native = FakeAttempt(ready = { view })
            Fixture(native, awaitBothReady = { callbacks.incrementAndGet(); true }).use { fixture ->
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertNull(fixture.owner.current().admission)
                assertEquals(0, native.sends.get())
            }
        }
        assertEquals(0, callbacks.get())
    }

    @Test
    fun stopDuringNativeProofReadyReplyOrEndWaitRetiresExactlyOnce() {
        for (wait in listOf("proof", "ready", "reply", "end")) {
            val entered = CountDownLatch(1)
            val native = FakeAttempt(
                readProof = { if (wait == "proof") holdUntilStop(entered); proof },
                ready = { if (wait == "ready") holdUntilStop(entered); chatReady() },
                receive = {
                    if (wait == "reply") holdUntilStop(entered)
                    replyAfterSend()
                },
                end = { if (wait == "end") holdUntilStop(entered); End.STOPPED },
            )
            Fixture(native).use { fixture ->
                if (wait == "reply" || wait == "end") {
                    fixture.admitted()
                    assertTrue(fixture.owner.sendChannel(Challenge))
                }
                entered.awaitSignal()
                fixture.owner.close()
                fixture.owner.close()
                assertNull(fixture.owner.current().admission)
                assertNull(fixture.owner.takeChannel())
                assertFalse(fixture.owner.sendChannel(Challenge))
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
                assertEquals(1, native.stops.get())
                assertEquals(1, native.endReads.get())
                assertEquals(1, native.disposals.get())
                assertTrue(native.proof.isWiped())
            }
        }
    }

    @Test
    fun stopCanWakeAnInFlightSendAndCannotRaceDisposal() {
        val sending = CountDownLatch(1)
        val sendFinishing = Gate()
        val stop = Gate()
        val disposing = Gate()
        val native = FakeAttempt(
            send = {
                holdUntilStop(sending)
                sendFinishing.hold()
                true
            },
            stop = { stop.hold() },
            destroy = { disposing.hold() },
        )
        Fixture(native).use { fixture ->
            val sent = CompletableFuture<Boolean>()
            try {
                fixture.admitted()
                Thread { sent.complete(fixture.owner.sendChannel(Challenge)) }.start()
                sending.awaitSignal()
                fixture.owner.close()
                stop.entered.awaitSignal()
                sendFinishing.entered.awaitSignal()
                assertEquals(0, native.endReads.get())
                assertEquals(0, native.disposals.get())
                sendFinishing.release.countDown()
                assertTrue(sent.get(5, SECONDS))
                native.waitingForEnd.awaitSignal()
                assertEquals(0, native.disposals.get())
                stop.release.countDown()
                disposing.entered.awaitSignal()
                fixture.owner.close()
                assertEquals(1, native.stops.get())
                assertEquals(1, native.replyReads.get())
                assertNull(fixture.owner.takeChannel())
                assertFalse(fixture.retired.isDone)
                disposing.release.countDown()
                assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
            } finally {
                sendFinishing.release.countDown()
                stop.release.countDown()
                disposing.release.countDown()
            }
        }
    }

    @Test
    fun lateFailureWithdrawsAdmissionAndInvalidatesAnUnreadReply() {
        val ended = CountDownLatch(1)
        val native = FakeAttempt(end = { ended.awaitSignal(); End.FAILED })
        Fixture(native).use { fixture ->
            try {
                fixture.admitted()
                assertTrue(fixture.owner.sendChannel(Challenge))
                native.waitingForEnd.awaitSignal()
            } finally {
                ended.countDown()
            }
            assertEquals(CloseResult.FAILED, fixture.retired.get(5, SECONDS))
            assertNull(fixture.owner.current().admission)
            assertThrows(IllegalStateException::class.java) { fixture.owner.takeChannel() }
            assertNull(fixture.owner.takeChannel())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun uncertainEndRetriesFailedStopBeforeDisposingAndReportsUnverifiedRelease() {
        val native = FakeAttempt(
            end = { stopped.awaitSignal(); End.UNVERIFIED_RELEASE },
            stop = { if (stops.get() == 1) throw UnsatisfiedLinkError() },
            destroy = { assertEquals(2, stops.get()) },
        )
        Fixture(native).use { fixture ->
            fixture.admitted()
            fixture.owner.close()
            assertEquals(CloseResult.UNVERIFIED_RELEASE, fixture.retired.get(5, SECONDS))
            assertEquals(2, native.stops.get())
            assertEquals(1, native.endReads.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun failureAfterOpenStillWipesRecordAndDisposesAttachedAttempt() {
        val native = FakeAttempt()
        Fixture(native, open = { _, attach ->
            attach(native.handle)
            throw UnsatisfiedLinkError()
        }).use { fixture ->
            assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
            assertTrue(fixture.record.isWiped())
            assertEquals(0, native.proofReads.get())
            assertEquals(1, native.stops.get())
            assertEquals(1, native.disposals.get())
        }
    }

    private class Fixture(
        native: FakeAttempt,
        exchange: (ByteArray, ByteArray, () -> Boolean) -> ByteArray? = { _, peer, _ -> peer },
        awaitBothReady: (() -> Boolean) -> Boolean = { true },
        open: (ByteArray, (PairedNativeChat.Handle) -> Unit) -> Unit = { _, attach -> attach(native.handle) },
    ) : AutoCloseable {
        val record = byteArrayOf(1, 2)
        val peerProof = ByteArray(ProofBytes) { 5 }
        val retired = CompletableFuture<CloseResult>()
        val owner = PairedNativeChat.forTest(
            Epoch, Request, { record },
            { local, cancelled ->
                check(local === native.proof)
                exchange(local, peerProof, cancelled)
            },
            awaitBothReady, { retired.complete(it) }, open,
        )

        init {
            owner.start()
        }

        fun admitted(): LabChannelChat.Current {
            val deadline = System.nanoTime() + SECONDS.toNanos(5)
            while (System.nanoTime() < deadline && !retired.isDone) {
                val current = owner.current()
                if (current.admission != null) return current
                Thread.sleep(1)
            }
            error("attempt did not admit")
        }

        override fun close() {
            owner.close()
            retired.get(5, SECONDS)
        }
    }

    private class Gate {
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)

        fun hold() {
            entered.countDown()
            release.awaitSignal()
        }
    }

    private class FakeAttempt(
        private val readProof: FakeAttempt.() -> ByteArray? = { this.proof },
        private val bind: () -> Boolean = { true },
        private val ready: FakeAttempt.() -> ChatReady? = { chatReady() },
        private val send: FakeAttempt.() -> Boolean = { true },
        private val receive: FakeAttempt.() -> String? = { replyAfterSend() },
        private val end: FakeAttempt.() -> End = { stopped.awaitSignal(); End.STOPPED },
        private val stop: FakeAttempt.() -> Unit = {},
        private val destroy: FakeAttempt.() -> Unit = {},
        val proof: ByteArray = ByteArray(ProofBytes) { 3 },
    ) : AttemptInterface {
        val stopped = CountDownLatch(1)
        private val sendResult = CompletableFuture<Boolean>()
        val waitingForEnd = CountDownLatch(1)
        val proofReads = AtomicInteger()
        val binds = AtomicInteger()
        val readyReads = AtomicInteger()
        val sends = AtomicInteger()
        val replyReads = AtomicInteger()
        val stops = AtomicInteger()
        val endReads = AtomicInteger()
        val disposals = AtomicInteger()
        val handle = PairedNativeChat.Handle(this) {
            disposals.incrementAndGet()
            destroy()
        }

        override fun awaitReady(): MutedSnapshot? = error("unexpected muted admission")

        override fun awaitPairProof(): ByteArray? {
            proofReads.incrementAndGet()
            return readProof()
        }

        override fun bindPairProof(proof: ByteArray): Boolean {
            binds.incrementAndGet()
            assertTrue(proof.contentEquals(ByteArray(ProofBytes) { 5 }))
            return bind()
        }

        override fun awaitChatReady(): ChatReady? {
            readyReads.incrementAndGet()
            return ready()
        }

        override fun requestChat(text: String): Boolean {
            sends.incrementAndGet()
            assertEquals(Challenge, text)
            try {
                return send().also { sendResult.complete(it) }
            } finally {
                sendResult.complete(false)
            }
        }

        override fun awaitVerifiedChat(): String? {
            replyReads.incrementAndGet()
            return receive()
        }

        override fun requestStop() {
            stops.incrementAndGet()
            stopped.countDown()
            sendResult.complete(false)
            stop()
        }

        override fun awaitEnd(): End {
            endReads.incrementAndGet()
            waitingForEnd.countDown()
            return end()
        }

        fun replyAfterSend(): String? = if (sendResult.get(5, SECONDS)) Reply else null

        fun holdUntilStop(entered: CountDownLatch) {
            entered.countDown()
            stopped.awaitSignal()
        }
    }

    private companion object {
        const val ProofBytes = 32
        const val Challenge = "TS6 native Android check"
        const val Reply = "TS6 native Windows reply"
        val Epoch = LiveChatEpoch(1)
        val Request = LiveChatRequestId(2)

        fun snapshot() = MutedSnapshot(
            rooms = listOf(NamedRoom(4, null, "Synthetic room")),
            members = listOf(VisibleMember(7, 4, "Local"), VisibleMember(9, 4, "Peer")),
            local = 7,
            channel = 4,
            muted = true,
        )

        fun chatReady() = ChatReady(snapshot = snapshot(), peer = 9)

        fun ByteArray.isWiped() = all { it == 0.toByte() }

        fun CountDownLatch.awaitSignal() = assertTrue(await(5, SECONDS))
    }
}
