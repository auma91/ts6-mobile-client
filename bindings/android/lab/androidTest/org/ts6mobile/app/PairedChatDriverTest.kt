package org.ts6mobile.app

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class PairedChatDriverTest {
    @Test
    fun cancellationFencesBeforePostingToMain() {
        val calls = mutableListOf<String>()
        val close = closePairedProjection({ calls.add("post"); it.run(); true }, 0L,
            { calls.add("projection") }, { calls.add("fence") }, cancelled = true)
        assertFalse(close.usedFallback)
        assertEquals(listOf("fence", "post", "projection"), calls)
    }

    @Test
    fun queuedSendRechecksFinishDeadlineAndCancellationOnDispatch() {
        val parent = InstrumentationRegistry.getInstrumentation().targetContext.noBackupFilesDir.toPath()
        val fixture = Files.createTempDirectory(parent, "dispatch-")
        val root = Files.createDirectory(fixture.resolve("paired-chat"))
        val files = PairedChatFiles(fixture, Long.MAX_VALUE)
        val calls = mutableListOf<String>()
        val owner = object : ChannelTextPort {
            override fun takeChannel(): String? = null
            override fun sendChannel(text: String) = calls.add(text)
        }
        val driver = Thread.currentThread()
        val dispatch = PairedDispatch(owner, files, Long.MAX_VALUE, driver)
        try {
            assertFalse(PairedDispatch(owner, files, 0L, driver).sendChannel("expired"))
            files.requireNoEarlyFinish()
            val finish = Files.createFile(root.resolve("finish"))
            assertFalse(dispatch.sendChannel("early"))
            Files.delete(finish)
            assertTrue(dispatch.sendChannel("current"))
            files.cancel()
            assertFalse(dispatch.sendChannel("cancelled"))
            assertEquals(listOf("current"), calls)
        } finally {
            assertTrue(files.cleanup())
            Files.delete(fixture)
        }
    }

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
}
