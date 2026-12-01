// The link in the code on the wall panel, when it reaches the app through
// Android rather than the app's own scanner: the phone's camera app (or any
// app) opens https://pair.usevesta.org/p#… (`pairing.md`, "QR payload").
//
// The link holds a single-use secret: it is handed to Rust as it is, never
// logged, never shown, and taken out of the activity's intent so a
// recreated activity does not offer it again. Rust reads it strictly, the
// host again included (`vesta-link`, `payload.rs`); here it only has to
// look like one.

package com.usevesta.phone

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager

object PairingLinks {
    /**
     * The pairing domain, the only host the app claims and reads links on
     * (`PAIRING_DOMAIN` in `vesta-link`; `vesta-link/tests/pairing_domain.rs`
     * checks that this, the manifest and Rust agree).
     */
    const val HOST = "pair.usevesta.org"
    const val PATH = "/p"

    /** `AndroidManifest.xml`: the activity alias that carries the link filter. */
    private const val ALIAS = "com.usevesta.phone.PairingLink"

    /**
     * Makes sure Android hands this app the links (the alias is enabled in
     * the manifest; this undoes anything that turned it off). Kept across
     * restarts; setting it again is free.
     */
    fun enable(context: Context) {
        val alias = ComponentName(context.packageName, ALIAS)
        val wanted = PackageManager.COMPONENT_ENABLED_STATE_ENABLED
        if (context.packageManager.getComponentEnabledSetting(alias) != wanted) {
            context.packageManager.setComponentEnabledSetting(alias, wanted, PackageManager.DONT_KILL_APP)
        }
    }

    /** The pairing link `intent` carries, or `null`. */
    fun from(intent: Intent?): String? {
        if (intent?.action != Intent.ACTION_VIEW) return null
        val data = intent.data ?: return null
        val ok = data.scheme.equals("https", ignoreCase = true) &&
            data.host.equals(HOST, ignoreCase = true) &&
            data.path == PATH &&
            !data.encodedFragment.isNullOrEmpty()
        return if (ok) data.toString() else null
    }

    /** The same intent without its link. */
    fun without(intent: Intent): Intent = Intent(intent).setData(null)
}
