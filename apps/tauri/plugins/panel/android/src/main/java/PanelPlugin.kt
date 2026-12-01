// The panel window and the home behind it, on Android. Called from Rust
// only (`tauri-plugin-vesta-panel`); the plugin has no permissions, so the
// page cannot reach these commands.

package org.usevesta.panel

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Base64
import android.util.Log
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import androidx.appcompat.app.AppCompatActivity
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.usevesta.phone.KeySeal

@InvokeArg
class KeepScreenOnArgs {
    var on: Boolean = false
}

@InvokeArg
class OpenOnStartArgs {
    var on: Boolean = false
}

@InvokeArg
class LoadPanelArgs {
    lateinit var url: String
}

@InvokeArg
class HubKeyArgs {
    lateinit var key: String
}

@TauriPlugin(
    permissions = [
        Permission(strings = [Manifest.permission.POST_NOTIFICATIONS], alias = PanelPlugin.NOTICE),
    ],
)
class PanelPlugin(private val activity: Activity) : Plugin(activity) {
    companion object {
        private const val TAG = "VestaPanel"
        const val NOTICE = "notice"

        /**
         * Listened to by Rust (`registerListener`):
         * `{"kind": "shown" | "moved" | "recreated" | "home_stopped"}`, and
         * `{"kind": "network", "network": "local" | "mobile" | "unknown"}`
         * ([NetworkWatch]).
         */
        const val PANEL_EVENT = "panel"

        /**
         * A wall panel keeps its screen on from the moment a window exists
         * ([prepare]); the same app on a phone does not (`useOnPhone`).
         */
        @Volatile
        private var keepScreenOnAtStart = true
    }

    private val context = activity.applicationContext

    /**
     * The network in use, told to Rust as it changes. On the wall tablet
     * the home's service tells the home itself while it keeps it running
     * (with or without the panel); this tells it otherwise.
     */
    private val network = NetworkWatch(context) { kind ->
        if (!HomeService.hubRunning) {
            trigger(PANEL_EVENT, JSObject().put("kind", "network").put("network", kind))
        }
    }.also { it.start() }

    /** `{"network": "local" | "mobile" | "unknown"}`: the network in use now. */
    @Command
    fun networkKind(invoke: Invoke) {
        invoke.resolve(JSObject().put("network", network.kind))
    }
    private val keepRunning = KeepRunning(context)

    /**
     * The activity on screen now. Android may destroy the one this plugin
     * was created with (the task swiped away from Recents) and start
     * another while the process, and the home, keep running.
     */
    private var current: Activity = activity

    /** The app's activities alive now, oldest first. */
    private val activities = mutableListOf(activity)

    /**
     * Android is recreating the activity for a configuration change the
     * app does not handle itself (navigation mode, font or display size,
     * the system's colours). The WebView comes back loading the page it
     * first opened: the panel's one-time sign-in link, already spent.
     */
    private var recreating = false

    /**
     * `setOpenOnStart` waiting for Android's answer. When the answer is
     * yes, Android opens VESTA as the Home screen at once, in a new
     * activity, and the old one closes (see [onResume]) before its result
     * arrives: the call is answered then.
     */
    private var homeQuestion: Invoke? = null

    init {
        HomeService.onStoppedByAndroid = {
            trigger(PANEL_EVENT, JSObject().put("kind", "home_stopped"))
        }
        activity.runOnUiThread { prepare(activity) }
    }

    /**
     * Each activity that shows the panel, as soon as its window exists:
     * the safe area ([SafeArea]), and the screen kept on. The panel keeps
     * it on while it shows anyway (`setKeepScreenOn`), but only once it has
     * started; before that the person may be reading "This screen needs an
     * update" (which shows instead of the panel on an old WebView) or be
     * in the first run, and on a wall tablet that is usually the installer.
     */
    private fun prepare(activity: Activity) {
        if (keepScreenOnAtStart) activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val content = activity.findViewById<ViewGroup>(android.R.id.content) ?: return
        SafeArea.follow(content)
        // The WebView is put in after the activity starts.
        content.setOnHierarchyChangeListener(object : ViewGroup.OnHierarchyChangeListener {
            override fun onChildViewAdded(parent: View, child: View) {
                SafeArea.refresh(parent)
                signInAgainIfRecreated(parent)
            }

            override fun onChildViewRemoved(parent: View, child: View) {}
        })
        if (content.childCount > 0) signInAgainIfRecreated(content)
    }

    /**
     * The rebuilt WebView is in place: once its own start is done (posted
     * after it), Rust signs it in again (see [recreating]).
     */
    private fun signInAgainIfRecreated(content: View) {
        if (!recreating) return
        recreating = false
        content.post { trigger(PANEL_EVENT, JSObject().put("kind", "recreated")) }
    }

    override fun onResume(activity: AppCompatActivity) {
        current = activity
        if (activities.none { it === activity }) {
            activities.add(activity)
            prepare(activity)
        }
        val older = activities.filter { it !== activity }
        if (recreating) {
            // Rust signs the panel in again once its rebuilt WebView is in
            // place (prepare).
        } else if (older.isEmpty()) {
            // Rust opens the panel window again if Android destroyed it.
            trigger(PANEL_EVENT, JSObject().put("kind", "shown"))
        } else {
            // A second instance: VESTA opened as the tablet's Home screen
            // while it was also open as an app (or the other way round).
            // One panel, in the one on screen: close the others, and the
            // panel moves here once they are gone (onDestroy).
            answerHomeQuestion()
            older.forEach { it.finish() }
        }
    }

    override fun onDestroy(activity: AppCompatActivity) {
        activities.removeAll { it === activity }
        if (activity.isChangingConfigurations) {
            recreating = true
        } else if (activities.isNotEmpty()) {
            trigger(PANEL_EVENT, JSObject().put("kind", "moved"))
        }
    }

    /** `FLAG_KEEP_SCREEN_ON`: only while this window is visible, no permission needed. */
    @Command
    fun setKeepScreenOn(invoke: Invoke) {
        val args = invoke.parseArgs(KeepScreenOnArgs::class.java)
        val activity = current
        activity.runOnUiThread {
            val flag = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
            if (args.on) {
                activity.window.addFlags(flag)
            } else {
                activity.window.clearFlags(flag)
            }
            invoke.resolve()
        }
    }

    /**
     * The app on a phone (built without the home inside): its screen times
     * out as usual, from now on and in every activity it opens.
     */
    @Command
    fun useOnPhone(invoke: Invoke) {
        keepScreenOnAtStart = false
        val activity = current
        activity.runOnUiThread {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            invoke.resolve()
        }
    }

    /**
     * Loads a page in the WebView that is in the activity on screen now:
     * a fresh sign-in link after Android rebuilt the WebView on the spent
     * one (see [recreating]). Answers whether there was a WebView.
     */
    @Command
    fun loadPanel(invoke: Invoke) {
        val args = invoke.parseArgs(LoadPanelArgs::class.java)
        val activity = current
        activity.runOnUiThread {
            val content = activity.findViewById<ViewGroup>(android.R.id.content)
            val webView = content?.let { group ->
                (0 until group.childCount).map { group.getChildAt(it) }.firstOrNull { it is WebView }
            } as WebView?
            webView?.loadUrl(args.url)
            invoke.resolve(JSObject().put("loaded", webView != null))
        }
    }

    /**
     * The panel's home has started (or the panel found it running): the
     * foreground service keeps it running, and stops when it stops.
     */
    @Command
    fun startHome(invoke: Invoke) {
        try {
            HomeService.start(context, fromPanel = true)
            invoke.resolve()
        } catch (error: Exception) {
            // ForegroundServiceStartNotAllowedException: not in the foreground.
            Log.e(TAG, "could not start the home's service", error)
            invoke.reject(error.message)
        }
    }

    /**
     * Two short vibrations as the doorbell's notice shows on a phone with
     * VESTA on screen ([Vibration]), following the phone's settings.
     */
    @Command
    fun vibrate(invoke: Invoke) {
        Vibration.doorbell(context)
        invoke.resolve()
    }

    @Command
    fun keepRunning(invoke: Invoke) {
        invoke.resolve(keepRunning.status())
    }

    /**
     * The notice: Android's own permission question the first time (13+),
     * this app's notification settings after a "no" (Android stops asking).
     */
    @Command
    fun allowNotice(invoke: Invoke) {
        when (keepRunning.notice()) {
            KeepRunning.ALLOWED -> invoke.resolve(keepRunning.status())
            KeepRunning.ASK -> {
                keepRunning.markAsked(KeepRunning.ASKED_NOTICE)
                requestPermissionForAlias(NOTICE, invoke, "noticeAnswered")
            }
            else -> openSettings(invoke, noticeSettings())
        }
    }

    @PermissionCallback
    private fun noticeAnswered(invoke: Invoke) {
        HomeService.refresh(context)
        invoke.resolve(keepRunning.status())
    }

    private fun noticeSettings(): Intent =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
        } else {
            appDetails()
        }

    /**
     * Battery: Android's own "let it always run in the background?" dialog
     * the first time, the system's battery list after a "no".
     */
    @Command
    fun allowBattery(invoke: Invoke) {
        when (keepRunning.battery()) {
            KeepRunning.ALLOWED -> invoke.resolve(keepRunning.status())
            KeepRunning.ASK -> {
                keepRunning.markAsked(KeepRunning.ASKED_BATTERY)
                val ask = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
                    .setData(Uri.parse("package:${context.packageName}"))
                openSettings(invoke, ask)
            }
            else -> openSettings(invoke, Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
        }
    }

    /** "Open VESTA when this tablet starts" (see [HomeScreen]). */
    @Command
    fun setOpenOnStart(invoke: Invoke) {
        val args = invoke.parseArgs(OpenOnStartArgs::class.java)
        if (!HomeScreen.available(context)) {
            invoke.reject("not available on this device")
            return
        }
        if (!args.on) {
            // Android closes the panel that it opened as the Home screen
            // and shows the tablet's own Home screen again (its previous
            // default). The home keeps running; the panel opens again from
            // its icon. (Android 15 refuses to reopen it from here.)
            HomeScreen.offer(context, false)
            invoke.resolve(keepRunning.status())
            return
        }
        if (HomeScreen.isOn(context)) {
            invoke.resolve(keepRunning.status())
            return
        }
        val refusedBefore = keepRunning.asked(KeepRunning.REFUSED_HOME)
        HomeScreen.offer(context, true)
        homeQuestion = invoke
        try {
            startActivityForResult(invoke, HomeScreen.request(context, refusedBefore), "homeAnswered")
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "no Home screen setting on this device", error)
            answerHomeQuestion()
        }
    }

    @ActivityCallback
    private fun homeAnswered(invoke: Invoke, result: ActivityResult) {
        if (homeQuestion === invoke) answerHomeQuestion()
    }

    private fun answerHomeQuestion() {
        val invoke = homeQuestion ?: return
        homeQuestion = null
        HomeScreen.settle(context)
        val on = HomeScreen.isOn(context)
        // After a "no", Android's settings next time (it may stop asking).
        keepRunning.setAsked(KeepRunning.REFUSED_HOME, !on)
        Log.i(TAG, "open when the tablet starts: $on")
        invoke.resolve(keepRunning.status())
    }

    /** Opens a system screen and answers with the status once the person is back. */
    private fun openSettings(invoke: Invoke, intent: Intent) {
        try {
            startActivityForResult(invoke, intent, "settingsClosed")
        } catch (error: ActivityNotFoundException) {
            Log.w(TAG, "no such settings screen: ${intent.action}", error)
            try {
                startActivityForResult(invoke, appDetails(), "settingsClosed")
            } catch (again: ActivityNotFoundException) {
                invoke.reject(again.message)
            }
        }
    }

    @ActivityCallback
    private fun settingsClosed(invoke: Invoke, result: ActivityResult) {
        HomeService.refresh(context)
        invoke.resolve(keepRunning.status())
    }

    private fun appDetails(): Intent =
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
            .setData(Uri.parse("package:${context.packageName}"))

    /**
     * Seals the home's own key (the wall tablet's identity) with its Keystore
     * key ([KeySeal]), when the panel starts the home; the home's service
     * reaches [KeySeal] through JNI instead (`android_seal.rs`). Base64 in
     * and out. Rejects with `failed` (it may pass).
     */
    @Command
    fun sealHubKey(invoke: Invoke) {
        val args = invoke.parseArgs(HubKeyArgs::class.java)
        try {
            val plain = Base64.decode(args.key, Base64.NO_WRAP)
            val sealed = KeySeal.sealHubKey(plain)
            plain.fill(0)
            invoke.resolve(JSObject().put("key", Base64.encodeToString(sealed, Base64.NO_WRAP)))
        } catch (error: Exception) {
            Log.w(TAG, "could not seal the home's key: ${error.javaClass.simpleName}")
            invoke.reject("failed")
        }
    }

    /** Opens the home's own key; rejects with `gone` when it never will, `failed` otherwise. */
    @Command
    fun openHubKey(invoke: Invoke) {
        val args = invoke.parseArgs(HubKeyArgs::class.java)
        try {
            val opened = KeySeal.openHubKey(Base64.decode(args.key, Base64.NO_WRAP))
            if (opened.isEmpty()) {
                Log.w(TAG, "the home's key cannot be opened")
                invoke.reject("gone")
                return
            }
            val answer = JSObject().put("key", Base64.encodeToString(opened, Base64.NO_WRAP))
            opened.fill(0)
            invoke.resolve(answer)
        } catch (error: IllegalArgumentException) {
            invoke.reject("gone")
        } catch (error: Exception) {
            Log.w(TAG, "could not open the home's key: ${error.javaClass.simpleName}")
            invoke.reject("failed")
        }
    }
}
