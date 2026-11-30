// The phone's side of the app on Android. Called from Rust only
// (`tauri-plugin-vesta-phone`); the plugin grants the page no permissions, so it
// cannot reach these commands.
//
// - The link in the code on the wall panel when Android opens the app with
//   it (PairingLinks.kt): kept here until Rust takes it (`takeLink`); the
//   `link` event only says that one is waiting, never what it is.
// - Sealing the per-home keys with the Android Keystore (KeySeal.kt), and
//   the no-backup folder Rust keeps them and the list of homes in.
// - The face or fingerprint check before a sensitive command, tied to what
//   was set up when the phone joined each home (ConfirmTie.kt): `tieStatus`,
//   `tie`, `check`, `forgetTie`, `keepTies`. One prompt at a time.
// - A Wi-Fi multicast lock while VESTA is on screen, so the phone can find
//   its home by name when the home's address changed.
// - Reading the code on the wall panel with the app's own scanner
//   (CodeScanner.kt, QrReader.kt: CameraX and ZXing, no Google services):
//   the camera permission (`checkPermissions`, `requestPermissions`, built
//   into every Tauri plugin), the app's page in the phone's settings, a
//   scan and its cancel. The text read goes back to Rust only. And whether
//   Google's scanner could read right now instead (SystemReader.kt).
//
// Tauri runs these commands on Android's main thread.

package com.usevesta.phone

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.provider.Settings
import android.util.Base64
import android.util.Log
import android.webkit.WebView
import androidx.appcompat.app.AppCompatActivity
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import javax.crypto.Cipher

@InvokeArg
class SealArgs {
    /** The key, base64. */
    lateinit var key: String
}

@InvokeArg
class OpenArgs {
    /** What `seal` answered, base64. */
    lateinit var sealed: String
}

@InvokeArg
class TieStatusArgs {
    /** The home's key, as Rust keeps it; none: not tied yet. */
    var alias: String? = null
    /** What `tie` answered, base64. */
    var sealed: String? = null
}

@InvokeArg
class TieArgs {
    /** The home's key (public), for the new key's name. */
    lateinit var home: String
    /** The sentence the prompt shows, and its cancel button. */
    lateinit var prompt: String
    lateinit var cancel: String
}

@InvokeArg
class CheckArgs {
    lateinit var alias: String
    lateinit var sealed: String
    lateinit var prompt: String
    lateinit var cancel: String
}

@InvokeArg
class ForgetTieArgs {
    lateinit var alias: String
}

@InvokeArg
class KeepTiesArgs {
    /** The keys the homes keep; every other key of this kind goes. */
    var aliases: List<String> = emptyList()
}

@InvokeArg
class ScanArgs {
    /** Numbers the scan, from Rust: a cancel names the last one it means. */
    var ticket: Long = 0
}

@TauriPlugin(permissions = [Permission(strings = [Manifest.permission.CAMERA], alias = "camera")])
class PhonePlugin(private val activity: Activity) : Plugin(activity) {
    companion object {
        private const val TAG = "VestaPhone"

        /** Listened to by Rust: a link is waiting (`takeLink`). No payload. */
        const val LINK_EVENT = "link"
    }

    private val context = activity.applicationContext

    private val scanner = CodeScanner(activity)

    /** A face or fingerprint prompt is open: one at a time. */
    private val prompting = AtomicBoolean(false)

    /** Asking Play services waits: never on the main thread. */
    private val asking = Executors.newSingleThreadExecutor()

    /** The last link Android opened the app with, until Rust takes it. */
    @Volatile
    private var waiting: String? = null

    private val multicast: WifiManager.MulticastLock? =
        (context.getSystemService(Context.WIFI_SERVICE) as? WifiManager)
            ?.createMulticastLock("vesta-phone")
            ?.apply { setReferenceCounted(false) }

    init {
        PairingLinks.enable(context)
        take(activity, activity.intent)
        // The plugin starts with the activity already on screen.
        holdMulticast(true)
    }

    override fun load(webView: WebView) {
        super.load(webView)
        scanner.attach(webView)
    }

    private fun take(activity: Activity, intent: Intent?) {
        val link = PairingLinks.from(intent) ?: return
        waiting = link
        activity.intent = PairingLinks.without(intent!!)
    }

    override fun onNewIntent(intent: Intent) {
        if (PairingLinks.from(intent) == null) return
        take(activity, intent)
        trigger(LINK_EVENT, JSObject())
    }

    override fun onResume(activity: AppCompatActivity) {
        holdMulticast(true)
    }

    override fun onPause(activity: AppCompatActivity) {
        holdMulticast(false)
    }

    private fun holdMulticast(on: Boolean) {
        val lock = multicast ?: return
        try {
            if (on && !lock.isHeld) lock.acquire()
            if (!on && lock.isHeld) lock.release()
        } catch (error: RuntimeException) {
            Log.w(TAG, "multicast lock", error)
        }
    }

    /** `{"link": "<the link>" | null}`; the link is handed over once. */
    @Command
    fun takeLink(invoke: Invoke) {
        val link = waiting
        waiting = null
        invoke.resolve(JSObject().put("link", link))
    }

    /** Where Rust keeps the homes and their sealed keys: left out of backups. */
    @Command
    fun paths(invoke: Invoke) {
        invoke.resolve(JSObject().put("no_backup", context.noBackupFilesDir.absolutePath))
    }

    /** What the phone calls itself, suggested to the home when joining it. */
    @Command
    fun deviceName(invoke: Invoke) {
        val name = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N_MR1) {
            Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
        } else {
            null
        }
        invoke.resolve(JSObject().put("name", name?.takeIf { it.isNotBlank() } ?: Build.MODEL))
    }

    @Command
    fun seal(invoke: Invoke) {
        val args = invoke.parseArgs(SealArgs::class.java)
        try {
            val plain = Base64.decode(args.key, Base64.NO_WRAP)
            val sealed = KeySeal.seal(plain)
            plain.fill(0)
            invoke.resolve(JSObject().put("sealed", Base64.encodeToString(sealed, Base64.NO_WRAP)))
        } catch (error: Exception) {
            Log.w(TAG, "could not seal a key: ${error.javaClass.simpleName}")
            invoke.reject("failed")
        }
    }

    /** Rejects with `gone` when the sealed key will never open, `failed` otherwise. */
    @Command
    fun open(invoke: Invoke) {
        val args = invoke.parseArgs(OpenArgs::class.java)
        try {
            val sealed = Base64.decode(args.sealed, Base64.NO_WRAP)
            val plain = KeySeal.open(sealed)
            val answer = JSObject().put("key", Base64.encodeToString(plain, Base64.NO_WRAP))
            plain.fill(0)
            invoke.resolve(answer)
        } catch (error: KeySeal.Gone) {
            Log.w(TAG, "a home key cannot be opened: ${error.message}")
            invoke.reject("gone")
        } catch (error: IllegalArgumentException) {
            invoke.reject("gone")
        } catch (error: Exception) {
            Log.w(TAG, "could not open a key: ${error.javaClass.simpleName}")
            invoke.reject("failed")
        }
    }

    /** `{"status": "tied" | "changed" | "notTied"}`, before any prompt (ConfirmTie.kt). */
    @Command
    fun tieStatus(invoke: Invoke) {
        val args = invoke.parseArgs(TieStatusArgs::class.java)
        val status = try {
            val sealed = args.sealed?.let { Base64.decode(it, Base64.NO_WRAP) }
            ConfirmTie.status(args.alias, sealed)
        } catch (error: IllegalArgumentException) {
            "changed"
        } catch (error: Exception) {
            Log.w(TAG, "cannot read a home's tie: ${error.javaClass.simpleName}")
            "unknown"
        }
        invoke.resolve(JSObject().put("status", status))
    }

    /**
     * A new key for `home`, under a name no key has, unlocked by the prompt
     * to seal fresh bytes: `{"alias": …, "sealed": base64}`. Rejects with
     * the prompt's error, or why no check can be made; the new key is gone
     * then.
     */
    @Command
    fun tie(invoke: Invoke) {
        val args = invoke.parseArgs(TieArgs::class.java)
        ConfirmTie.whyNot(context)?.let {
            invoke.reject(it)
            return
        }
        val alias: String
        val cipher = try {
            alias = ConfirmTie.newAlias(args.home)
            ConfirmTie.cipherToSeal(alias)
        } catch (error: Exception) {
            Log.w(TAG, "cannot make a home's key: ${error.javaClass.simpleName}")
            invoke.reject("biometryNotAvailable")
            return
        }
        val forget: () -> Unit = {
            try {
                ConfirmTie.forget(alias)
            } catch (error: Exception) {
                Log.w(TAG, "cannot forget an unused key: ${error.javaClass.simpleName}")
            }
        }
        ask(invoke, args.prompt, args.cancel, cipher, forget) { unlocked ->
            val sealed = ConfirmTie.seal(unlocked)
            invoke.resolve(
                JSObject()
                    .put("alias", alias)
                    .put("sealed", Base64.encodeToString(sealed, Base64.NO_WRAP)),
            )
        }
    }

    /**
     * The check before a sensitive command: resolves once the prompt
     * unlocked the home's key and it opened the tie's bytes. Rejects with
     * `changed` when it never will (no prompt is shown then), or with the
     * prompt's error.
     */
    @Command
    fun check(invoke: Invoke) {
        val args = invoke.parseArgs(CheckArgs::class.java)
        ConfirmTie.whyNot(context)?.let {
            invoke.reject(it)
            return
        }
        val sealed: ByteArray
        val cipher = try {
            sealed = Base64.decode(args.sealed, Base64.NO_WRAP)
            ConfirmTie.cipherToOpen(args.alias, sealed)
        } catch (error: ConfirmTie.Changed) {
            invoke.reject("changed")
            return
        } catch (error: IllegalArgumentException) {
            invoke.reject("changed")
            return
        } catch (error: Exception) {
            Log.w(TAG, "cannot use a home's key: ${error.javaClass.simpleName}")
            invoke.reject("unknown")
            return
        }
        ask(invoke, args.prompt, args.cancel, cipher, {}) { unlocked ->
            try {
                ConfirmTie.open(unlocked, sealed)
                invoke.resolve()
            } catch (error: ConfirmTie.Changed) {
                invoke.reject("changed")
            }
        }
    }

    /** Forgets a home's key: the home was removed, or a new tie replaced it. */
    @Command
    fun forgetTie(invoke: Invoke) {
        val args = invoke.parseArgs(ForgetTieArgs::class.java)
        try {
            ConfirmTie.forget(args.alias)
            invoke.resolve()
        } catch (error: Exception) {
            Log.w(TAG, "cannot forget a home's key: ${error.javaClass.simpleName}")
            invoke.reject("failed")
        }
    }

    /** Forgets every key of this kind but those the homes keep (ConfirmTie.sweep). */
    @Command
    fun keepTies(invoke: Invoke) {
        val args = invoke.parseArgs(KeepTiesArgs::class.java)
        if (prompting.get()) {
            // A tie may be under way: its key is not kept by any home yet.
            invoke.resolve(JSObject().put("forgotten", 0))
            return
        }
        try {
            invoke.resolve(JSObject().put("forgotten", ConfirmTie.sweep(args.aliases.toSet())))
        } catch (error: Exception) {
            Log.w(TAG, "cannot sweep the homes' keys: ${error.javaClass.simpleName}")
            invoke.reject("failed")
        }
    }

    /**
     * The system's face or fingerprint prompt (strong only, no screen-lock
     * code), unlocking `cipher` for one use; `then` runs with it on success,
     * `failed` on anything else. Answers `invoke` exactly once. One prompt
     * at a time, and none while the app is not on screen (androidx would
     * drop it without a word).
     */
    private fun ask(
        invoke: Invoke,
        prompt: String,
        cancel: String,
        cipher: Cipher,
        failed: () -> Unit,
        then: (Cipher) -> Unit,
    ) {
        val host = activity as? FragmentActivity
        if (host == null) {
            failed()
            invoke.reject("biometryNotAvailable")
            return
        }
        if (host.isFinishing || host.supportFragmentManager.isStateSaved) {
            failed()
            invoke.reject("systemCancel")
            return
        }
        if (prompting.getAndSet(true)) {
            failed()
            invoke.reject("systemCancel")
            return
        }
        val answered = AtomicBoolean(false)
        val callback = object : BiometricPrompt.AuthenticationCallback() {
            override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                if (answered.getAndSet(true)) return
                prompting.set(false)
                // The cipher this prompt was asked to unlock, and no other.
                val unlocked = result.cryptoObject?.cipher
                if (unlocked == null || unlocked !== cipher) {
                    failed()
                    invoke.reject("unknown")
                    return
                }
                try {
                    then(unlocked)
                } catch (error: Exception) {
                    Log.w(TAG, "the check went wrong after the prompt: ${error.javaClass.simpleName}")
                    failed()
                    invoke.reject("unknown")
                }
            }

            override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                if (answered.getAndSet(true)) return
                prompting.set(false)
                failed()
                invoke.reject(ConfirmTie.errorName(errorCode))
            }

            // One face or finger not recognised: the prompt stays open and
            // says so itself.
        }
        val info = BiometricPrompt.PromptInfo.Builder()
            .setTitle("VESTA")
            .setDescription(prompt)
            .setNegativeButtonText(cancel)
            .setAllowedAuthenticators(BIOMETRIC_STRONG)
            // A face recognised still needs a tap.
            .setConfirmationRequired(true)
            .build()
        try {
            BiometricPrompt(host, ContextCompat.getMainExecutor(context), callback)
                .authenticate(info, BiometricPrompt.CryptoObject(cipher))
        } catch (error: Exception) {
            if (!answered.getAndSet(true)) {
                prompting.set(false)
                Log.w(TAG, "cannot show the prompt: ${error.javaClass.simpleName}")
                failed()
                invoke.reject("biometryNotAvailable")
            }
        }
    }

    /**
     * Reads one code with the app's own scanner: `{"result": "read", "text":
     * …}` once one is read, or `cancelled`, `refused` (no camera permission)
     * or `failed` (the camera did not start).
     */
    @Command
    fun scan(invoke: Invoke) {
        val args = invoke.parseArgs(ScanArgs::class.java)
        scanner.scan(args.ticket, invoke)
    }

    /** Ends scan `ticket` (answered `cancelled`), even one still on its way. */
    @Command
    fun cancelScan(invoke: Invoke) {
        val args = invoke.parseArgs(ScanArgs::class.java)
        scanner.cancel(args.ticket)
        invoke.resolve()
    }

    /** `{"state": "absent" | "unavailable" | "not_downloaded" | "ready"}`: see SystemReader.kt. */
    @Command
    fun systemReader(invoke: Invoke) {
        asking.execute {
            invoke.resolve(JSObject().put("state", SystemReader.state(context)))
        }
    }

    /**
     * This app's page in the phone's settings, after a "no" for good.
     * Answers at once; the page looks again when the person is back.
     */
    @Command
    fun openAppSettings(invoke: Invoke) {
        try {
            val intent = Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.fromParts("package", activity.packageName, null),
            )
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            activity.startActivity(intent)
            invoke.resolve()
        } catch (error: Exception) {
            Log.w(TAG, "could not open the app's settings: ${error.javaClass.simpleName}")
            invoke.reject("failed")
        }
    }
}
