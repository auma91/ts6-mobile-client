package org.ts6mobile.app

import android.os.SystemClock.elapsedRealtime
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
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
class PairedSpeechDriverTest {
    @Test
    fun consumesAndWipesBoundedInputsAndRejectsDifferentSpeechDigest() = fixture { root, files ->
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
            assertFalse(hasStagedSpeechDigest(taken))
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
        Files.newDirectoryStream(root).use { assertFalse(it.iterator().hasNext()) }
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
        assertTrue(files.cleanup())
        assertFalse(Files.exists(root.resolve("ready")))
        assertTrue(Files.exists(unrelated))
    }

    @Test
    fun cancellationFencesAWaitingExchange() = fixture { root, files ->
        val waiting = exchangeOffThread(files, Exchange.RESTORE)
        val released = root.resolve("released")
        awaitPublication(released)
        assertTrue(files.cleanup())
        val failure = runCatching { waiting.get(2, SECONDS) }.exceptionOrNull()
        assertTrue(failure is ExecutionException && failure.cause is IllegalStateException)
        assertFalse(Files.exists(released))
    }

    @Test
    fun pcmRoundTripsSignedSamplesAndWipesInboundBytes() {
        val pcm = ShortArray(960)
        pcm[0] = Short.MIN_VALUE
        pcm[1] = -2
        pcm[2] = 0x1234
        pcm[959] = Short.MAX_VALUE
        val pcmBytes = encodeSpeechPcm(pcm)
        assertTrue(pcmBytes.size == 1920)
        assertArrayEquals(byteArrayOf(0, -128, -2, -1, 0x34, 0x12), pcmBytes.copyOfRange(0, 6))
        assertArrayEquals(pcm, decodeSpeechPcm(pcmBytes))
        assertTrue(pcmBytes.all { it == 0.toByte() })

        val malformed = byteArrayOf(7)
        assertTrue(runCatching { decodeSpeechPcm(malformed) }.exceptionOrNull() is IllegalStateException)
        assertArrayEquals(byteArrayOf(0), malformed)
    }

    @Test
    fun reportRequiresExactCountsAndAtLeastNinetyFivePercent() {
        assertTrue(validSpeechReport(listOf(228, 227, 216)))
        assertTrue(validSpeechReport(listOf(228, 227, 227)))
        assertFalse(validSpeechReport(null))
        assertFalse(validSpeechReport(listOf(228, 227, 227, 0)))
        assertFalse(validSpeechReport(listOf(227, 227, 227)))
        assertFalse(validSpeechReport(listOf(228, 228, 228)))
        assertFalse(validSpeechReport(listOf(228, 227, 215)))
        assertFalse(validSpeechReport(listOf(228, 227, 228)))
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
        val root = Files.createTempDirectory(cache, "paired-speech-test-")
        val files = PairedSpeechFiles(root, elapsedRealtime() + 10_000)
        try {
            test(root, files)
        } finally {
            files.cleanup()
            Files.newDirectoryStream(root).use { entries -> entries.forEach { Files.delete(it) } }
            Files.delete(root)
        }
    }
}
