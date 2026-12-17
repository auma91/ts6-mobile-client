package org.ts6mobile.app

import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit.SECONDS
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.ts6mobile.app.PairedChatTestData.Challenge
import org.ts6mobile.app.PairedChatTestData.ProofBytes
import org.ts6mobile.app.PairedChatTestData.Reply
import org.ts6mobile.app.PairedChatTestData.awaitSignal
import org.ts6mobile.app.PairedChatTestData.chatReady
import org.ts6mobile.feature.LiveChatEpoch
import org.ts6mobile.feature.LiveChatRequestId
import uniffi.windows_compat.AttemptInterface
import uniffi.windows_compat.ChatReady
import uniffi.windows_compat.End
import uniffi.windows_compat.MutedSnapshot
import uniffi.windows_compat.NamedRoom
import uniffi.windows_compat.VisibleMember

internal class PairedChatGate {
    val entered = CountDownLatch(1)
    val release = CountDownLatch(1)

    fun hold() {
        entered.countDown()
        release.awaitSignal()
    }
}

internal class PairedChatFakeAttempt(
    private val readProof: PairedChatFakeAttempt.() -> ByteArray? = { this.proof },
    private val bind: () -> Boolean = { true },
    private val ready: PairedChatFakeAttempt.() -> ChatReady? = { chatReady() },
    private val grantCurrent: () -> Boolean = { true },
    private val send: PairedChatFakeAttempt.() -> Boolean = { true },
    private val receive: PairedChatFakeAttempt.() -> String? = { replyAfterSend() },
    private val end: PairedChatFakeAttempt.() -> End = { stopped.awaitSignal(); End.STOPPED },
    private val stop: PairedChatFakeAttempt.() -> Unit = {},
    private val destroy: PairedChatFakeAttempt.() -> Unit = {},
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
    fun dispose() {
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

    override fun chatGrantIsCurrent(): Boolean =
        stopped.count != 0L && sends.get() == 0 && grantCurrent()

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

internal object PairedChatTestData {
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
