// The home in the app's Rust library, for the home's service: the second
// way into the library besides Tauri's own (which starts with the panel's
// first activity). The Rust side is `apps/tauri/src-tauri/src/entry.rs`
// (the exported functions, argument conversion only) and
// `android_service.rs`: one home per process, whoever starts it first, the
// service or the panel.
//
// Only the wall tablet's build (`--features hub`) has these functions; the
// phone's build never starts the service, so never loads this.

package org.usevesta.panel

import android.content.Context

internal object NativeHome {
    init {
        // The app's library, the one Tauri loads for the panel (its crate's
        // `[lib] name`); loading it again later is a no-op.
        System.loadLibrary("vesta_app_lib")
    }

    /**
     * Starts the home kept in [dataDir] (the app's data folder: the one
     * Tauri gives the panel), or finds it running. Blocks while it starts;
     * false if it cannot run (the log says why). [context] must be the
     * application context: the library keeps it for the process's life and
     * gives it to the native libraries that read Android through it (DNS
     * servers, network interfaces), as Tauri does with the first activity.
     */
    @JvmStatic external fun start(dataDir: String, context: Context): Boolean

    /** Blocks until the home running now has stopped (at once if none runs). */
    @JvmStatic external fun waitUntilStopped()

    /** Stops the home (blocks while it stops, a few seconds at most). */
    @JvmStatic external fun stop()

    /** The network in use changed: the link to phones looks again. */
    @JvmStatic external fun networkChanged()
}
