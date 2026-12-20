package org.ts6mobile.feature

import java.nio.ByteBuffer
import java.security.GeneralSecurityException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Wraps bytes with an existing Android Keystore alias owned by the caller. */
internal class AndroidKeystoreWrapping(private val alias: String) {
    init {
        require(alias.isNotEmpty()) { "Wrapping alias is required." }
    }

    class Scope(private val serverId: ULong, private val profileId: ULong) {
        init {
            require(serverId != 0uL && profileId != 0uL) { "Wrapping scope requires nonzero IDs." }
        }

        internal fun associatedData(): ByteArray {
            val domain = AadDomain.encodeToByteArray()
            // ByteBuffer defaults to big-endian. Preserve all 64 bits of each ID in scope order.
            return ByteBuffer.allocate(domain.size + 1 + 2 * Long.SIZE_BYTES)
                .put(domain)
                .put(AadVersion)
                .putLong(serverId.toLong())
                .putLong(profileId.toLong())
                .array()
        }
    }

    /** In-memory result. The holder owns the arrays and keeps them stable during unwrapping. */
    class Wrapped(val iv: ByteArray, val ciphertext: ByteArray)

    class WrappingException : GeneralSecurityException("Keystore wrapping failed.")

    /** The caller owns the plaintext and keeps it stable during wrapping. */
    fun wrap(scope: Scope, plaintext: ByteArray): Wrapped {
        require(plaintext.size <= MaxPlaintextBytes) { "Wrapping input is too large." }
        return withKey { key ->
            val cipher = Cipher.getInstance(Transformation)
            cipher.init(Cipher.ENCRYPT_MODE, key)
            val iv = cipher.iv
            check(iv.size == IvBytes)
            cipher.updateAAD(scope.associatedData())
            val ciphertext = cipher.doFinal(plaintext)
            check(ciphertext.size == plaintext.size + TagBytes)
            Wrapped(iv, ciphertext)
        }
    }

    /** Lends authenticated plaintext to [use] for the call. The callback must not retain it. */
    fun <T> withUnwrapped(scope: Scope, wrapped: Wrapped, use: (ByteArray) -> T): T {
        require(
            wrapped.iv.size == IvBytes &&
                wrapped.ciphertext.size in TagBytes..(MaxPlaintextBytes + TagBytes),
        ) { "Invalid wrapped input size." }

        val plaintext = withKey { key ->
            val cipher = Cipher.getInstance(Transformation)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TagBits, wrapped.iv))
            cipher.updateAAD(scope.associatedData())
            cipher.doFinal(wrapped.ciphertext)
        }
        try {
            return use(plaintext)
        } finally {
            plaintext.fill(0)
        }
    }

    private inline fun <T> withKey(operation: (SecretKey) -> T): T {
        try {
            val keystore = KeyStore.getInstance(KeystoreProvider).apply { load(null) }
            val key = keystore.getKey(alias, null) as? SecretKey
            if (key != null) return operation(key)
        } catch (_: Exception) {
            // Provider failures can contain private details. Return only the wrapper error.
        }
        throw WrappingException()
    }

    private companion object {
        const val KeystoreProvider = "AndroidKeyStore"
        const val Transformation = "AES/GCM/NoPadding"
        const val IvBytes = 12
        const val TagBits = 128
        const val TagBytes = TagBits / Byte.SIZE_BITS
        const val MaxPlaintextBytes = 64 * 1024
        const val AadDomain = "org.ts6mobile.android.keystore.wrap\u0000"
        const val AadVersion: Byte = 1
    }
}
