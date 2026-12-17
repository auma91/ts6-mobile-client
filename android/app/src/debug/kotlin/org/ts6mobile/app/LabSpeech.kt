package org.ts6mobile.app

import kotlin.math.sqrt

/** One staged speech pair for a worker driven by the lab pump's 20 ms ticks. */
internal class LabSpeech private constructor(
    private val outgoing: ShortArray,
    private val phraseOneLevels: DoubleArray,
    private val phraseTwoLevels: DoubleArray,
) : AutoCloseable {
    /** The second phrase's frame count plus the allowed leading delay. */
    val receiveTickLimit = phraseTwoLevels.size + MAX_ALIGNMENT_TICKS

    private val receivedLevels = DoubleArray(receiveTickLimit)
    private var nextSample = 0
    private var receivedCount = 0
    private var stopped = false

    /**
     * Call only from the authorized PTT pump. Each returned frame belongs to
     * the caller, which must discard it if authorization closes before send.
     */
    @Synchronized
    fun nextFrame(): ShortArray? {
        if (stopped || nextSample == outgoing.size) return null

        val end = minOf(outgoing.size, nextSample + FRAME_SAMPLES)
        val frame = ShortArray(FRAME_SAMPLES)
        outgoing.copyInto(frame, startIndex = nextSample, endIndex = end)
        outgoing.fill(0, fromIndex = nextSample, toIndex = end)
        nextSample = end
        return frame
    }

    /**
     * Record one inbound tick. Null marks a lost or silent slot. PCM is
     * borrowed for this call only. False means the run has been stopped.
     */
    @Synchronized
    fun receiveTick(frame: ShortArray?): Boolean {
        if (stopped) return false
        if (receivedCount == receiveTickLimit || (frame != null && frame.size != FRAME_SAMPLES)) {
            close()
            return false
        }

        var power = 0.0
        if (frame != null) {
            for (sample in frame) {
                val value = sample.toDouble()
                power += value * value
            }
        }
        receivedLevels[receivedCount++] = sqrt(power / FRAME_SAMPLES)
        return true
    }

    /** Score only a complete receive window against phrase two, then dispose of the run. */
    @Synchronized
    fun finish(): Boolean {
        if (stopped) return false
        try {
            if (receivedCount != receiveTickLimit) return false
            if (receivedLevels.count { it >= ACTIVE_RMS } < 3) return false
            val receivedNorm = norm(receivedLevels)
            val score = similarity(phraseTwoLevels, receivedNorm)
            return score >= MIN_SCORE &&
                score >= similarity(phraseOneLevels, receivedNorm) + MIN_MARGIN
        } finally {
            close()
        }
    }

    @Synchronized
    override fun close() {
        if (stopped) return
        stopped = true
        outgoing.fill(0)
        phraseOneLevels.fill(0.0)
        phraseTwoLevels.fill(0.0)
        receivedLevels.fill(0.0)
    }

    // Match generated.rs: keep both full norms even when delay reduces the overlap.
    private fun similarity(reference: DoubleArray, receivedNorm: Double): Double {
        val divisor = norm(reference) * receivedNorm
        if (divisor == 0.0) return 0.0

        var best = 0.0
        for (delay in 0..MAX_ALIGNMENT_TICKS) {
            var dot = 0.0
            val overlap = minOf(reference.size, receivedCount - delay)
            for (index in 0 until overlap) {
                dot += reference[index] * receivedLevels[index + delay]
            }
            best = maxOf(best, dot / divisor)
        }
        return best
    }

    companion object {
        const val FRAME_SAMPLES = 960
        private const val BYTES_PER_SAMPLE = 2
        private const val LENGTH_BYTES = 4
        private const val MIN_PHRASE_BYTES = 48_000
        private const val MAX_PHRASE_BYTES = 960_000
        private const val MAX_ALIGNMENT_TICKS = 10
        private const val ACTIVE_RMS = 100.0
        private const val MIN_SCORE = 0.85
        private const val MIN_MARGIN = 0.10

        /**
         * Take ownership of disposable speech.ps1 output during staging.
         * Each of the two records is a little-endian length followed by signed
         * 16-bit mono PCM at 48 kHz. Always wipe the supplied array.
         */
        fun fromStagedPair(ownedPair: ByteArray): LabSpeech? {
            try {
                val firstSize = phraseSize(ownedPair, 0) ?: return null
                val secondHeader = LENGTH_BYTES + firstSize
                val secondSize = phraseSize(ownedPair, secondHeader) ?: return null
                val secondStart = secondHeader + LENGTH_BYTES
                if (ownedPair.size - secondStart != secondSize) return null

                val outgoing = ShortArray(firstSize / BYTES_PER_SAMPLE)
                val phraseOneLevels = decodeLevels(ownedPair, LENGTH_BYTES, firstSize, outgoing)
                val phraseTwoLevels = decodeLevels(ownedPair, secondStart, secondSize)
                return LabSpeech(outgoing, phraseOneLevels, phraseTwoLevels)
            } finally {
                ownedPair.fill(0)
            }
        }

        private fun phraseSize(bytes: ByteArray, header: Int): Int? {
            val remaining = bytes.size - header - LENGTH_BYTES
            if (remaining < 0) return null

            var size = 0
            for (index in 0 until LENGTH_BYTES) {
                size = size or ((bytes[header + index].toInt() and 0xff) shl (8 * index))
            }
            if (size !in MIN_PHRASE_BYTES..MAX_PHRASE_BYTES ||
                size % BYTES_PER_SAMPLE != 0 || size > remaining
            ) {
                return null
            }
            return size
        }

        private fun decodeLevels(
            bytes: ByteArray,
            start: Int,
            size: Int,
            outgoing: ShortArray? = null,
        ): DoubleArray {
            val sampleCount = size / BYTES_PER_SAMPLE
            return DoubleArray((sampleCount + FRAME_SAMPLES - 1) / FRAME_SAMPLES) { frame ->
                val first = frame * FRAME_SAMPLES
                val end = minOf(first + FRAME_SAMPLES, sampleCount)
                var power = 0.0
                for (index in first until end) {
                    val offset = start + index * BYTES_PER_SAMPLE
                    val low = bytes[offset].toInt() and 0xff
                    val high = bytes[offset + 1].toInt() shl 8
                    val sample = (low or high).toShort()
                    outgoing?.set(index, sample)
                    val value = sample.toDouble()
                    power += value * value
                }
                // Missing samples in the last frame are zero, as in generated.rs.
                sqrt(power / FRAME_SAMPLES)
            }
        }

        private fun norm(levels: DoubleArray): Double = sqrt(levels.sumOf { it * it })
    }
}
