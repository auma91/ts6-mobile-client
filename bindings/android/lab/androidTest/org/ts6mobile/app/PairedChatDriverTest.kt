package org.ts6mobile.app

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import java.nio.file.Path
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
            assertTrue(files.cleanup())
            assertFalse(Files.exists(record))
            assertTrue(Files.exists(unrelated))
        } finally {
            Files.delete(unrelated)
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
        val root = Files.createTempDirectory(
            InstrumentationRegistry.getInstrumentation().targetContext.noBackupFilesDir.toPath(), "paired-fixture-",
        )
        val files = PairedChatFiles(root, Long.MAX_VALUE)
        try { check(root, files) } finally {
            assertTrue(files.cleanup())
            Files.newDirectoryStream(root).use { assertFalse(it.iterator().hasNext()) }
            Files.delete(root)
        }
    }
}
