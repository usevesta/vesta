// Seals this phone's per-home keys with an AES-256-GCM key that the Android
// Keystore holds (`pairing.md`, "Identities"): created on first use, never
// exported, in secure hardware where the phone has it. A sealed key is
// useless anywhere else: copied to another phone, or kept after the app's
// data was cleared (which deletes the Keystore key), it opens nothing, and
// the app says "Add this phone again".
//
// Rust keeps the sealed keys as files in the app's no-backup folder
// (`noBackupFilesDir`), which Android leaves out of its backups; the key
// that opens them cannot be backed up at all.
//
// Sealed form: version (1 byte) ‖ GCM nonce (12 bytes) ‖ ciphertext and tag.

package com.usevesta.phone

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import java.security.KeyStore
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

object KeySeal {
    private const val PROVIDER = "AndroidKeyStore"
    private const val ALIAS = "vesta-home-keys"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val VERSION: Byte = 1
    private const val NONCE_BYTES = 12
    private const val TAG_BITS = 128

    /** The sealed key will never open (its Keystore key is gone, or it was changed). */
    class Gone(message: String) : Exception(message)

    @Synchronized
    private fun key(create: Boolean): SecretKey? {
        val store = KeyStore.getInstance(PROVIDER).apply { load(null) }
        try {
            (store.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        } catch (error: UnrecoverableKeyException) {
            throw Gone("the keystore key cannot be used")
        }
        if (!create) return null
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
        generator.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                // A fresh random nonce for every seal, chosen by the Keystore.
                .setRandomizedEncryptionRequired(true)
                .build(),
        )
        return generator.generateKey()
    }

    fun seal(plain: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key(create = true))
        val nonce = cipher.iv
        check(nonce.size == NONCE_BYTES) { "unexpected nonce size" }
        return byteArrayOf(VERSION) + nonce + cipher.doFinal(plain)
    }

    fun open(sealed: ByteArray): ByteArray {
        if (sealed.size <= 1 + NONCE_BYTES || sealed[0] != VERSION) throw Gone("not a sealed key")
        val key = key(create = false) ?: throw Gone("no keystore key")
        val cipher = Cipher.getInstance(TRANSFORMATION)
        try {
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, sealed, 1, NONCE_BYTES))
            return cipher.doFinal(sealed, 1 + NONCE_BYTES, sealed.size - 1 - NONCE_BYTES)
        } catch (error: KeyPermanentlyInvalidatedException) {
            throw Gone("the keystore key was invalidated")
        } catch (error: AEADBadTagException) {
            throw Gone("the sealed key was changed")
        }
    }
}
