package org.ts6mobile.app

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class PairedSpeechDriverTest {
    @Test
    fun lateAuthorizationAndCancelledHandoffCannotAdvance() {
        val root = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir.toPath()
        var now = 0L
        val files = PairedSpeechFiles(root, 1L) { now }
        var calls = 0
        val handoff = {
            calls++
            now = 1L
            true
        }
        val late = runCatching { files.activeVoiceCall(handoff) }
        assertTrue(late.exceptionOrNull() is IllegalStateException)
        assertTrue(runCatching { files.activeVoiceCall(handoff) }.isFailure)
        now = 0L
        files.cancel()
        assertTrue(runCatching { files.activeVoiceCall(handoff) }.isFailure)
        assertTrue(calls == 1)
    }

    @Test
    fun rejectsDifferentSpeechDigest() {
        assertFalse(hasStagedSpeechDigest(ByteArray(871_592) { 1 }))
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
}
