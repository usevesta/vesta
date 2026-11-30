// Starts the home when the tablet has started: the home's service starts
// the home itself (HomeService), with nothing opened and whether or not
// VESTA is the tablet's Home screen.
//
// Android sends BOOT_COMPLETED once the person's storage is unlocked: at
// once on a tablet without a screen lock (a wall panel), after the first
// unlock otherwise (the home's folder is encrypted until then). Starting a
// `connectedDevice` foreground service from it is allowed, Android 15
// included.
//
// Off in the manifest: the phone's build shares this plugin and has no home
// to start. The wall tablet turns it on once its home has run ([enable]),
// so a tablet starts the home only once it is one; Android keeps the
// setting across restarts and updates.

package com.usevesta.panel

import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log

class HomeStarter : BroadcastReceiver() {
    companion object {
        private const val TAG = "VestaHome"

        /** From now on the home starts with the tablet. */
        fun enable(context: Context) {
            val component = ComponentName(context, HomeStarter::class.java)
            val packages = context.packageManager
            val on = PackageManager.COMPONENT_ENABLED_STATE_ENABLED
            if (packages.getComponentEnabledSetting(component) == on) return
            // Written at once (13+): a restart soon after must not lose it.
            val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                PackageManager.DONT_KILL_APP or PackageManager.SYNCHRONOUS
            } else {
                PackageManager.DONT_KILL_APP
            }
            packages.setComponentEnabledSetting(component, on, flags)
            Log.i(TAG, "the home will start when the tablet starts")
        }
    }

    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED) return
        Log.i(TAG, "the tablet has started: starting the home")
        try {
            HomeService.start(context)
        } catch (error: Exception) {
            // ForegroundServiceStartNotAllowedException, should Android or
            // the tablet's maker refuse it after all.
            Log.e(TAG, "could not start the home when the tablet started", error)
        }
    }
}
