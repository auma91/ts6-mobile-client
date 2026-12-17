package org.ts6mobile.app

import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test

class BufferedPlaybackSinkTest {
    @Test
    fun retiringPlaybackClearsTheBufferAndFencesLateFrames() {
        val sink = BufferedPlaybackSink()
        val frame = ShortArray(960) { 1 }
        sink.offer(0, frame)
        sink.flush(1)
        assertNull(sink.take())
        sink.offer(0, frame)
        sink.offer(2, frame)
        assertNull(sink.take())
    }

    @Test
    fun anOlderFlushCannotDiscardOrReplaceNewPlayback() {
        val sink = BufferedPlaybackSink()
        val latest = ShortArray(960) { 2 }
        sink.flush(2)
        sink.offer(2, latest)
        sink.flush(1)
        sink.flush(2)
        sink.offer(1, ShortArray(960))
        assertSame(latest, sink.take())
        assertNull(sink.take())
    }
}
