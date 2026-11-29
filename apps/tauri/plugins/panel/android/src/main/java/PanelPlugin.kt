// The panel window and the home behind it, on Android. Called from Rust
// only (`tauri-plugin-vesta-panel`); the plugin has no permissions, so the
// page cannot reach these commands.

package com.usevesta.panel

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Log
import android.view.WindowManager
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

@InvokeArg
class KeepScreenOnArgs {
    var on: Boolean = false
}

@InvokeArg
class OpenOnStartArgs {
    var on: Boolean = false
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
         * `{"kind": "shown" | "moved" | "home_stopped"}`.
         */
        const val PANEL_EVENT = "panel"
    }

    private val context = activity.applicationContext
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
    }

    override fun onResume(activity: AppCompatActivity) {
        current = activity
        if (activities.none { it === activity }) activities.add(activity)
        val older = activities.filter { it !== activity }
        if (older.isEmpty()) {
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
        if (!activity.isChangingConfigurations && activities.isNotEmpty()) {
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

    /** The hub has started: the foreground service keeps it running. */
    @Command
    fun startHome(invoke: Invoke) {
        try {
            HomeService.start(context)
            invoke.resolve()
        } catch (error: Exception) {
            // ForegroundServiceStartNotAllowedException: not in the foreground.
            Log.e(TAG, "could not start the home's service", error)
            invoke.reject(error.message)
        }
    }

    /** The hub has stopped. */
    @Command
    fun stopHome(invoke: Invoke) {
        HomeService.stop(context)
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
}
