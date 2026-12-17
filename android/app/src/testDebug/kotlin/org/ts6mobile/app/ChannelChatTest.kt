package org.ts6mobile.app

import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.ChannelChat.Result
import org.ts6mobile.app.ChannelChat.SendStatus

class ChannelChatTest {
    private val worker = Queue()
    private val ui = Queue()
    private val delivered = mutableListOf<Triple<Long, Long, Result>>()
    private val port = TestPort()
    private val chat = chat(port)
    private val results get() = delivered.map { it.third }

    @Test
    fun sendsOnceAndDeliversOnlyOneVerifiedRemoteMessageInOrder() {
        assertFalse(chat.poll(Epoch, Channel))
        assertTrue(chat.submit(Epoch, Channel, Request, "synthetic question"))
        assertFalse(chat.submit(Epoch, Channel, Request, "duplicate"))
        assertFalse(chat.submit(Epoch, Channel, Request + 1, "another request"))
        assertTrue(port.sent.isEmpty())

        worker.runNext()
        assertEquals(listOf("synthetic question"), port.sent)
        assertEquals(0, port.takes)
        assertTrue(results.isEmpty())
        assertFalse(chat.poll(Epoch, Channel))
        ui.runNext()
        assertEquals(listOf(Result.SendOutcome(Request, SendStatus.LOCALLY_ACCEPTED)), results)

        assertFalse(chat.poll(Epoch + 1, Channel))
        assertFalse(chat.poll(Epoch, Channel + 1))
        assertTrue(chat.poll(Epoch, Channel))
        assertFalse(chat.poll(Epoch, Channel))
        worker.runNext()
        assertEquals(1, port.takes)
        assertFalse(chat.poll(Epoch, Channel))
        ui.runNext()
        assertEquals(1, results.size)
        assertTrue(worker.isEmpty())

        port.receive = { "synthetic remote response" }
        assertTrue(chat.poll(Epoch, Channel))
        worker.runNext()
        assertEquals(1, results.size)
        ui.runNext()
        assertEquals(
            listOf(
                Triple(Epoch, Channel, Result.SendOutcome(Request, SendStatus.LOCALLY_ACCEPTED)),
                Triple(Epoch, Channel, Result.RemoteReceived("synthetic remote response")),
            ),
            delivered,
        )
        assertFalse(chat.poll(Epoch, Channel))
        assertFalse(chat.submit(Epoch, Channel, Request, "replay"))
        assertEquals(2, port.takes)
    }

    @Test
    fun gatesAdmissionAndChecksScopeRequestAndStrictUtf8Bounds() {
        assertFalse(chat(port, enabled = false).submit(Epoch, Channel, Request, "disabled"))
        assertFalse(chat(port, epoch = 0).submit(0, Channel, Request, "invalid epoch"))
        assertFalse(chat(port, channel = -1).submit(Epoch, -1, Request, "invalid channel"))
        assertFalse(chat.submit(Epoch + 1, Channel, Request, "wrong epoch"))
        assertFalse(chat.submit(Epoch, Channel + 1, Request, "wrong channel"))
        assertFalse(chat.submit(Epoch, Channel, 0, "invalid request"))
        val boundary = "\uD83D\uDE00".repeat(1024)
        for (invalid in listOf("", "a\u0000b", "\uD800", "\uDC00", boundary + "x", "x".repeat(4097))) {
            assertFalse(chat.submit(Epoch, Channel, Request, invalid))
        }
        assertTrue(worker.isEmpty())
        assertTrue(ui.isEmpty())
        assertTrue(chat.submit(Epoch, Channel, Request, boundary))
        worker.runNext()
        ui.runNext()
        assertEquals(listOf(boundary), port.sent)
    }

    @Test
    fun treatsDefiniteRefusalAndAmbiguousSendAsTerminal() {
        checkSendFailure(SendStatus.FAILED) { false }
        checkSendFailure(SendStatus.UNCERTAIN) { error("synthetic port failure") }
    }

    @Test
    fun failsClosedAfterAnAmbiguousOrMalformedReceive() {
        for (receive in listOf<() -> String?>({ error("synthetic read failure") }, { "\uD800" })) {
            val attemptPort = TestPort().also { it.receive = receive }
            val attempt = chat(attemptPort)
            submitAndDrain(attempt)
            assertTrue(attempt.poll(Epoch, Channel))
            worker.runNext()
            ui.runNext()
            assertEquals(Result.ReceiveUncertain, results.last())
            assertEquals(1, attemptPort.takes)
            assertFalse(attempt.poll(Epoch, Channel))
        }
    }

    @Test
    fun closeDropsQueuedSendAndLeavesReusedHandlesIsolated() {
        assertTrue(chat.submit(Epoch, Channel, Request, "old request"))
        chat.close()
        chat.close()
        assertFalse(chat.submit(Epoch, Channel, Request, "closed"))
        val replacement = TestPort()
        assertTrue(chat(replacement).submit(Epoch, Channel, Request, "new request"))

        worker.runNext()
        assertTrue(port.sent.isEmpty())
        assertTrue(replacement.sent.isEmpty())
        assertTrue(ui.isEmpty())
        worker.runNext()
        ui.runNext()
        assertEquals(listOf("new request"), replacement.sent)
        assertEquals(listOf(Result.SendOutcome(Request, SendStatus.LOCALLY_ACCEPTED)), results)
    }

    @Test
    fun closeDropsQueuedPollAndUndeliveredUiResults() {
        submitAndDrain(chat)
        assertTrue(chat.poll(Epoch, Channel))
        chat.close()
        worker.runNext()
        assertEquals(0, port.takes)

        val replacement = chat(port = TestPort())
        assertTrue(replacement.submit(Epoch, Channel, Request, "replacement"))
        worker.runNext()
        replacement.close()
        ui.runNext()
        assertEquals(1, results.size)
    }

    @Test
    fun sameRoomMembershipChangeFencesAQueuedRemoteMessage() {
        port.receive = { "old remote response" }
        submitAndDrain(chat)
        assertTrue(chat.poll(Epoch, Channel))
        worker.runNext()
        assertEquals(1, port.takes)

        chat.retireForMembershipChange()
        val replacement = chat(TestPort())
        assertTrue(replacement.submit(Epoch, Channel, Request, "new membership"))
        worker.runNext()
        ui.runNext()
        assertEquals(1, results.size)
        ui.runNext()
        assertEquals(2, results.size)
        assertTrue(results.all { it is Result.SendOutcome })
    }

    @Test
    fun closeDuringAPortCallFencesItsCompletionAcrossReuse() {
        val replacement = chat(TestPort())
        port.send = {
            // Interleave UI stop and readmission before the old worker returns.
            chat.close()
            assertTrue(replacement.submit(Epoch, Channel, Request, "new request"))
            true
        }
        assertTrue(chat.submit(Epoch, Channel, Request, "old request"))
        worker.runNext()
        assertTrue(ui.isEmpty())
        assertFalse(chat.poll(Epoch, Channel))
        worker.runNext()
        ui.runNext()
        assertEquals(listOf(Result.SendOutcome(Request, SendStatus.LOCALLY_ACCEPTED)), results)
    }

    @Test
    fun closeDuringReceiveDropsTheOldMessageWhileNewAdmissionCanReceive() {
        val replacementPort = TestPort().also { it.receive = { "new remote response" } }
        val replacement = chat(replacementPort)
        submitAndDrain(chat)
        port.receive = {
            chat.close()
            assertTrue(replacement.submit(Epoch, Channel, Request, "new request"))
            "old remote response"
        }
        assertTrue(chat.poll(Epoch, Channel))
        worker.runNext()
        assertTrue(ui.isEmpty())
        worker.runNext()
        ui.runNext()

        assertTrue(replacement.poll(Epoch, Channel))
        worker.runNext()
        ui.runNext()
        assertEquals(
            listOf(Result.RemoteReceived("new remote response")),
            results.filterIsInstance<Result.RemoteReceived>(),
        )
    }

    @Test
    fun executorRejectionDoesNotResendOrLeaveCallbacksPending() {
        worker.reject = true
        assertFalse(chat.submit(Epoch, Channel, Request, "rejected"))
        worker.reject = false
        assertFalse(chat.submit(Epoch, Channel, Request, "replay"))
        assertTrue(port.sent.isEmpty())
        assertTrue(worker.isEmpty())

        val replacement = chat(TestPort())
        ui.reject = true
        assertTrue(replacement.submit(Epoch, Channel, Request, "accepted by worker"))
        worker.runNext()
        assertFalse(replacement.poll(Epoch, Channel))
        assertTrue(ui.isEmpty())
        assertTrue(results.isEmpty())
    }

    @Test
    fun rejectionAfterWorkerClaimStillReportsOwnership() {
        val attempt = chat(port, executor = Executor { task ->
            task.run()
            throw RejectedExecutionException()
        })
        assertTrue(attempt.submit(Epoch, Channel, Request, "claimed"))
        assertFalse(attempt.submit(Epoch, Channel, Request, "replay"))
        ui.runNext()
        assertEquals(listOf("claimed"), port.sent)
        assertEquals(listOf(Result.SendOutcome(Request, SendStatus.LOCALLY_ACCEPTED)), results)
    }

    @Test
    fun unclaimedRejectedPollCannotTakeTheNextPollsWork() {
        var reject = false
        val attempt = chat(port, executor = Executor { task ->
            worker.execute(task)
            if (reject) throw RejectedExecutionException()
        })
        submitAndDrain(attempt)
        reject = true
        assertFalse(attempt.poll(Epoch, Channel))
        reject = false
        assertTrue(attempt.poll(Epoch, Channel))
        worker.runNext()
        assertEquals(0, port.takes)
        worker.runNext()
        ui.runNext()
        assertEquals(1, port.takes)
    }

    @Test
    fun resultDiagnosticsOmitHandlesAndText() {
        assertFalse(Result.SendOutcome(Request, SendStatus.UNCERTAIN).toString().contains(Request.toString()))
        assertFalse(Result.RemoteReceived("synthetic content").toString().contains("synthetic content"))
    }

    private fun checkSendFailure(status: SendStatus, send: () -> Boolean) {
        val attemptPort = TestPort().also { it.send = send }
        val attempt = chat(attemptPort)
        submitAndDrain(attempt)
        assertEquals(Result.SendOutcome(Request, status), results.last())
        assertFalse(attempt.poll(Epoch, Channel))
        assertFalse(attempt.submit(Epoch, Channel, Request, "replay"))
        assertEquals(1, attemptPort.sent.size)
        assertEquals(0, attemptPort.takes)
        assertTrue(worker.isEmpty())
    }

    private fun submitAndDrain(attempt: ChannelChat) {
        assertTrue(attempt.submit(Epoch, Channel, Request, "synthetic question"))
        worker.runNext()
        ui.runNext()
    }

    private fun chat(
        port: TestPort,
        enabled: Boolean = true,
        epoch: Long = Epoch,
        channel: Long = Channel,
        executor: Executor = worker,
    ) = ChannelChat(epoch, channel, enabled, port, executor, ui) { e, c, result ->
        delivered.add(Triple(e, c, result))
    }

    private class Queue : Executor {
        private val tasks = ArrayDeque<Runnable>()
        var reject = false

        override fun execute(command: Runnable) {
            if (reject) throw RejectedExecutionException()
            tasks.addLast(command)
        }

        fun runNext() = tasks.removeFirst().run()
        fun isEmpty() = tasks.isEmpty()
    }

    private class TestPort : ChannelTextPort {
        var send: () -> Boolean = { true }
        var receive: () -> String? = { null }
        val sent = mutableListOf<String>()
        var takes = 0

        override fun sendChannel(text: String): Boolean {
            sent.add(text)
            return send()
        }

        override fun takeChannel(): String? {
            takes++
            return receive()
        }
    }

    private companion object {
        const val Epoch = 571L
        const val Channel = 673L
        const val Request = 797L
    }
}
