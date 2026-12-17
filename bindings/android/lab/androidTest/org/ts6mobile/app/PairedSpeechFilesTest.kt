package org.ts6mobile.app

import android.os.SystemClock.elapsedRealtime
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.NoSuchFileException
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.nio.file.StandardOpenOption.WRITE
import java.util.concurrent.ExecutionException
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit.SECONDS
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.ts6mobile.app.PairedSpeechFiles.Exchange

@RunWith(AndroidJUnit4::class)
class PairedSpeechFilesTest {
    @Test
    fun expiryDuringWipeWithholdsTheInput() = fixture { root, _ ->
        val owner = Files.write(root.resolve("owner.bin"), byteArrayOf(1, 2))
        val files = PairedSpeechFiles(root.parent, 1L) { if (Files.exists(owner)) 0L else 1L }
        Files.newInputStream(owner).use { input ->
            assertTrue(runCatching { files.takeOwner() }.exceptionOrNull() is IllegalStateException)
            assertArrayEquals(ByteArray(2), input.readBytes())
        }
        assertFalse(Files.exists(owner))
    }

    @Test
    fun consumesAndWipesBoundedInputs() = fixture { root, files ->
        val record = Files.write(root.resolve("owner.bin"), byteArrayOf(1, -2, 3))
        val staged = ByteArray(871_592) { 1 }
        val speech = Files.write(root.resolve("speech.bin"), staged)
        assertTrue(files.isFresh())
        Files.newInputStream(record).use { beforeUnlink ->
            val owner = files.takeOwner()
            try { assertArrayEquals(byteArrayOf(1, -2, 3), owner) } finally { owner.fill(0) }
            assertArrayEquals(ByteArray(3), beforeUnlink.readBytes())
        }
        val taken = files.takeSpeech()
        try {
            assertArrayEquals(staged, taken)
        } finally {
            taken.fill(0)
        }
        assertFalse(Files.exists(record))
        assertFalse(Files.exists(speech))

        Files.write(record, ByteArray(1281))
        Files.write(speech, ByteArray(1))
        assertTrue(runCatching { files.takeOwner() }.exceptionOrNull() is IllegalStateException)
        assertTrue(runCatching { files.takeSpeech() }.exceptionOrNull() is IllegalStateException)
        assertFalse(Files.exists(record))
        assertFalse(Files.exists(speech))
    }

    @Test
    fun publishesAndConsumesTheFiveExchanges() = fixture { root, files ->
        for (exchange in Exchange.entries) {
            val content = ByteArray(exchange.size) { 1 }
            val response = ByteArray(exchange.size) { if (exchange == Exchange.PROOF) 2 else 1 }
            val request = root.resolve(exchange.request)
            val reply = root.resolve(exchange.reply)
            val task = exchangeOffThread(files, exchange, content)
            awaitPublication(request)
            assertArrayEquals(content, Files.readAllBytes(request))
            val temporary = Files.write(root.resolve("host.tmp"), response)
            Files.move(temporary, reply, ATOMIC_MOVE)
            val transferred = task.get(2, SECONDS)
            try { assertArrayEquals(response, transferred) } finally { transferred.fill(0) }
            assertFalse(Files.exists(reply))
        }
        assertTrue(files.cleanup())
        assertTrue(Files.notExists(root, NOFOLLOW_LINKS))
    }

    @Test
    fun rejectsEarlyAndMalformedSignalsAndPreservesUnrelatedFiles() = fixture { root, files ->
        val unrelated = Files.createFile(root.resolve("unrelated"))
        val go = Files.createFile(root.resolve("go"))
        assertTrue(runCatching { files.exchange(Exchange.PROOF, ByteArray(32)) }
            .exceptionOrNull() is IllegalStateException)
        assertFalse(Files.exists(root.resolve("proof.bin")))
        Files.delete(go)

        val task = exchangeOffThread(files, Exchange.GO)
        awaitPublication(root.resolve("ready"))
        val temporary = Files.write(root.resolve("host.tmp"), byteArrayOf(1))
        Files.move(temporary, go, ATOMIC_MOVE)
        val failure = runCatching { task.get(2, SECONDS) }.exceptionOrNull()
        assertTrue(failure is ExecutionException && failure.cause is IllegalStateException)
        assertFalse(Files.exists(go))
        assertFalse(files.cleanup())
        assertFalse(Files.exists(root.resolve("ready")))
        assertTrue(Files.exists(unrelated))
        Files.delete(unrelated)
        assertTrue(files.cleanup())
        assertTrue(Files.notExists(root, NOFOLLOW_LINKS))
    }

    @Test
    fun cancellationFencesAWaitingExchangeAndRejectsLateHostPublication() = fixture { root, files ->
        val waiting = exchangeOffThread(files, Exchange.RESTORE)
        val released = root.resolve("released")
        awaitPublication(released)
        val staged = Files.createFile(root.resolve("host.tmp"))
        Files.createFile(root.resolve(".paired-speech.tmp"))
        val concurrentCleanup = FutureTask { files.cleanup() }
        Thread(concurrentCleanup).apply { isDaemon = true }.start()
        assertTrue(files.cleanup())
        assertTrue(concurrentCleanup.get(2, SECONDS))
        val failure = runCatching { waiting.get(2, SECONDS) }.exceptionOrNull()
        assertTrue(failure is ExecutionException && failure.cause is IllegalStateException)
        assertTrue(Files.notExists(root, NOFOLLOW_LINKS))
        val reply = root.resolve("restore")
        assertTrue(runCatching { Files.move(staged, reply, ATOMIC_MOVE) }
            .exceptionOrNull() is NoSuchFileException)
        assertTrue(runCatching { Files.write(staged, ByteArray(0), CREATE_NEW, WRITE) }
            .exceptionOrNull() is NoSuchFileException)
        assertTrue(files.cleanup())
    }

    @Test
    fun interruptedCleanupWipesInputsAndPreservesInterrupt() = fixture { root, files ->
        val ownerBytes = ByteArray(1280) { 3 }
        val speechBytes = ByteArray(871_592) { 7 }
        val owner = Files.write(root.resolve("owner.bin"), ownerBytes)
        val speech = Files.write(root.resolve("speech.bin"), speechBytes)
        Files.newInputStream(owner).use { openOwner ->
            Files.newInputStream(speech).use { openSpeech ->
                val cleanup = FutureTask {
                    Thread.currentThread().interrupt()
                    files.cleanup() && Thread.currentThread().isInterrupted
                }
                Thread(cleanup).apply { isDaemon = true }.start()
                assertTrue(cleanup.get(2, SECONDS))
                assertArrayEquals(ByteArray(ownerBytes.size), openOwner.readBytes())
                assertArrayEquals(ByteArray(speechBytes.size), openSpeech.readBytes())
            }
        }
        assertTrue(Files.notExists(root, NOFOLLOW_LINKS))
    }

    @Test
    fun cleanupDoesNotFollowEntrySymlinks() = fixture { root, files ->
        val outside = Files.write(root.resolveSibling("outside"), byteArrayOf(42))
        try {
            Files.createSymbolicLink(root.resolve("owner.bin"), outside)
            assertTrue(runCatching { files.takeOwner() }.exceptionOrNull() is IllegalStateException)
            Files.createSymbolicLink(root.resolve("speech.bin"), outside)
            assertTrue(files.cleanup())
            assertTrue(Files.notExists(root, NOFOLLOW_LINKS))
            assertArrayEquals(byteArrayOf(42), Files.readAllBytes(outside))
        } finally {
            Files.deleteIfExists(outside)
        }
    }

    @Test
    fun cleanupRefusesASymlinkAsTheExchangeDirectory() = fixture { root, files ->
        val outside = Files.createDirectory(root.resolveSibling("outside"))
        val owner = Files.write(outside.resolve("owner.bin"), byteArrayOf(42))
        try {
            Files.delete(root)
            Files.createSymbolicLink(root, outside)
            assertFalse(files.isFresh())
            assertTrue(runCatching { files.takeOwner() }.exceptionOrNull() is IllegalStateException)
            assertFalse(files.cleanup())
            assertArrayEquals(byteArrayOf(42), Files.readAllBytes(owner))
        } finally {
            Files.deleteIfExists(owner)
            Files.delete(outside)
        }
    }

    private fun exchangeOffThread(
        files: PairedSpeechFiles,
        exchange: Exchange,
        content: ByteArray = ByteArray(0),
    ): FutureTask<ByteArray> = FutureTask { files.exchange(exchange, content) }.also {
        Thread(it).apply { isDaemon = true }.start()
    }

    private fun awaitPublication(path: Path) {
        val until = elapsedRealtime() + 2_000
        while (!Files.exists(path) && elapsedRealtime() < until) Thread.sleep(5)
        assertTrue(Files.exists(path))
    }

    private fun fixture(test: (Path, PairedSpeechFiles) -> Unit) {
        val cache = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir.toPath()
        val parent = Files.createTempDirectory(cache, "paired-speech-test-")
        val root = Files.createDirectory(parent.resolve("paired-speech"))
        val files = PairedSpeechFiles(parent, elapsedRealtime() + 10_000)
        try {
            test(root, files)
        } finally {
            files.cleanup()
            if (Files.isDirectory(root, NOFOLLOW_LINKS)) {
                Files.newDirectoryStream(root).use { entries -> entries.forEach { Files.delete(it) } }
            }
            Files.deleteIfExists(root)
            Files.delete(parent)
        }
    }
}
