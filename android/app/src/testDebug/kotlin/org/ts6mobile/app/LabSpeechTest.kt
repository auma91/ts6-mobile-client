package org.ts6mobile.app

import java.nio.ByteBuffer
import java.nio.ByteOrder.LITTLE_ENDIAN
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.ts6mobile.app.LabSpeech.Companion.FRAME_SAMPLES

class LabSpeechTest {
    @Test
    fun emitsSignedPhraseOneOnceAndPadsItsFinalFrame() {
        val first = phrase(0..2).copyOf(MIN_SAMPLES + 3)
        first[0] = Short.MIN_VALUE
        first[1] = -257
        first[2] = Short.MAX_VALUE
        first[MIN_SAMPLES] = -2
        first[MIN_SAMPLES + 1] = 258
        first[MIN_SAMPLES + 2] = -259
        val bytes = pair(first = first)

        open(bytes).use { speech ->
            assertWiped(bytes)
            for (start in first.indices step FRAME_SAMPLES) {
                val end = minOf(start + FRAME_SAMPLES, first.size)
                val expected = first.copyOfRange(start, end).copyOf(FRAME_SAMPLES)
                assertArrayEquals(expected, checkNotNull(speech.nextFrame()))
            }
            repeat(2) { assertNull(speech.nextFrame()) }
        }
    }

    @Test
    fun matchesPhraseTwoWithTenTicksOfDelayAndOneLostSlot() {
        open().use { speech ->
            assertEquals(35, speech.receiveTickLimit)
            observeSecond(speech, delay = 10, amplitude = 100, lostTick = 13)

            assertTrue(speech.finish())
            assertStopped(speech)
        }
    }

    @Test
    fun requiresTheWholeWindowAfterAMatchingPrefix() {
        open().use { speech ->
            observeSecond(speech, ticks = 16)
            assertFalse(speech.finish())
            assertStopped(speech)
        }
        open().use { speech ->
            observeSecond(speech)
            assertTrue(speech.finish())
        }
    }

    @Test
    fun rejectsTrailingEchoInTheCompleteWindow() {
        open().use { speech ->
            observeSecond(speech, ticks = speech.receiveTickLimit - 4)
            repeat(4) { assertTrue(speech.receiveTick(frame())) }
            assertFalse(speech.finish())
        }
    }

    @Test
    fun rejectsPhraseOneAndAmbiguousDirections() {
        open().use { speech ->
            repeat(speech.receiveTickLimit) { tick ->
                assertTrue(speech.receiveTick(if (tick in 0..2) frame() else null))
            }
            assertFalse(speech.finish())
        }
        open(pair(first = phrase(12..15))).use { speech ->
            observeSecond(speech)
            assertFalse(speech.finish())
        }
    }

    @Test
    fun rejectsQuietLateAndIncompleteEvidence() {
        open().use { speech ->
            observeSecond(speech, amplitude = 99)
            assertFalse(speech.finish())
        }
        open().use { speech ->
            observeSecond(speech, delay = 11)
            assertFalse(speech.finish())
        }
        open(pair(second = phrase(12..16))).use { speech ->
            observeSecond(speech, lostTick = 13)
            assertFalse(speech.finish())
        }
        open().use { speech ->
            repeat(10) { assertTrue(speech.receiveTick(frame())) }
            repeat(25) { tick ->
                assertTrue(speech.receiveTick(if (tick in 12..15) frame() else null))
            }
            assertFalse(speech.finish())
        }
    }

    @Test
    fun requiresThreeActiveTicksEvenWithANearPerfectEnvelopeMatch() {
        val second = phrase(12..13)
        second.fill(1, 14 * FRAME_SAMPLES, 16 * FRAME_SAMPLES)
        open(pair(second = second)).use { speech ->
            repeat(speech.receiveTickLimit) { tick ->
                assertTrue(speech.receiveTick(if (tick in 12..13) frame() else null))
            }
            assertFalse(speech.finish())
        }
    }

    @Test
    fun rejectsBadFramingAndWipesTheWholeInput() {
        val valid = pair()
        val secondHeader = Int.SIZE_BYTES + MIN_SAMPLES * Short.SIZE_BYTES
        val malformed = listOf(
            byteArrayOf(1, 2, 3),
            valid.copyOf(secondHeader + 3),
            valid.copyOf(valid.size - 1),
            valid + byteArrayOf(7),
            pair(first = ShortArray(MIN_SAMPLES - 1) { 1 }),
            withLength(valid, 0, 48_001),
            withLength(valid, secondHeader, 960_002),
            withLength(valid, secondHeader, -1),
        )
        for (bytes in malformed) {
            assertNull(LabSpeech.fromStagedPair(bytes))
            assertWiped(bytes)
        }
    }

    @Test
    fun malformedOrExcessReceiveTicksCancelEvenAfterMatchingEvidence() {
        for (size in listOf(0, FRAME_SAMPLES - 1, FRAME_SAMPLES + 1)) {
            open().use { speech ->
                observeSecond(speech, ticks = speech.receiveTickLimit - 1)
                assertFalse(speech.receiveTick(ShortArray(size)))
                assertStopped(speech)
            }
        }
        open().use { speech ->
            observeSecond(speech)
            assertFalse(speech.receiveTick(null))
            assertStopped(speech)
        }
    }

    @Test
    fun closeCancelsBothDirectionsAndIsIdempotent() {
        open().use { speech ->
            assertNotNull(speech.nextFrame())
            observeSecond(speech)
            speech.close()
            speech.close()
            assertStopped(speech)
        }
    }

    private fun observeSecond(
        speech: LabSpeech,
        delay: Int = 0,
        amplitude: Short = 1_000,
        lostTick: Int = -1,
        ticks: Int = speech.receiveTickLimit,
    ) {
        val reused = ShortArray(FRAME_SAMPLES)
        repeat(ticks) { tick ->
            val phraseTick = tick - delay
            if (phraseTick in 12..15 && phraseTick != lostTick) {
                reused.fill(amplitude)
                assertTrue(speech.receiveTick(reused))
                reused.fill(0)
            } else {
                assertTrue(speech.receiveTick(null))
            }
        }
    }

    private fun assertStopped(speech: LabSpeech) {
        assertNull(speech.nextFrame())
        assertFalse(speech.receiveTick(frame()))
        assertFalse(speech.receiveTick(null))
        assertFalse(speech.finish())
    }

    private fun assertWiped(bytes: ByteArray) {
        assertTrue(bytes.all { it == 0.toByte() })
    }

    private fun withLength(bytes: ByteArray, offset: Int, length: Int): ByteArray =
        bytes.copyOf().also { ByteBuffer.wrap(it).order(LITTLE_ENDIAN).putInt(offset, length) }

    private fun open(bytes: ByteArray = pair()): LabSpeech =
        checkNotNull(LabSpeech.fromStagedPair(bytes))

    private fun pair(
        first: ShortArray = phrase(0..2),
        second: ShortArray = phrase(12..15),
    ): ByteArray {
        val bytes = ByteBuffer.allocate(
            2 * Int.SIZE_BYTES + (first.size + second.size) * Short.SIZE_BYTES,
        ).order(LITTLE_ENDIAN)
        for (pcm in listOf(first, second)) {
            bytes.putInt(pcm.size * Short.SIZE_BYTES)
            pcm.forEach { bytes.putShort(it) }
        }
        return bytes.array()
    }

    private fun phrase(active: IntRange): ShortArray = ShortArray(MIN_SAMPLES).apply {
        for (tick in active) {
            fill(1_000, tick * FRAME_SAMPLES, (tick + 1) * FRAME_SAMPLES)
        }
    }

    private fun frame(): ShortArray = ShortArray(FRAME_SAMPLES) { 1_000 }

    private companion object {
        const val MIN_SAMPLES = 24_000
    }
}
