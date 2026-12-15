package org.ts6mobile.feature

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.security.KeyStore
import java.util.UUID
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class AndroidKeystoreWrappingTest {
    @Test
    fun syntheticWrappingChecksScopeAndKeyLifetime() {
        val plaintext = byteArrayOf(0x11, 0x26, 0x00, 0x42, 0x7F)
        val aad = fixtureScope("profile-a", "server-a")

        val sealed = withFixtureKey { alias, key ->
            val firstSeal = seal(key, aad, plaintext)
            val secondSeal = seal(key, aad, plaintext)
            assertFalse("Provider reused the fixture IV.", firstSeal.iv.contentEquals(secondSeal.iv))

            val readKey = openKeystore().getKey(alias, null) as? SecretKey
                ?: error("Fixture wrapping key could not be reopened.")
            val opened = decryptor(readKey, firstSeal, aad).doFinal(firstSeal.ciphertext)
            assertTrue("Synthetic bytes did not round-trip.", plaintext.contentEquals(opened))

            val altered = firstSeal.ciphertext.copyOf()
            altered[0] = (altered[0].toInt() xor 1).toByte()
            assertRejected("Altered ciphertext authenticated.", readKey, firstSeal.copy(ciphertext = altered), aad)
            assertRejected(
                "A different profile authenticated.", readKey, firstSeal, fixtureScope("profile-b", "server-a"),
            )
            assertRejected(
                "A different server authenticated.", readKey, firstSeal, fixtureScope("profile-a", "server-b"),
            )

            withFixtureKey { _, otherKey ->
                assertRejected("A different fixture key authenticated.", otherKey, firstSeal, aad)
            }
            firstSeal
        }

        // The original alias has been deleted and its absence verified before generating this key.
        withFixtureKey { _, replacementKey ->
            assertRejected("A new key opened data from the deleted key.", replacementKey, sealed, aad)
        }
    }

    private fun <T> withFixtureKey(use: (String, SecretKey) -> T): T {
        val keystore = openKeystore()
        val alias = "ts6-androidtest-issue-11-${UUID.randomUUID()}"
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
            return use(alias, key)
        } finally {
            keystore.deleteEntry(alias)
            assertFalse("Fixture alias still exists after deletion.", openKeystore().containsAlias(alias))
        }
    }

    private fun openKeystore(): KeyStore = KeyStore.getInstance(KeystoreProvider).apply { load(null) }

    private fun seal(key: SecretKey, aad: ByteArray, plaintext: ByteArray): SealedFixture {
        val cipher = Cipher.getInstance(Transformation)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val iv = cipher.iv
        cipher.updateAAD(aad)
        return SealedFixture(iv, cipher.doFinal(plaintext))
    }

    private fun decryptor(key: SecretKey, sealed: SealedFixture, aad: ByteArray): Cipher =
        Cipher.getInstance(Transformation).apply {
            init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TagBits, sealed.iv))
            updateAAD(aad)
        }

    private fun assertRejected(message: String, key: SecretKey, sealed: SealedFixture, aad: ByteArray) {
        val cipher = decryptor(key, sealed, aad)
        assertThrows(message, AEADBadTagException::class.java) { cipher.doFinal(sealed.ciphertext) }
    }

    // NUL separates the fixed, NUL-free fixture labels for the profile and server reference.
    private fun fixtureScope(profile: String, serverReference: String): ByteArray =
        "ts6-androidtest-issue-11\u0000$profile\u0000$serverReference".encodeToByteArray()

    private data class SealedFixture(val iv: ByteArray, val ciphertext: ByteArray)

    private companion object {
        const val KeystoreProvider = "AndroidKeyStore"
        const val Transformation = "AES/GCM/NoPadding"
        const val TagBits = 128
    }
}
