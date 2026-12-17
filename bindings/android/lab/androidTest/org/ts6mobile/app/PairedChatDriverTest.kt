package org.ts6mobile.app

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.NoSuchFileException
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class PairedChatDriverTest {
    @Test
    fun normalCleanupClosesProjectionFirstAndRejectedPostFencesImmediately() {
        val calls = mutableListOf<String>()
        val normal = closePairedProjection({ it.run(); true }, 0L,
            { calls.add("projection") }, { calls.add("fence") })
        assertFalse(normal.usedFallback)
        assertEquals(listOf("projection", "fence"), calls)

        calls.clear()
        val rejected = closePairedProjection({ false }, 0L,
            { calls.add("projection") }, { calls.add("fence") })
        assertTrue(rejected.usedFallback)
        assertEquals(listOf("fence"), calls)
    }

    @Test
    fun exhaustedMainCleanupFencesBeforeAllowingLateProjectionClose() {
        val calls = mutableListOf<String>()
        var queued: Runnable? = null
        val stalled = closePairedProjection({ queued = it; true }, 0L,
            { calls.add("projection") }, { calls.add("fence") })
        assertTrue(stalled.usedFallback)
        assertEquals(listOf("fence"), calls)

        checkNotNull(queued).run()
        assertEquals(listOf("fence", "projection", "fence"), calls)
        assertTrue(stalled.usedFallback)
    }

    @Test
    fun consumesOpaqueRecordAndDrivesExactFilesThroughFinish() = fixture { root, files ->
        val record = root.resolve("owner.bin")
        val fixture = byteArrayOf(1, 2, 3)
        Files.write(record, fixture)
        assertTrue(files.isFresh())
        Files.newInputStream(record).use { beforeUnlink ->
            val transferred = checkNotNull(files.takeRecord())
            try { assertTrue(transferred.contentEquals(fixture)) } finally { transferred.fill(0) }
            assertTrue(beforeUnlink.readBytes().contentEquals(ByteArray(fixture.size)))
        }
        assertNull(files.takeRecord())
        assertFalse(Files.exists(record))

        val local = ByteArray(32) { 1 }
        val proof = root.resolve("proof.bin")
        val peer = root.resolve("peer.bin")
        val transferred = checkNotNull(files.exchangeProof(local, afterPublished(proof) {
            assertTrue(Files.readAllBytes(proof).contentEquals(local))
            Files.write(peer, ByteArray(32) { 2 })
        }))
        try { assertTrue(transferred.contentEquals(ByteArray(32) { 2 })) } finally { transferred.fill(0) }
        assertFalse(Files.exists(peer))
        val ready = root.resolve("ready")
        val go = root.resolve("go")
        assertTrue(files.awaitGo(afterPublished(ready) {
            assertTrue(Files.size(ready) == 0L)
            Files.createFile(go)
        }))
        assertFalse(Files.exists(go))
        assertFalse(files.takeFinish())
        files.publishReceived()
        assertTrue(Files.size(root.resolve("received")) == 0L)
        val finish = Files.createFile(root.resolve("finish"))
        assertTrue(files.takeFinish())
        assertFalse(Files.exists(finish))
    }

    @Test
    fun rejectsWrongSizeAndCancellationAndCleansProofFiles() = fixture { root, files ->
        val proof = root.resolve("proof.bin")
        val peer = root.resolve("peer.bin")
        for (size in listOf(31, 33)) {
            val failure = runCatching {
                files.exchangeProof(ByteArray(32), afterPublished(proof) { Files.write(peer, ByteArray(size)) })
            }.exceptionOrNull()
            assertTrue(failure is IllegalStateException)
            assertFalse(Files.exists(proof))
            assertFalse(Files.exists(peer))
        }
        assertNull(files.exchangeProof(ByteArray(32)) { Files.exists(proof) })
        assertFalse(Files.exists(proof))
    }

    @Test
    fun refusesStaleAndUnexpectedEntriesAndPreservesUnrelatedFiles() = fixture { root, files ->
        val record = Files.write(root.resolve("owner.bin"), byteArrayOf(1))
        val stale = Files.createFile(root.resolve("go"))
        assertFalse(files.isFresh())
        assertTrue(runCatching { files.awaitGo { false } }.exceptionOrNull() is IllegalStateException)
        assertFalse(Files.exists(root.resolve("ready")))
        Files.delete(stale)
        val unrelated = Files.createFile(root.resolve("unrelated"))
        try {
            assertFalse(files.isFresh())
            assertFalse(files.cleanup())
            assertFalse(Files.exists(record))
            assertTrue(Files.exists(unrelated))
        } finally {
            Files.delete(unrelated)
        }
    }

    @Test
    fun cleanupBeforeStartupWipesInputAndClosesDestinationToLateReplies() = fixture { root, files ->
        val owner = Files.write(root.resolve("owner.bin"), byteArrayOf(1, 2, 3))
        Files.createFile(root.resolve("host.tmp"))
        Files.createFile(root.resolve(".paired-chat.tmp"))
        val late = Files.createFile(root.parent.resolve("late-reply"))
        try {
            Files.newInputStream(owner).use { beforeUnlink ->
                Thread.currentThread().interrupt()
                try {
                    assertTrue(files.cleanup())
                    assertTrue(Thread.currentThread().isInterrupted)
                } finally {
                    Thread.interrupted()
                }
                assertTrue(beforeUnlink.readBytes().contentEquals(ByteArray(3)))
            }
            assertFalse(Files.exists(root, NOFOLLOW_LINKS))
            val rename = runCatching { Files.move(late, root.resolve("finish"), ATOMIC_MOVE) }
            assertTrue(rename.exceptionOrNull() is NoSuchFileException)
            assertTrue(Files.exists(late))
        } finally {
            Files.deleteIfExists(late)
        }
    }

    @Test
    fun refusesSymlinkExchangeDirectoryAndPreservesItsTarget() = fixture { root, files ->
        val target = Files.createDirectory(root.parent.resolve("outside"))
        val owner = Files.write(target.resolve("owner.bin"), byteArrayOf(1))
        Files.delete(root)
        try {
            Files.createSymbolicLink(root, target)
            assertFalse(files.isFresh())
            assertNull(files.takeRecord())
            assertFalse(files.cleanup())
            assertTrue(Files.isSymbolicLink(root))
            assertTrue(Files.readAllBytes(owner).contentEquals(byteArrayOf(1)))
        } finally {
            Files.deleteIfExists(root)
            Files.delete(owner)
            Files.delete(target)
        }
    }

    // Script a synthetic host transition without requiring a thread, timer or native owner.
    private fun afterPublished(path: Path, publish: () -> Unit): () -> Boolean {
        var published = false
        return {
            if (!published && Files.exists(path)) {
                published = true
                publish()
            }
            false
        }
    }

    private fun fixture(check: (Path, PairedChatFiles) -> Unit) {
        val noBackup = Files.createTempDirectory(
            InstrumentationRegistry.getInstrumentation().targetContext.noBackupFilesDir.toPath(), "paired-fixture-",
        )
        val root = Files.createDirectory(noBackup.resolve("paired-chat"))
        val files = PairedChatFiles(noBackup, Long.MAX_VALUE)
        try { check(root, files) } finally {
            assertTrue(files.cleanup())
            assertFalse(Files.exists(root, NOFOLLOW_LINKS))
            Files.delete(noBackup)
        }
    }
}
