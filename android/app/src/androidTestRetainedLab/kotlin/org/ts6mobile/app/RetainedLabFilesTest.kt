package org.ts6mobile.app

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class RetainedLabFilesTest {
    @Test
    fun closeInCallbackRejectsDeletion() = fixture { root ->
        val directory = Files.createDirectory(root.resolve("run"))
        val otherDirectory = Files.createDirectory(root.resolve("other"))
        val name = "entry"
        val originalBytes = record("original")
        val otherBytes = record("other")
        val original = Files.write(directory.resolve(name), originalBytes)
        val other = Files.write(otherDirectory.resolve(name), otherBytes)

        checkNotNull(PinnedLabDirectory.pin(directory)).use { pinned ->
            var otherPin: PinnedLabDirectory? = null
            try {
                assertThrows(IllegalStateException::class.java) {
                    pinned.deleteIfExists(name) {
                        pinned.close()
                        otherPin = PinnedLabDirectory.pin(otherDirectory)
                    }
                }
                assertNotNull(otherPin)
            } finally {
                otherPin?.close()
            }
        }
        assertTrue(Files.readAllBytes(original).contentEquals(originalBytes))
        assertTrue(Files.readAllBytes(other).contentEquals(otherBytes))
    }

    @Test
    fun siblingRenameAndUnlinkStayInsidePinnedDirectory() = fixture { root ->
        val directory = Files.createDirectory(root.resolve("run"))
        val content = record("source")
        val source = Files.write(directory.resolve("source"), content)
        val destination = Files.write(directory.resolve("destination"), record("old destination"))
        val unrelatedBytes = record("unrelated")
        val unrelated = Files.write(root.resolve("unrelated"), unrelatedBytes)

        checkNotNull(PinnedLabDirectory.pin(directory)).use { pinned ->
            assertThrows(IllegalArgumentException::class.java) { pinned.rename("../unrelated", "destination") }
            assertThrows(IllegalArgumentException::class.java) { pinned.rename("source", "../unrelated") }
            pinned.rename("source", "destination")
            assertTrue(Files.notExists(source, NOFOLLOW_LINKS))
            assertTrue(Files.readAllBytes(destination).contentEquals(content))
            assertTrue(pinned.deleteIfExists("destination"))
            assertTrue(Files.notExists(destination, NOFOLLOW_LINKS))
        }
        assertTrue(Files.readAllBytes(unrelated).contentEquals(unrelatedBytes))
    }

    private fun record(label: String) = "emulator-host-only-v1\nmuted-native-owner-v1\n$label\n1\n9987\nfixture"
        .encodeToByteArray()

    private fun fixture(check: (Path) -> Unit) {
        val cache = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir.toPath()
        val root = Files.createTempDirectory(cache, "retained-lab-fixture-")
        try {
            check(root)
        } finally {
            Files.walk(root).use { paths ->
                paths.sorted(Comparator.reverseOrder()).forEach { Files.deleteIfExists(it) }
            }
        }
    }
}
