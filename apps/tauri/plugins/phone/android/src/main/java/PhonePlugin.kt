// The phone's side of the app on Android. Called from Rust only
// (`tauri-plugin-vesta-phone`); the plugin grants the page no permissions, so it
// cannot reach these commands.
//
// - The link in the code on the wall panel when Android opens the app with
//   it (PairingLinks.kt): kept here until Rust takes it (`takeLink`); the
//   `link` event only says that one is waiting, never what it is.
// - Sealing the per-home keys with the Android Keystore (KeySeal.kt), and
//   the no-backup folder Rust keeps them and the list of homes in.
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
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.util.concurrent.Executors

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
