// Whether the system's scanner (Google's ML Kit, which reads through Play
// services in Tauri's barcode-scanner plugin) can read a code right now:
// Play services on the phone and usable, and its code-reading part already
// downloaded. Asked without downloading or installing anything and without
// showing anything; any doubt answers "not now", and the app's own scanner
// reads instead (Rust decides: `src-tauri/src/phone/scan.rs`).
//
// The only file of this plugin that names Google's classes. It compiles
// against them but does not bring them: they come with the barcode-scanner
// plugin. Delete it (and its `compileOnly` line) together with that plugin
// when the app's own scanner becomes the only one.

package org.usevesta.phone

import android.content.Context
import android.content.pm.PackageManager
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailabilityLight
import com.google.android.gms.common.moduleinstall.ModuleInstall
import com.google.android.gms.tasks.Tasks
import com.google.mlkit.vision.barcode.BarcodeScannerOptions
import com.google.mlkit.vision.barcode.BarcodeScanning
import com.google.mlkit.vision.barcode.common.Barcode
import java.util.concurrent.TimeUnit

internal object SystemReader {
    private const val PLAY_SERVICES = "com.google.android.gms"

    /** Play services answers the question in a few milliseconds; this long and it is "not now". */
    private const val ANSWER_WITHIN_MS = 1_000L

    /**
     * `absent` (no Play services), `unavailable` (there, but disabled, out
     * of date or not answering), `not_downloaded` (its code-reading part is
     * not on the phone), or `ready`. Call it off the main thread: it waits
     * for Play services.
     */
    fun state(context: Context): String {
        if (!installed(context)) return "absent"
        return try {
            ask(context)
        } catch (_: Exception) {
            "unavailable"
        } catch (_: LinkageError) {
            // Google's classes are not in the app (the barcode-scanner plugin is gone).
            "unavailable"
        }
    }

    /** Asked of Android, before touching any of Google's code. */
    private fun installed(context: Context): Boolean =
        try {
            context.packageManager.getApplicationInfo(PLAY_SERVICES, 0).enabled
        } catch (_: PackageManager.NameNotFoundException) {
            false
        }

    private fun ask(context: Context): String {
        val usable = GoogleApiAvailabilityLight.getInstance().isGooglePlayServicesAvailable(context)
        if (usable != ConnectionResult.SUCCESS) return "unavailable"
        // A client for the question only: nothing is read with it, so
        // nothing asks for the part to be downloaded.
        val scanner = BarcodeScanning.getClient(
            BarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build(),
        )
        try {
            val answer = Tasks.await(
                ModuleInstall.getClient(context).areModulesAvailable(scanner),
                ANSWER_WITHIN_MS,
                TimeUnit.MILLISECONDS,
            )
            return if (answer.areModulesAvailable()) "ready" else "not_downloaded"
        } finally {
            scanner.close()
        }
    }
}
