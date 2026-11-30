// The phone's check before a sensitive command, tied to the faces and
// fingerprints set up when the phone joined a home (`away-from-home.md`,
// section 3, "The fix: the check tied to the faces and fingers set up at
// joining").
//
// Each home of a member's or an admin's phone has a key of its own in the
// Android Keystore, made when the phone joins (or is set up again at home):
// AES-256-GCM, usable only right after a strong (Class 3) face or
// fingerprint check, once per use, and invalidated by Android when a face or
// finger is added (`setInvalidatedByBiometricEnrollment`, on by default for
// such a key: "irreversibly invalidated when a new biometric is enrolled, or
// when all existing biometrics are deleted"). With it, 32 random bytes are
// sealed at the tie; each check must open them again.
//
// The key is only ever made at a tie, under a fresh name, never on a check:
// a key that is invalidated, missing, unusable in any other way, or cannot
// open the bytes means the faces or fingerprints changed ("changed"), and
// nothing is confirmed until the phone is set up again at home with the
// settings PIN, which also gets a phone out of a key some phone's update
// broke.
//
// Tauri's biometric plugin does not do this: it keeps one key for the whole
// app and quietly makes a new one when it is invalidated.
//
// Sealed form: version (1 byte) ‖ GCM nonce (12 bytes) ‖ ciphertext and tag.

package com.usevesta.phone

import android.app.KeyguardManager
import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricPrompt
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.ProviderException
import java.security.SecureRandom
import javax.crypto.BadPaddingException
import javax.crypto.Cipher
import javax.crypto.IllegalBlockSizeException
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

object ConfirmTie {
    private const val PROVIDER = "AndroidKeyStore"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val VERSION: Byte = 1
    private const val NONCE_BYTES = 12
    private const val TAG_BITS = 128
    private const val SECRET_BYTES = 32
    /** Every key of this kind starts so: the sweep forgets the ones no home keeps. */
    const val PREFIX = "vesta-confirm-"

    /** The faces or fingerprints changed since the tie: it will never confirm again. */
    class Changed(message: String) : Exception(message)

    private fun keyStore(): KeyStore = KeyStore.getInstance(PROVIDER).apply { load(null) }

    /**
     * Why no strong face or fingerprint check can be made now, in the names
     * Rust reads (`phone/confirm.rs`, `refusal`), or null when one can.
     */
    fun whyNot(context: Context): String? {
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        if (keyguard?.isDeviceSecure != true) return "passcodeNotSet"
        return when (BiometricManager.from(context).canAuthenticate(BIOMETRIC_STRONG)) {
            BiometricManager.BIOMETRIC_SUCCESS -> null
            BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED -> "biometryNotEnrolled"
            // No sensor, a weak (Class 2) face only, a security update
            // needed, or the sensor busy.
            else -> "biometryNotAvailable"
        }
    }

    /**
     * What a home's tie says now, before any prompt: `tied`, `changed`, or
     * `notTied` (no tie yet). Whether a prompt can be shown is the check's
     * to say ([whyNot]): a lockout is not a change.
     */
    fun status(alias: String?, sealed: ByteArray?): String {
        if (alias == null || sealed == null) return "notTied"
        return try {
            cipherToOpen(alias, sealed)
            "tied"
        } catch (error: Changed) {
            "changed"
        }
    }

    /** A name for a new key of `home`'s that no key has: the prefix, the home and random bytes. */
    fun newAlias(home: String): String {
        val store = keyStore()
        while (true) {
            val random = ByteArray(8).also { SecureRandom().nextBytes(it) }
            val alias = PREFIX + home.filter { it.isLetterOrDigit() }.take(16) + "-" +
                random.joinToString("") { "%02x".format(it) }
            if (!store.containsAlias(alias)) return alias
        }
    }

    /** A new key under `alias`, a name never used before, ready to seal after the prompt. */
    fun cipherToSeal(alias: String): Cipher {
        check(!keyStore().containsAlias(alias)) { "the name of a key in use" }
        val spec = KeyGenParameterSpec.Builder(
            alias,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setRandomizedEncryptionRequired(true)
            // Every use, right after the check; no time window.
            .setUserAuthenticationRequired(true)
            // The default for such a key, said anyway: a face or finger
            // added invalidates it for good.
            .setInvalidatedByBiometricEnrollment(true)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            // A strong face or fingerprint only, never the screen-lock code.
            spec.setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
        }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
        generator.init(spec.build())
        val key = generator.generateKey()
        return Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.ENCRYPT_MODE, key) }
    }

    /**
     * The home's key, ready to open `sealed` after the prompt. [Changed]
     * when it never will: invalidated by a face or finger added, missing,
     * or not the bytes of a tie.
     */
    fun cipherToOpen(alias: String, sealed: ByteArray): Cipher {
        if (sealed.size <= 1 + NONCE_BYTES || sealed[0] != VERSION) throw Changed("not the bytes of a tie")
        // Missing, invalidated by a face or finger added, or unusable in any
        // other way the Keystore says (some phones' updates break keys):
        // all fail closed as "changed", which the settings PIN recovers.
        try {
            val key = keyStore().getKey(alias, null) as? SecretKey ?: throw Changed("no key")
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, sealed, 1, NONCE_BYTES))
            return cipher
        } catch (error: KeyPermanentlyInvalidatedException) {
            throw Changed("invalidated by a face or finger added")
        } catch (error: GeneralSecurityException) {
            throw Changed("the key cannot be used: ${error.javaClass.simpleName}")
        } catch (error: ProviderException) {
            throw Changed("the key cannot be used: ${error.javaClass.simpleName}")
        }
    }

    /** Seals fresh random bytes with the cipher the prompt unlocked. */
    fun seal(unlocked: Cipher): ByteArray {
        val secret = ByteArray(SECRET_BYTES).also { SecureRandom().nextBytes(it) }
        try {
            val nonce = unlocked.iv
            check(nonce.size == NONCE_BYTES) { "unexpected nonce size" }
            return byteArrayOf(VERSION) + nonce + unlocked.doFinal(secret)
        } finally {
            secret.fill(0)
        }
    }

    /** Opens the tie's bytes with the cipher the prompt unlocked; [Changed] if they do not open. */
    fun open(unlocked: Cipher, sealed: ByteArray) {
        try {
            unlocked.doFinal(sealed, 1 + NONCE_BYTES, sealed.size - 1 - NONCE_BYTES).fill(0)
        } catch (error: BadPaddingException) {
            // AEADBadTagException among them: not this key's bytes.
            throw Changed("the bytes do not open")
        } catch (error: IllegalBlockSizeException) {
            throw Changed("the bytes do not open")
        } catch (error: ProviderException) {
            throw Changed("the key cannot be used: ${error.javaClass.simpleName}")
        }
    }

    /** Forgets a home's key (the home was removed, or a new tie replaced it). */
    fun forget(alias: String) {
        keyStore().deleteEntry(alias)
    }

    /**
     * Forgets every key of this kind but those in `keep` (the ties the
     * homes keep): a tie that never finished, a home joined again or
     * removed while its key could not be forgotten. Never while a prompt
     * is open: its key is not kept by any home yet.
     */
    fun sweep(keep: Set<String>): Int {
        val store = keyStore()
        var forgotten = 0
        for (alias in store.aliases().toList()) {
            if (alias.startsWith(PREFIX) && alias !in keep) {
                store.deleteEntry(alias)
                forgotten++
            }
        }
        return forgotten
    }

    /** The prompt's error, in the names Rust reads (`phone/confirm.rs`, `refusal`). */
    fun errorName(code: Int): String = when (code) {
        BiometricPrompt.ERROR_USER_CANCELED, BiometricPrompt.ERROR_NEGATIVE_BUTTON -> "userCancel"
        BiometricPrompt.ERROR_CANCELED, BiometricPrompt.ERROR_TIMEOUT -> "systemCancel"
        BiometricPrompt.ERROR_LOCKOUT, BiometricPrompt.ERROR_LOCKOUT_PERMANENT -> "biometryLockout"
        BiometricPrompt.ERROR_NO_BIOMETRICS -> "biometryNotEnrolled"
        BiometricPrompt.ERROR_NO_DEVICE_CREDENTIAL -> "passcodeNotSet"
        BiometricPrompt.ERROR_HW_NOT_PRESENT, BiometricPrompt.ERROR_HW_UNAVAILABLE -> "biometryNotAvailable"
        else -> "unknown"
    }
}
