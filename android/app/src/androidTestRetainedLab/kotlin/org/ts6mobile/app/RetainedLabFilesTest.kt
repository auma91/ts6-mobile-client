package org.ts6mobile.app

import android.os.Bundle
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
import org.junit.AssumptionViolatedException
import org.junit.Test
import org.junit.runner.RunWith
import org.ts6mobile.app.RetainedLabFiles.InputOperation
import org.ts6mobile.app.RetainedLabFiles.LinkCountCheck

private const val FixtureFrame = "emulator-host-only-v1\nmuted-native-owner-v1\n"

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
            assertTrue(Files.isDirectory(firstRun, NOFOLLOW_LINKS))
            assertRecord(secondBytes, secondSupplier.takeRecord())
            assertRecord(secondBytes, secondSupplier.takeRecord())
        }
        assertGone(second, secondRejoin)
        assertTrue(Files.isDirectory(secondRun, NOFOLLOW_LINKS))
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
        assertTrue(Files.isDirectory(run, NOFOLLOW_LINKS))

        Files.delete(run)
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
        val first = Files.write(run.resolve("retained-first.bin"), record("first"))
        val rejoin = Files.write(run.resolve("retained-rejoin.bin"), record("rejoin"))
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
        assertGone(first, rejoin)
        assertTrue(Files.isDirectory(run, NOFOLLOW_LINKS))
        assertTrue(Files.isRegularFile(marker, NOFOLLOW_LINKS) && Files.size(marker) == 0L)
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
        checkNotNull(RetainedLabFiles.claim(root, nonce)).close()
        assertGone(first, rejoin)
        assertTrue(Files.exists(nested))
        assertTrue(Files.isDirectory(run, NOFOLLOW_LINKS))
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
    fun consumptionUnlinksOnlyFromThePinnedRunAfterTheRunNameIsReplaced() = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        val moved = root.resolve("previous-run")
        val original = record("original")
        val replacement = record("replacement")
        val names = listOf("retained-first.bin", "retained-rejoin.bin", "unrelated")
        names.forEach { Files.write(run.resolve(it), original) }

        var swapped = false
        var checkedUnlink = false
        checkNotNull(RetainedLabFiles.claim(root, nonce, beforeOperation = { operation ->
            if (operation == InputOperation.CONSUME) {
                Files.move(run, moved)
                Files.createDirectory(run)
                names.forEach { Files.write(run.resolve(it), replacement) }
                swapped = true
            }
            if (operation == InputOperation.CLEANUP && swapped && !checkedUnlink) {
                assertTrue(Files.notExists(moved.resolve(names[0]), NOFOLLOW_LINKS))
                assertTrue(Files.exists(moved.resolve(names[1]), NOFOLLOW_LINKS))
                checkedUnlink = true
            }
        })).use { owner -> assertNull(owner.takeRecord()) }

        assertTrue(swapped && checkedUnlink)
        assertGone(moved.resolve(names[0]), moved.resolve(names[1]))
        assertTrue(Files.readAllBytes(moved.resolve("unrelated")).contentEquals(original))
        names.forEach { assertTrue(Files.readAllBytes(run.resolve(it)).contentEquals(replacement)) }
    }

    @Test
    fun cleanupUnlinksOnlyFromThePinnedRunAfterTheRootNameIsReplaced() = fixture { root ->
        val nonce = "a".repeat(32)
        val noBackup = Files.createDirectory(root.resolve("backup"))
        val moved = root.resolve("previous-backup")
        val run = Files.createDirectory(noBackup.resolve("retained-$nonce"))
        val original = record("original")
        val replacement = record("replacement")
        val names = listOf("retained-first.bin", "retained-rejoin.bin", "unrelated")
        names.forEach { Files.write(run.resolve(it), original) }

        var swapped = false
        checkNotNull(RetainedLabFiles.claim(noBackup, nonce, beforeOperation = { operation ->
            if (operation == InputOperation.CLEANUP && !swapped) {
                Files.move(noBackup, moved)
                Files.createDirectory(noBackup)
                Files.createDirectory(run)
                names.forEach { Files.write(run.resolve(it), replacement) }
                swapped = true
            }
        })).close()

        assertTrue(swapped)
        val originalRun = moved.resolve(run.fileName)
        assertGone(originalRun.resolve(names[0]), originalRun.resolve(names[1]))
        assertTrue(Files.readAllBytes(originalRun.resolve("unrelated")).contentEquals(original))
        names.forEach { assertTrue(Files.readAllBytes(run.resolve(it)).contentEquals(replacement)) }
        val markerName = ".retained-$nonce.claimed"
        assertTrue(Files.isRegularFile(moved.resolve(markerName), NOFOLLOW_LINKS))
        assertTrue(Files.notExists(noBackup.resolve(markerName), NOFOLLOW_LINKS))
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
        val next = record("first", password = "rejoin").copyOf(1280)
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
    fun acceptsSameDestinationWithDifferentPasswordSuffixes() = fixture { root ->
        val initial = record("synthetic", password = "")
        val next = record("synthetic", password = "changed\nfixture")
        val first = Files.write(root.resolve("retained-first.bin"), initial)
        val rejoin = Files.write(root.resolve("retained-rejoin.bin"), next)

        RetainedLabFiles.forSyntheticFixture(root).use { files ->
            assertRecord(initial, files.takeRecord())
            assertRecord(next, files.takeRecord())
            assertGone(first, rejoin)
            assertNull(files.takeRecord())
        }
    }

    @Test
    fun rejectsEachDestinationMismatchBeforeConsumingRejoin() {
        assertRejectedRejoin("server UID", record("other"))
        assertRejectedRejoin("room", record("synthetic", room = 2))
        assertRejectedRejoin("port", record("synthetic", port = 9988))
    }

    @Test
    fun rejectsMalformedOrTruncatedRejoinFraming() {
        val wrongFrame = record("synthetic").also { it[0] = 'X'.code.toByte() }
        assertRejectedRejoin("wrong frame", wrongFrame)
        assertRejectedRejoin("missing room", "${FixtureFrame}synthetic\n".encodeToByteArray())
        assertRejectedRejoin("missing port", "${FixtureFrame}synthetic\n1\n".encodeToByteArray())
        assertRejectedRejoin("missing port LF", "${FixtureFrame}synthetic\n1\n9987".encodeToByteArray())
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
            FixtureFrame.encodeToByteArray(),
            "${FixtureFrame}sample\n1\n9987".encodeToByteArray(),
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
    fun rejectsAnExtraLinkAtEachCheckInEitherInputSlot() = fixture { root ->
        val first = root.resolve("retained-first.bin")
        val rejoin = root.resolve("retained-rejoin.bin")
        val valid = record("synthetic")
        val unrelated = Files.write(root.resolve("unrelated"), valid)
        val checks = listOf(
            LinkCountCheck.ENTRY,
            LinkCountCheck.OPEN,
            LinkCountCheck.BEFORE_UNLINK,
            LinkCountCheck.AFTER_UNLINK,
        )
        for ((index, rejectAt) in checks.withIndex()) {
            for (input in listOf(first, rejoin)) {
                Files.write(first, valid)
                Files.write(rejoin, valid)
                val observed = mutableListOf<LinkCountCheck>()
                val operations = mutableListOf<InputOperation>()
                var inject = false
                RetainedLabFiles.forSyntheticFixture(root, extraLinkAt = { check ->
                    if (inject) observed.add(check)
                    val extraLink = inject && check == rejectAt
                    if (extraLink) {
                        assertEquals(check == LinkCountCheck.AFTER_UNLINK, Files.notExists(input, NOFOLLOW_LINKS))
                    }
                    extraLink
                }) { operation ->
                    if (inject && operation != InputOperation.CLEANUP) operations.add(operation)
                }.use { files ->
                    if (input == rejoin) assertRecord(valid, files.takeRecord())
                    inject = true
                    assertNull(files.takeRecord())
                    assertNull(files.takeRecord())
                }
                val expectedOperations = when (rejectAt) {
                    LinkCountCheck.ENTRY -> emptyList()
                    LinkCountCheck.OPEN, LinkCountCheck.BEFORE_UNLINK -> listOf(InputOperation.OPEN)
                    LinkCountCheck.AFTER_UNLINK -> listOf(InputOperation.OPEN, InputOperation.CONSUME)
                }
                assertEquals("${input.fileName} at $rejectAt", checks.take(index + 1), observed)
                assertEquals("${input.fileName} at $rejectAt", expectedOperations, operations)
                assertGone(first, rejoin)
                assertTrue(Files.readAllBytes(unrelated).contentEquals(valid))
            }
        }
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
    fun demandFailureStaysPrimaryWhenCleanupAlsoFails() {
        for (operation in listOf(InputOperation.OPEN, InputOperation.CONSUME)) {
            fixture { root ->
                val first = Files.write(root.resolve("retained-first.bin"), record("first"))
                val rejoin = Files.write(root.resolve("retained-rejoin.bin"), record("rejoin"))
                val original = IllegalStateException("synthetic demand failure")
                val cleanup = IllegalStateException("synthetic cleanup failure")
                var cleanupCalls = 0
                RetainedLabFiles.forSyntheticFixture(root, beforeOperation = {
                    when (it) {
                        operation -> throw original
                        InputOperation.CLEANUP -> throw if (++cleanupCalls == 1) cleanup else original
                        else -> Unit
                    }
                }).use { files ->
                    val failure = assertThrows(IllegalStateException::class.java) { files.takeRecord() }
                    assertTrue(failure === original)
                    assertEquals(listOf(cleanup), failure.suppressed.toList())
                    assertEquals(2, cleanupCalls)
                    assertGone(first, rejoin)
                }
            }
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
        assertTrue(Files.exists(first, NOFOLLOW_LINKS))
        assertTrue(Files.notExists(rejoin, NOFOLLOW_LINKS))
    }

    private fun labArguments(selector: String?, nonce: String?) = Bundle().apply {
        if (selector != null) putString("class", selector)
        if (nonce != null) putString("ts6RetainedRun", nonce)
    }

    private fun record(serverUid: String, room: Int = 1, port: Int = 9987, password: String = "fixture") =
        "$FixtureFrame$serverUid\n$room\n$port\n$password".encodeToByteArray()

    private fun assertRejectedRejoin(reason: String, invalid: ByteArray) = fixture { root ->
        val nonce = "a".repeat(32)
        val run = Files.createDirectory(root.resolve("retained-$nonce"))
        val valid = record("synthetic")
        val first = Files.write(run.resolve("retained-first.bin"), valid)
        val rejoin = Files.write(run.resolve("retained-rejoin.bin"), invalid)
        var consumed = 0
        checkNotNull(RetainedLabFiles.claim(root, nonce, beforeOperation = {
            if (it == InputOperation.CONSUME) consumed++
        })).use { owner ->
            assertRecord(valid, owner.takeRecord())
            Files.write(first, valid)
            assertNull(reason, owner.takeRecord())
            assertEquals(reason, 1, consumed)
            assertGone(first, rejoin)

            Files.write(first, valid)
            Files.write(rejoin, valid)
            assertNull(owner.takeRecord())
            assertNull(RetainedLabFiles.claim(root, nonce))
            assertTrue(Files.exists(first) && Files.exists(rejoin))
        }
    }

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
