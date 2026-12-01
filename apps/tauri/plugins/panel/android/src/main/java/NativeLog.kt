// The Rust side's log, when the home's service starts it before the panel.
//
// Rust writes its log to stderr. An Android app's stdout and stderr go
// nowhere; Tauri sends them to Android's log (tag `RustStdoutStderr`) when
// the panel's first activity starts. A home started by the service, after
// the tablet started or after Android restarted the process, would log
// into nothing until then: this sends them to the same tag first. Once
// Tauri sends them itself, its pipe replaces this one, which then ends.

package com.usevesta.panel

import android.system.ErrnoException
import android.system.Os
import android.util.Log
import java.io.FileDescriptor
import java.io.FileInputStream
import java.io.IOException

internal object NativeLog {
    private const val TAG = "RustStdoutStderr"
    private const val STDOUT = 1
    private const val STDERR = 2

    private var started = false

    /** From now on, if nothing sends them to Android's log yet. */
    @Synchronized
    fun follow() {
        if (started) return
        started = true
        try {
            // The panel opened first: Tauri already sends them.
            if (Os.readlink("/proc/self/fd/$STDERR") != "/dev/null") return
            val (read, write) = Os.pipe()
            Os.dup2(write, STDOUT)
            Os.dup2(write, STDERR)
            Os.close(write)
            Thread({ forward(read) }, "vesta-log").apply { isDaemon = true }.start()
        } catch (error: ErrnoException) {
            Log.w(TAG, "the home's log will not show until the panel opens", error)
        }
    }

    private fun forward(read: FileDescriptor) {
        try {
            FileInputStream(read).bufferedReader().useLines { lines ->
                lines.forEach { Log.i(TAG, it) }
            }
        } catch (error: IOException) {
            Log.w(TAG, "the home's log stopped", error)
        }
    }
}
