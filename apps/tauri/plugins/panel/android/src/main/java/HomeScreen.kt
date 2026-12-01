// "Open VESTA when this tablet starts": VESTA as the tablet's Home screen.
//
// Without Device Owner, the only way Android itself shows the panel again
// after a power cut, and brings it back if its process dies, is VESTA
// being the default Home app: Android starts the Home app once the tablet
// has started and restarts it whenever it is gone. The Home entry is an
// activity-alias of the panel's activity (AndroidManifest.xml), disabled
// until the person turns the setting on, so installing VESTA never changes
// the tablet's Home button by itself. Turning it off disables the alias
// again, and Android goes back to the tablet's own Home screen.

package org.usevesta.panel

import android.app.role.RoleManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings

internal object HomeScreen {
    /** `<activity-alias>` in AndroidManifest.xml. */
    private const val ALIAS = "org.usevesta.panel.HomeScreen"

    private fun alias(context: Context) = ComponentName(context.packageName, ALIAS)

    /** False where there is no Home screen to replace (e.g. a TV). */
    fun available(context: Context): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val roles = context.getSystemService(RoleManager::class.java) ?: return false
            return roles.isRoleAvailable(RoleManager.ROLE_HOME)
        }
        return true
    }

    /** Whether the tablet's Home button shows VESTA right now. */
    fun isOn(context: Context): Boolean = aliasEnabled(context) && isDefault(context)

    private fun aliasEnabled(context: Context): Boolean =
        context.packageManager.getComponentEnabledSetting(alias(context)) ==
            PackageManager.COMPONENT_ENABLED_STATE_ENABLED

    private fun isDefault(context: Context): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val roles = context.getSystemService(RoleManager::class.java) ?: return false
            return roles.isRoleHeld(RoleManager.ROLE_HOME)
        }
        val home = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
        val resolved = context.packageManager.resolveActivity(home, PackageManager.MATCH_DEFAULT_ONLY)
        return resolved?.activityInfo?.packageName == context.packageName
    }

    /** Offers VESTA to Android as a Home screen, or takes the offer back. */
    fun offer(context: Context, on: Boolean) {
        val state = if (on) {
            PackageManager.COMPONENT_ENABLED_STATE_ENABLED
        } else {
            PackageManager.COMPONENT_ENABLED_STATE_DISABLED
        }
        // Written to disk at once where Android allows it (13+): otherwise
        // a power cut soon after the change can undo it.
        val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            PackageManager.DONT_KILL_APP or PackageManager.SYNCHRONOUS
        } else {
            PackageManager.DONT_KILL_APP
        }
        context.packageManager.setComponentEnabledSetting(alias(context), state, flags)
    }

    /**
     * Android's own question: the "Set VESTA as your default home app?"
     * dialog, or the system's Home app setting after a "no" (Android stops
     * showing the dialog once the person asks it to).
     */
    fun request(context: Context, refusedBefore: Boolean): Intent {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && !refusedBefore) {
            val roles = context.getSystemService(RoleManager::class.java)
            if (roles != null) return roles.createRequestRoleIntent(RoleManager.ROLE_HOME)
        }
        return Intent(Settings.ACTION_HOME_SETTINGS)
    }

    /** After Android's question: if the answer was no, leave the tablet as it was. */
    fun settle(context: Context) {
        if (!isDefault(context)) offer(context, false)
    }
}
