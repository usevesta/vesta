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
// The wall tablet seals its own key, the home's identity, the same way
// (`identity.sealed` in the home's folder, `vesta_link::store`), with a
// Keystore key of its own: the hub's Rust side calls `sealHubKey` and
// `openHubKey`, through JNI when the home's service started the home
// (`android_seal.rs` in the app) and through the panel plugin's commands
// when the panel did. This plugin's library is in the wall tablet's app
// too, even though only the phone's app registers the plugin.
//
// Sealed form: version (1 byte) ‖ GCM nonce (12 bytes) ‖ ciphertext and tag.

package org.usevesta.phone

import android.os.Build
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
    /** The phone's keys for its homes. */
    private const val PHONE_ALIAS = "vesta-home-keys"
    /** The wall tablet's own key, the home's identity. */
    private const val HUB_ALIAS = "vesta-hub-key"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val VERSION: Byte = 1
    private const val NONCE_BYTES = 12
    private const val TAG_BITS = 128

    /** The sealed key will never open (its Keystore key is gone, or it was changed). */
    class Gone(message: String) : Exception(message)

    @Synchronized
    private fun key(alias: String, create: Boolean): SecretKey? {
        val store = KeyStore.getInstance(PROVIDER).apply { load(null) }
        try {
            (store.getKey(alias, null) as? SecretKey)?.let { return it }
        } catch (error: UnrecoverableKeyException) {
            // On Android 12 and later any Keystore error but "no such key"
            // comes as this exception, a passing one included. The home's
            // own key is called gone only when Android says the failure is
            // not transient (Android 13+); otherwise it may pass: never tell
            // a household to add its phones again over a busy Keystore.
            if (alias != HUB_ALIAS || permanent(error)) throw Gone("the keystore key cannot be used")
            throw error
        }
        if (!create) return null
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
        generator.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                // A fresh random nonce for every seal, chosen by the Keystore.
                .setRandomizedEncryptionRequired(true)
                .build(),
        )
        return generator.generateKey()
    }

    /** Android 13+ says whether a Keystore failure is transient; before that it cannot be told. */
    private fun permanent(error: UnrecoverableKeyException): Boolean {
        val cause = error.cause
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            cause is android.security.KeyStoreException &&
            !cause.isTransientFailure
    }

    fun seal(plain: ByteArray, alias: String = PHONE_ALIAS): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key(alias, create = true))
        val nonce = cipher.iv
        check(nonce.size == NONCE_BYTES) { "unexpected nonce size" }
        return byteArrayOf(VERSION) + nonce + cipher.doFinal(plain)
    }

    fun open(sealed: ByteArray, alias: String = PHONE_ALIAS): ByteArray {
        if (sealed.size <= 1 + NONCE_BYTES || sealed[0] != VERSION) throw Gone("not a sealed key")
        val key = key(alias, create = false) ?: throw Gone("no keystore key")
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

    /** Seals the wall tablet's own key. Throws on any failure (it may pass). */
    @JvmStatic
    fun sealHubKey(plain: ByteArray): ByteArray = seal(plain, HUB_ALIAS)

    /**
     * Opens the wall tablet's own key. An empty array when it will never
     * open (its Keystore key is gone, or it was changed): the home says so
     * and makes nothing new. Throws on a failure that may pass.
     */
    @JvmStatic
    fun openHubKey(sealed: ByteArray): ByteArray =
        try {
            open(sealed, HUB_ALIAS)
        } catch (error: Gone) {
            ByteArray(0)
        }
}
