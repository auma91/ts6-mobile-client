package org.ts6mobile.app

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.ts6mobile.app.RetainedLabFiles.InputOperation

@RunWith(AndroidJUnit4::class)
class RetainedLabFilesTest {
    @Test
    fun consumesInOrderOnDemandAndNeverReplays() = fixture { root ->
        val first = root.resolve("retained-first.bin")
        val rejoin = root.resolve("retained-rejoin.bin")
        val initial = record("first")
        val next = record("rejoin").copyOf(1280)
        Files.write(first, initial)
        Files.write(rejoin, next)
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            assertTrue(Files.exists(first) && Files.exists(rejoin))
            assertRecord(initial, files.takeRecord())
            assertTrue(Files.notExists(first) && Files.exists(rejoin))
            Files.write(first, initial)
            assertRecord(next, files.takeRecord())
            assertTrue(Files.notExists(rejoin))
            Files.write(rejoin, next)
            assertNull(files.takeRecord())
        }
        assertGone(first, rejoin)
    }

    @Test
    fun cancellationBeforeEitherDemandRetiresClaimAndCleansBothSlots() {
        for (consumeFirst in listOf(false, true)) {
            fixture { root ->
                val nonce = "a".repeat(32)
                val run = Files.createDirectory(root.resolve("retained-$nonce"))
                val marker = root.resolve(".retained-$nonce.claimed")
                val initial = record("first")
                val next = record("rejoin")
                val first = Files.write(run.resolve("retained-first.bin"), initial)
                val rejoin = Files.write(run.resolve("retained-rejoin.bin"), next)
                var cancelled = false
                checkNotNull(RetainedLabFiles.claim(
                    root,
                    nonce,
                    beforeOperation = { if (cancelled) assertEquals(InputOperation.CLEANUP, it) },
                    cancelled = { cancelled },
                )).use { owner ->
                    if (consumeFirst) {
                        assertRecord(initial, owner.takeRecord())
                        Files.write(first, initial)
                    }
                    cancelled = true
                    assertNull(owner.takeRecord())
                    assertGone(first, rejoin)
                    assertTrue(Files.isDirectory(run, NOFOLLOW_LINKS))
                    assertTrue(Files.isRegularFile(marker, NOFOLLOW_LINKS) && Files.size(marker) == 0L)

                    cancelled = false
                    Files.write(rejoin, next)
                    assertNull(owner.takeRecord())
                    assertTrue(Files.exists(rejoin, NOFOLLOW_LINKS))
                }
            }
        }
    }

    @Test
    fun cancellationOnEitherSideOfConsumptionUnlinkPreventsTransfer() {
        for (cancelBeforeUnlink in listOf(true, false)) {
            fixture { root ->
                val nonce = "a".repeat(32)
                val run = Files.createDirectory(root.resolve("retained-$nonce"))
                val first = Files.write(run.resolve("retained-first.bin"), record("first"))
                val rejoin = Files.write(run.resolve("retained-rejoin.bin"), record("rejoin"))
                var consuming = false
                var firstPresentAtCleanup: Boolean? = null
                checkNotNull(RetainedLabFiles.claim(
                    root,
                    nonce,
                    beforeOperation = { operation ->
                        if (operation == InputOperation.CONSUME) consuming = true
                        if (operation == InputOperation.CLEANUP && firstPresentAtCleanup == null) {
                            firstPresentAtCleanup = Files.exists(first, NOFOLLOW_LINKS)
                        }
                    },
                    cancelled = { if (cancelBeforeUnlink) consuming else Files.notExists(first, NOFOLLOW_LINKS) },
                )).use { owner ->
                    assertNull(owner.takeRecord())
                    assertEquals(cancelBeforeUnlink, firstPresentAtCleanup)
                    assertGone(first, rejoin)
                }
            }
        }
    }

    @Test
    fun missingFirstDiscardsRejoinAndRetiresSupplier() = fixture { root ->
        val first = root.resolve("retained-first.bin")
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            assertNull(files.takeRecord())
            assertGone(first, rejoin)
            Files.write(first, record("late"))
            assertNull(files.takeRecord())
        }
        assertTrue(Files.exists(first, NOFOLLOW_LINKS))
        assertTrue(Files.notExists(rejoin, NOFOLLOW_LINKS))
    }

    @Test
    fun missingRejoinDiscardsARecreatedFirst() = fixture { root ->
        val initial = record("first")
        val first = Files.write(root.resolve("retained-first.bin"), initial)
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            assertRecord(initial, files.takeRecord())
            Files.delete(rejoin)
            Files.write(first, initial)
            assertNull(files.takeRecord())
            assertGone(first, rejoin)
        }
    }

    @Test
    fun rejectsInvalidLengthsAndFramingAndCleansBothFiles() = fixture { root ->
        val first = root.resolve("retained-first.bin")
        val rejoin = root.resolve("retained-rejoin.bin")
        val valid = record("sample")
        val invalid = listOf(
            ByteArray(0),
            valid.copyOf(1),
            "emulator-host-only-v1\nmuted-native-owner-v1\n".encodeToByteArray(),
            valid.copyOf(1281),
            valid.copyOf().also { it[0] = 'X'.code.toByte() },
            valid.copyOf().also { it["emulator-host-only-v1\n".length] = 'X'.code.toByte() },
            "emulator-host-only-v1\r\nmuted-native-owner-v1\nsample\n1\n9987\nfixture".encodeToByteArray(),
        )
        for (bytes in invalid) {
            Files.write(first, bytes)
            Files.write(rejoin, valid)
            RetainedLabFiles.forSyntheticFixture(root).use { files ->
                assertNull(files.takeRecord())
                assertGone(first, rejoin)
            }
        }
    }

    @Test
    fun rejectsDirectoryInputAndDiscardsRejoin() = fixture { root ->
        val first = Files.createDirectory(root.resolve("retained-first.bin"))
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            assertNull(files.takeRecord())
            assertGone(first, rejoin)
        }
    }

    @Test
    fun removesInputSymlinkWithoutTouchingItsTarget() = fixture { root ->
        val valid = record("outside")
        val target = Files.write(root.resolve("unrelated"), valid)
        val first = Files.createSymbolicLink(root.resolve("retained-first.bin"), target)
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            assertNull(files.takeRecord())
            assertGone(first, rejoin)
        }
        assertTrue(Files.readAllBytes(target).contentEquals(valid))
    }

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

    @Test
    fun refusesSymlinkDirectoryForReadAndCleanup() = fixture { root ->
        val outside = Files.createDirectory(root.resolve("outside"))
        val initial = record("first")
        val next = record("rejoin")
        val first = Files.write(outside.resolve("retained-first.bin"), initial)
        val rejoin = Files.write(outside.resolve("retained-rejoin.bin"), next)
        val link = Files.createSymbolicLink(root.resolve("linked-input-directory"), outside)
        RetainedLabFiles.forSyntheticFixture(link).use { files -> assertNull(files.takeRecord()) }
        assertTrue(Files.isSymbolicLink(link))
        assertTrue(Files.readAllBytes(first).contentEquals(initial))
        assertTrue(Files.readAllBytes(rejoin).contentEquals(next))
    }

    @Test
    fun interruptedDemandCleansBothAndPreservesInterrupt() = fixture { root ->
        val first = Files.write(root.resolve("retained-first.bin"), record("first"))
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            Thread.currentThread().interrupt()
            try {
                assertNull(files.takeRecord())
                assertTrue(Thread.currentThread().isInterrupted)
            } finally {
                Thread.interrupted()
            }
            assertGone(first, rejoin)
        }
    }

    @Test
    fun closeCleansBothAndPreservesFirstCallbackFailure() = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        val marker = root.resolve(".retained-$nonce.claimed")
        val first = Files.write(run.resolve("retained-first.bin"), record("first"))
        val rejoin = Files.write(run.resolve("retained-rejoin.bin"), record("rejoin"))
        val firstFailure = IllegalStateException("first cleanup callback")
        val laterFailure = IllegalStateException("later cleanup callback")
        var callbacks = 0
        checkNotNull(RetainedLabFiles.claim(root, nonce, beforeOperation = {
            assertEquals(InputOperation.CLEANUP, it)
            throw if (++callbacks == 1) firstFailure else laterFailure
        })).use { owner ->
            val failure = assertThrows(IllegalStateException::class.java) { owner.close() }
            assertTrue(failure === firstFailure)
            assertEquals(listOf(laterFailure), failure.suppressed.toList())
        }
        assertEquals(2, callbacks)
        assertGone(first, rejoin)
        assertTrue(Files.isRegularFile(marker, NOFOLLOW_LINKS) && Files.size(marker) == 0L)
    }

    @Test
    fun closeReportsNonemptySlotAndStillDeletesOtherRecord() = fixture { root ->
        val first = Files.createDirectory(root.resolve("retained-first.bin"))
        val unrelated = record("unrelated")
        val child = Files.write(first.resolve("unrelated"), unrelated)
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            val failure = assertThrows(IllegalStateException::class.java) { files.close() }
            assertEquals("Retained lab input cleanup failed", failure.message)
            assertNull(failure.cause)
        }
        assertTrue(Files.isDirectory(first, NOFOLLOW_LINKS))
        assertTrue(Files.readAllBytes(child).contentEquals(unrelated))
        assertTrue(Files.notExists(rejoin, NOFOLLOW_LINKS))
    }

    @Test
    fun closeBeforeDemandCleansBothAndPreventsLaterConsumption() = fixture { root ->
        val first = Files.write(root.resolve("retained-first.bin"), record("first"))
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            files.close()
            assertGone(first, rejoin)
            Files.write(first, record("late"))
            assertNull(files.takeRecord())
        }
        assertTrue(Files.exists(first, NOFOLLOW_LINKS))
        assertTrue(Files.notExists(rejoin, NOFOLLOW_LINKS))
    }

    private fun record(label: String) = "emulator-host-only-v1\nmuted-native-owner-v1\n$label\n1\n9987\nfixture"
        .encodeToByteArray()

    private fun assertRecord(expected: ByteArray, actual: ByteArray?) {
        val bytes = checkNotNull(actual)
        try {
            assertTrue(bytes.contentEquals(expected))
        } finally {
            bytes.fill(0)
        }
    }

    private fun assertGone(first: Path, rejoin: Path) {
        assertTrue(Files.notExists(first, NOFOLLOW_LINKS))
        assertTrue(Files.notExists(rejoin, NOFOLLOW_LINKS))
    }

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
