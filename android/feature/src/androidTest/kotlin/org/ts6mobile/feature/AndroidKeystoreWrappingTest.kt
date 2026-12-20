package org.ts6mobile.feature

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.security.KeyStore
import java.util.UUID
import javax.crypto.KeyGenerator
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class AndroidKeystoreWrappingTest {
    @Test
    fun syntheticWrappingChecksScopeAndKeyLifetime() {
        val plaintext = byteArrayOf(0x11, 0x26, 0x00, 0x42, 0x7F)
        val scope = AndroidKeystoreWrapping.Scope(serverId = ULong.MAX_VALUE, profileId = 1uL)
        val alias = fixtureAlias()
        val wrapping = AndroidKeystoreWrapping(alias)
        assertCannotWrapMissingKey(wrapping, scope, plaintext, alias)

        val sealed = withFixtureKey(alias) {
            val firstSeal = wrapping.wrap(scope, plaintext)
            val secondSeal = wrapping.wrap(scope, plaintext)
            assertEquals(12, firstSeal.iv.size)
            assertEquals(plaintext.size + 16, firstSeal.ciphertext.size)
            assertFalse("Provider reused the fixture IV.", firstSeal.iv.contentEquals(secondSeal.iv))

            val reopened = AndroidKeystoreWrapping(alias)
            var borrowed: ByteArray? = null
            reopened.withUnwrapped(scope, firstSeal) { opened ->
                borrowed = opened
                assertTrue("Synthetic bytes did not round-trip.", plaintext.contentEquals(opened))
            }
            assertTrue("Plaintext remained after use.", checkNotNull(borrowed).all { it == 0.toByte() })
            borrowed = null
            val useFailure = IllegalStateException("Synthetic callback failure.")
            val thrown = assertThrows(IllegalStateException::class.java) {
                reopened.withUnwrapped<Unit>(scope, firstSeal) { opened ->
                    borrowed = opened
                    throw useFailure
                }
            }
            assertSame(useFailure, thrown)
            assertTrue("Plaintext remained after failure.", checkNotNull(borrowed).all { it == 0.toByte() })

            assertRejected(
                "Altered ciphertext authenticated.", reopened,
                AndroidKeystoreWrapping.Wrapped(firstSeal.iv, flippedFirstByte(firstSeal.ciphertext)), scope,
            )
            assertRejected(
                "Altered IV authenticated.", reopened,
                AndroidKeystoreWrapping.Wrapped(flippedFirstByte(firstSeal.iv), firstSeal.ciphertext), scope,
            )
            assertRejected(
                "A different profile authenticated.", reopened, firstSeal,
                AndroidKeystoreWrapping.Scope(serverId = ULong.MAX_VALUE, profileId = 2uL),
            )
            assertRejected(
                "A different server authenticated.", reopened, firstSeal,
                AndroidKeystoreWrapping.Scope(serverId = 3uL, profileId = 1uL),
            )
            assertRejected(
                "Swapped scope authenticated.", reopened, firstSeal,
                AndroidKeystoreWrapping.Scope(serverId = 1uL, profileId = ULong.MAX_VALUE),
            )

            val otherAlias = fixtureAlias()
            withFixtureKey(otherAlias) {
                val other = AndroidKeystoreWrapping(otherAlias)
                assertRejected("A different fixture key authenticated.", other, firstSeal, scope)
            }
            firstSeal
        }

        assertRejected("A deleted alias opened wrapped data.", wrapping, sealed, scope)
        assertCannotWrapMissingKey(wrapping, scope, plaintext, alias)
        withFixtureKey(alias) {
            assertRejected("A new key opened data from the deleted key.", wrapping, sealed, scope)
            val replacementSeal = wrapping.wrap(scope, plaintext)
            wrapping.withUnwrapped(scope, replacementSeal) { opened ->
                assertTrue("Replacement key did not round-trip.", plaintext.contentEquals(opened))
            }
        }
    }

    private fun fixtureAlias(): String = "ts6-androidtest-issue-11-${UUID.randomUUID()}"

    private fun <T> withFixtureKey(alias: String, use: () -> T): T {
        val keystore = openKeystore()
        check(!keystore.containsAlias(alias)) { "Refusing to overwrite an existing fixture alias." }

        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KeystoreProvider)
        generator.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true)
                .setKeySize(256)
                .build(),
        )
        val key = generator.generateKey()
        try {
            assertTrue("Fixture key must be non-exportable.", key.encoded == null)
            return use()
        } finally {
            keystore.deleteEntry(alias)
            assertFalse("Fixture alias still exists after deletion.", openKeystore().containsAlias(alias))
        }
    }

    private fun openKeystore(): KeyStore = KeyStore.getInstance(KeystoreProvider).apply { load(null) }

    private fun assertCannotWrapMissingKey(
        wrapping: AndroidKeystoreWrapping,
        scope: AndroidKeystoreWrapping.Scope,
        plaintext: ByteArray,
        alias: String,
    ) {
        assertFalse("Expected the fixture alias to be absent.", openKeystore().containsAlias(alias))
        assertThrows(AndroidKeystoreWrapping.WrappingException::class.java) {
            wrapping.wrap(scope, plaintext)
        }
        assertFalse("Wrapping created a fixture alias.", openKeystore().containsAlias(alias))
    }

    private fun assertRejected(
        message: String,
        wrapping: AndroidKeystoreWrapping,
        sealed: AndroidKeystoreWrapping.Wrapped,
        scope: AndroidKeystoreWrapping.Scope,
    ) {
        val failure = assertThrows(message, AndroidKeystoreWrapping.WrappingException::class.java) {
            wrapping.withUnwrapped<Unit>(scope, sealed) { throw AssertionError("Rejected plaintext was released.") }
        }
        assertEquals("Keystore wrapping failed.", failure.message)
        assertTrue("Wrapping failure retained its cause.", failure.cause == null)
    }

    private fun flippedFirstByte(bytes: ByteArray): ByteArray = bytes.copyOf().apply {
        this[0] = (this[0].toInt() xor 1).toByte()
    }

    private companion object {
        const val KeystoreProvider = "AndroidKeyStore"
    }
}
