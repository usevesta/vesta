// What Android lets the home do while the screen is off, as the panel's
// settings show it ("This screen"). The JSON matches `KeepRunning` in
// `apps/tauri/src-tauri/src/kiosk/mod.rs` (snake_case values).

package com.usevesta.panel

import android.app.NotificationManager
import android.content.Context
import android.os.Build
import android.os.PowerManager
import app.tauri.plugin.JSObject
import org.json.JSONObject

internal class KeepRunning(private val context: Context) {
    companion object {
        const val ALLOWED = "allowed"
        const val ASK = "ask"
        const val REFUSED = "refused"

        const val ASKED_NOTICE = "asked_notice"
        const val ASKED_BATTERY = "asked_battery"
        /** The person said no to VESTA as the Home screen last time. */
        const val REFUSED_HOME = "refused_home"

        private const val PREFS = "vesta_panel"
    }

    private val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun status(): JSObject {
        val status = JSObject()
        status.put("notice", notice())
        status.put("battery", battery())
        status.put(
            "open_on_start",
            if (HomeScreen.available(context)) HomeScreen.isOn(context) else JSONObject.NULL,
        )
        return status
    }

    /** The quiet notice that the home is running (and that it stopped). */
    fun notice(): String = when {
        noticeAllowed() -> ALLOWED
        // Only Android 13+ asks; before that notifications are on unless
        // the person turned them off in the system settings.
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && !asked(ASKED_NOTICE) -> ASK
        else -> REFUSED
    }

    fun noticeAllowed(): Boolean =
        context.getSystemService(NotificationManager::class.java)?.areNotificationsEnabled() ?: false

    /** Android's battery saving, which may pause the home with the screen off. */
    fun battery(): String = when {
        batteryAllowed() -> ALLOWED
        !asked(ASKED_BATTERY) -> ASK
        else -> REFUSED
    }

    private fun batteryAllowed(): Boolean =
        context.getSystemService(PowerManager::class.java)
            ?.isIgnoringBatteryOptimizations(context.packageName) ?: false

    fun asked(key: String): Boolean = prefs.getBoolean(key, false)

    fun markAsked(key: String) = setAsked(key, true)

    fun setAsked(key: String, asked: Boolean) {
        prefs.edit().putBoolean(key, asked).apply()
    }
}
