package org.ts6mobile.app

import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.NativeSessionPort.CloseResult
import org.ts6mobile.app.PairedChatTestData.Challenge
import org.ts6mobile.app.PairedChatTestData.Epoch
import org.ts6mobile.app.PairedChatTestData.ProofBytes
import org.ts6mobile.app.PairedChatTestData.Reply
import org.ts6mobile.app.PairedChatTestData.Request
import org.ts6mobile.app.PairedChatTestData.awaitSignal
import org.ts6mobile.app.PairedChatTestData.chatReady
import org.ts6mobile.app.PairedChatTestData.isWiped
import uniffi.windows_compat.End

class PairedNativeChatTest {
    @Test
    fun waitsForBothReadyThenSendsAndTakesExactTextOnce() {
        val barrier = PairedChatGate()
        val reply = PairedChatGate()
        val native = PairedChatFakeAttempt(receive = { reply.hold(); Reply })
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
        val replies = listOf<PairedChatFakeAttempt.() -> String?>(
            { null }, { Challenge }, { throw UnsatisfiedLinkError() },
        )
        for (readReply in replies) {
            val native = PairedChatFakeAttempt(receive = {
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
            val native = PairedChatFakeAttempt(send = {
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
            val receiving = PairedChatGate()
            val ending = PairedChatGate()
            val native = PairedChatFakeAttempt(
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
    fun revocationDuringBarrierDoesNotPublishTheSavedGrant() {
        var current = true
        val native = PairedChatFakeAttempt(grantCurrent = { current })
        Fixture(native, awaitBothReady = {
            current = false
            true
        }).use { fixture ->
            assertEquals(CloseResult.STOPPED, fixture.retired.get(5, SECONDS))
            assertNull(fixture.owner.current().admission)
            assertFalse(fixture.owner.sendChannel(Challenge))
            assertEquals(0, native.sends.get())
            assertEquals(0, native.replyReads.get())
            assertEquals(1, native.disposals.get())
        }
    }

    @Test
    fun lateBarrierApprovalAfterStopCannotPublishAdmission() {
        val barrier = PairedChatGate()
        val native = PairedChatFakeAttempt()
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
    fun stopDuringNativeProofReadyReplyOrEndWaitRetiresExactlyOnce() {
        for (wait in listOf("proof", "ready", "reply", "end")) {
            val entered = CountDownLatch(1)
            val native = PairedChatFakeAttempt(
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
        val sendFinishing = PairedChatGate()
        val stop = PairedChatGate()
        val disposing = PairedChatGate()
        val native = PairedChatFakeAttempt(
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
        val native = PairedChatFakeAttempt(end = { ended.awaitSignal(); End.FAILED })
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

    private class Fixture(
        native: PairedChatFakeAttempt,
        awaitBothReady: (() -> Boolean) -> Boolean = { true },
    ) : AutoCloseable {
        val record = byteArrayOf(1, 2)
        val peerProof = ByteArray(ProofBytes) { 5 }
        val retired = CompletableFuture<CloseResult>()
        val owner = PairedNativeChat.forTest(
            Epoch, Request, { record },
            { local, _ ->
                check(local === native.proof)
                peerProof
            },
            awaitBothReady, { retired.complete(it) },
            { _, attach -> attach(PairedNativeChat.Handle(native, native::dispose)) },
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
}
