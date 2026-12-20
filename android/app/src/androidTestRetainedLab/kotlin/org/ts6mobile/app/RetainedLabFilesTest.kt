package org.ts6mobile.app

import android.os.Bundle
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.Path
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.AssumptionViolatedException
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class RetainedLabFilesTest {
    @Test
    fun exactSelectorAndValidNonceAllowRetainedLabMethod() {
        val nonce = "0123456789abcdef".repeat(2)
        val result = runCatching {
            assumeRetainedLabRunSelected(labArguments("org.ts6mobile.app.RetainedLabTest#mutedReconnect", nonce))
        }
        assertTrue("Exact method selector and valid nonce should pass the assumption", result.getOrNull() == nonce)
    }

    @Test
    fun unfilteredAndMalformedSelectorsSkipRetainedLabMethod() {
        val className = "org.ts6mobile.app.RetainedLabTest"
        val exact = "$className#mutedReconnect"
        val nonce = "a".repeat(32)
        val rejected = listOf(null, "", className, "$className#otherMethod", " $exact", "$exact ", "$exact,$exact", "$exact*")
        for (selector in rejected) {
            assertThrows(AssumptionViolatedException::class.java) {
                assumeRetainedLabRunSelected(labArguments(selector, nonce))
            }
        }
    }

    @Test
    fun exactSelectorStillSkipsMissingAndMalformedNonces() {
        val selector = "org.ts6mobile.app.RetainedLabTest#mutedReconnect"
        val valid = "a".repeat(32)
        val invalid = listOf(null, "", "A".repeat(32), "\uFF41".repeat(32), valid.dropLast(1), "${valid}0", "$valid\n")
        for (nonce in invalid) {
            assertThrows(AssumptionViolatedException::class.java) {
                assumeRetainedLabRunSelected(labArguments(selector, nonce))
            }
        }
    }

    @Test
    fun freshNoncesHaveIndependentInputsAndCleanup() = fixture { root ->
        val firstNonce = "a".repeat(32)
        val secondNonce = "b".repeat(32)
        val firstRun = Files.createDirectory(root.resolve("retained-$firstNonce"))
        val secondRun = Files.createDirectory(root.resolve("retained-$secondNonce"))
        val firstBytes = record("first run")
        val secondBytes = record("second run")
        val first = Files.write(firstRun.resolve("retained-first.bin"), firstBytes)
        val firstRejoin = Files.write(firstRun.resolve("retained-rejoin.bin"), firstBytes)
        val second = Files.write(secondRun.resolve("retained-first.bin"), secondBytes)
        val secondRejoin = Files.write(secondRun.resolve("retained-rejoin.bin"), secondBytes)

        checkNotNull(RetainedLabFiles.claim(root, secondNonce)).use { secondSupplier ->
            checkNotNull(RetainedLabFiles.claim(root, firstNonce)).use { firstSupplier ->
                assertRecord(firstBytes, firstSupplier.takeRecord())
            }
            assertGone(first, firstRejoin)
            assertTrue(Files.notExists(firstRun, NOFOLLOW_LINKS))
            assertRecord(secondBytes, secondSupplier.takeRecord())
            assertRecord(secondBytes, secondSupplier.takeRecord())
        }
        assertGone(second, secondRejoin)
        assertTrue(Files.notExists(secondRun, NOFOLLOW_LINKS))
    }

    @Test
    fun freshSupplierCannotReplayAClaimBeforeOrAfterCleanup() = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        val initial = record("initial")
        val replacement = record("replacement")
        val first = Files.write(run.resolve("retained-first.bin"), initial)
        val rejoin = Files.write(run.resolve("retained-rejoin.bin"), initial)

        val owner = checkNotNull(RetainedLabFiles.claim(root, nonce))
        owner.use {
            assertNull(RetainedLabFiles.claim(root, nonce))
            assertTrue(Files.exists(first) && Files.exists(rejoin))
            assertRecord(initial, owner.takeRecord())
            assertNull(RetainedLabFiles.claim(root, nonce))
            assertTrue(Files.exists(rejoin))

            Files.write(first, replacement)
            Files.write(rejoin, replacement)
            assertNull(RetainedLabFiles.claim(root, nonce))
            assertTrue(Files.readAllBytes(first).contentEquals(replacement))
            assertTrue(Files.readAllBytes(rejoin).contentEquals(replacement))
        }
        assertGone(first, rejoin)
        assertTrue(Files.notExists(run, NOFOLLOW_LINKS))

        Files.createDirectory(run)
        Files.write(first, replacement)
        Files.write(rejoin, replacement)
        assertNull(RetainedLabFiles.claim(root, nonce))
        owner.close()
        assertTrue(Files.exists(first) && Files.exists(rejoin))
    }

    @Test
    fun interruptionImmediatelyAfterClaimCleansOwnedRunAndKeepsReservation() = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        Files.write(run.resolve("retained-first.bin"), record("first"))
        Files.write(run.resolve("retained-rejoin.bin"), record("rejoin"))
        val marker = root.resolve(".retained-$nonce.claimed")
        try {
            assertNull(RetainedLabFiles.claim(root, nonce) {
                if (Files.exists(marker, NOFOLLOW_LINKS)) Thread.currentThread().interrupt()
                Thread.currentThread().isInterrupted
            })
            assertTrue(Thread.currentThread().isInterrupted)
        } finally {
            Thread.interrupted()
        }
        assertTrue(Files.notExists(run, NOFOLLOW_LINKS))
        assertTrue(Files.isRegularFile(marker, NOFOLLOW_LINKS) && Files.size(marker) == 0L)
        Files.createDirectory(run)
        assertNull(RetainedLabFiles.claim(root, nonce))
    }

    @Test
    fun cleanupDiscardsOwnedInputsWithoutRecursingIntoOtherEntries() = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        val first = Files.write(run.resolve("retained-first.bin"), record("first"))
        val rejoin = Files.write(run.resolve("retained-rejoin.bin"), record("rejoin"))
        val other = Files.createDirectory(run.resolve("unrelated"))
        val nested = Files.createFile(other.resolve("keep"))
        val owner = checkNotNull(RetainedLabFiles.claim(root, nonce))
        val failure = assertThrows(IllegalStateException::class.java) { owner.close() }
        assertTrue(failure.message == "Retained lab input cleanup failed")
        assertGone(first, rejoin)
        assertTrue(Files.exists(nested))
        Files.delete(nested)
        Files.delete(other)
        owner.close()
        assertTrue(Files.notExists(run, NOFOLLOW_LINKS))
    }

    @Test
    fun replacedRunDirectoryCannotBeReclaimedOrCleanedByOldOwner() = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        val replacement = record("new directory")
        checkNotNull(RetainedLabFiles.claim(root, nonce)).use { owner ->
            Files.move(run, root.resolve("previous-run"))
            Files.createDirectory(run)
            Files.write(run.resolve("retained-first.bin"), replacement)
            Files.write(run.resolve("retained-rejoin.bin"), replacement)
            assertNull(RetainedLabFiles.claim(root, nonce))
            assertNull(owner.takeRecord())
        }
        assertTrue(Files.readAllBytes(run.resolve("retained-first.bin")).contentEquals(replacement))
        assertTrue(Files.readAllBytes(run.resolve("retained-rejoin.bin")).contentEquals(replacement))
    }

    @Test
    fun rejectsMissingMalformedAndTraversalNoncesWithoutFallback() = fixture { root ->
        val nonce = "a".repeat(32)
        val raw = record("legacy input")
        val legacy = Files.write(root.resolve("retained-first.bin"), raw)
        assertNull(RetainedLabFiles.claim(root, null))
        assertNull(RetainedLabFiles.claim(root, nonce))

        val malformed = listOf("", nonce.dropLast(1), "${nonce}0", "A".repeat(32), "\uFF41".repeat(32), "$nonce\n")
        for (token in malformed) {
            Files.createDirectory(root.resolve("retained-$token"))
            assertNull(RetainedLabFiles.claim(root, token))
        }

        val traversalTarget = "b".repeat(27)
        Files.createDirectory(root.resolve("retained-a"))
        Files.createDirectory(root.resolve(traversalTarget))
        assertNull(RetainedLabFiles.claim(root, "a/../$traversalTarget"))
        assertTrue(Files.readAllBytes(legacy).contentEquals(raw))
    }

    @Test
    fun rejectsSymlinkRootAndRunDirectoryBeforeClaiming() = fixture { root ->
        val nonce = "a".repeat(32)
        val noBackup = Files.createDirectory(root.resolve("private"))
        val outside = Files.createDirectory(root.resolve("outside"))
        val raw = record("outside")
        val target = Files.write(outside.resolve("retained-first.bin"), raw)
        val run = Files.createSymbolicLink(noBackup.resolve("retained-$nonce"), outside)
        assertNull(RetainedLabFiles.claim(noBackup, nonce))
        assertTrue(Files.isSymbolicLink(run))
        assertTrue(Files.readAllBytes(target).contentEquals(raw))

        Files.delete(run)
        Files.createDirectory(run)
        val linkedRoot = Files.createSymbolicLink(root.resolve("linked-root"), noBackup)
        assertNull(RetainedLabFiles.claim(linkedRoot, nonce))
        checkNotNull(RetainedLabFiles.claim(noBackup, nonce)).close()
    }

    @Test
    fun existingClaimSymlinkBlocksClaimWithoutFollowingIt() = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        val first = Files.write(run.resolve("retained-first.bin"), record("first"))
        val target = root.resolve("missing-marker-target")
        val claim = Files.createSymbolicLink(root.resolve(".retained-$nonce.claimed"), target)

        assertNull(RetainedLabFiles.claim(root, nonce))
        assertTrue(Files.isSymbolicLink(claim))
        assertTrue(Files.notExists(target, NOFOLLOW_LINKS) && Files.exists(first))
    }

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
    fun missingFirstDiscardsRejoinAndRetiresSupplier() = fixture { root ->
        val first = root.resolve("retained-first.bin")
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            assertNull(files.takeRecord())
            assertGone(first, rejoin)
            Files.write(first, record("late"))
            assertNull(files.takeRecord())
        }
        assertGone(first, rejoin)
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
    fun closeBeforeDemandCleansBothAndPreventsLaterConsumption() = fixture { root ->
        val first = Files.write(root.resolve("retained-first.bin"), record("first"))
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            files.close()
            assertGone(first, rejoin)
            Files.write(first, record("late"))
            assertNull(files.takeRecord())
        }
        assertGone(first, rejoin)
    }

    private fun labArguments(selector: String?, nonce: String?) = Bundle().apply {
        if (selector != null) putString("class", selector)
        if (nonce != null) putString("ts6RetainedRun", nonce)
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
