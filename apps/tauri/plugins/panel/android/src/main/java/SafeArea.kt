// The panel's safe area on Android.
//
// Tauri's activity draws edge to edge: the page fills the whole screen,
// under the status bar, the navigation bar (gesture handle, three buttons
// or the tablet's taskbar) and any display cutout, and the page keeps its
// controls clear of them with CSS `env(safe-area-inset-*)` (with
// `viewport-fit=cover`), as it does on an iPad. Android's WebView fills
// those values from a display cutout only, never from the system bars, so
// they read 0 and the page's bottom buttons sit on the gesture bar.
//
// This hands the WebView the bars as the safe insets of a display cutout,
// which is exactly what it reads: the page's own `env()` padding then comes
// out right, and its backgrounds still reach the screen's edges. The web
// code is the same on every device. It follows every change Android
// reports (rotation, gesture or three-button navigation, the taskbar).
//
// The keyboard: drawing edge to edge, Android no longer makes room for it,
// so the WebView is given the space above it (like `adjustResize`), and the
// part of the navigation bar the keyboard covers is no longer an inset.
//
// Before Android 10 a WebView cannot be handed a cutout this way: there
// the page is laid out inside the bars instead (`env()` reads 0, rightly).

package org.usevesta.panel

import android.graphics.Rect
import android.os.Build
import android.view.View
import android.view.ViewGroup
import androidx.core.graphics.Insets
import androidx.core.view.DisplayCutoutCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import kotlin.math.max

internal object SafeArea {
    private val BARS = WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
    private val KEYBOARD = WindowInsetsCompat.Type.ime()

    /** From now on, for an activity's content (the panel's WebView). */
    fun follow(content: ViewGroup) {
        ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
            apply(view as ViewGroup, insets)
        }
        refresh(content)
    }

    /**
     * Again, for a WebView put in after the activity started (each time
     * the panel window opens): see `PanelPlugin.prepare`.
     */
    fun refresh(content: View) {
        ViewCompat.requestApplyInsets(content)
    }

    private fun apply(content: ViewGroup, insets: WindowInsetsCompat): WindowInsetsCompat {
        val bars = insets.getInsets(BARS)
        val keyboard = insets.getInsets(KEYBOARD).bottom
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            content.setPadding(bars.left, bars.top, bars.right, max(bars.bottom, keyboard))
            return WindowInsetsCompat.CONSUMED
        }
        content.setPadding(0, 0, 0, keyboard)
        val safe = Rect(bars.left, bars.top, bars.right, max(bars.bottom - keyboard, 0))
        val forPage = WindowInsetsCompat.Builder(insets)
            // Only the cutout: a WebView that one day reads the bars itself
            // must not count them twice, and the keyboard is handled above.
            .setInsets(WindowInsetsCompat.Type.systemBars(), Insets.NONE)
            .setInsets(KEYBOARD, Insets.NONE)
            .setDisplayCutout(DisplayCutoutCompat(safe, null))
            .build()
        for (i in 0 until content.childCount) {
            ViewCompat.dispatchApplyWindowInsets(content.getChildAt(i), forPage)
        }
        return WindowInsetsCompat.CONSUMED
    }
}
