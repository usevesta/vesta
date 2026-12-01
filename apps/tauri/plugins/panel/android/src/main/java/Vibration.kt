// The phone's vibration as the doorbell's notice shows with VESTA on
// screen (`web/src/phone/doorbell.ts`): the wall panel's full-screen
// overlay is not for a phone, and a notice alone is easy to miss.
//
// Two short vibrations, marked as a notification's (`USAGE_NOTIFICATION`),
// so Android applies the phone's own settings for those. In AOSP's
// `VibrationSettings.shouldIgnoreVibration`: nothing with notification
// vibration turned off, nothing in Battery Saver
// (`BATTERY_SAVER_USAGE_ALLOWLIST` leaves notifications out), and nothing
// on silent from Android 13 (Android 12 and older check only ringtones
// against silent). Nothing when Do Not Disturb silences notifications
// (`ZenModeHelper` restricts `OP_VIBRATE` for them). Android would let a notification's vibration
// through from the background too; only the page asks, and only while
// VESTA is on screen. No sound: one through the page would play at the
// media volume, on silent too.

package com.usevesta.panel

import android.content.Context
import android.media.AudioAttributes
import android.os.Build
import android.os.VibrationAttributes
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.util.Log

internal object Vibration {
    private const val TAG = "VestaPanel"

    /** Off, on, off, on (milliseconds): a "ding-dong". */
    private val DOORBELL = longArrayOf(0, 250, 150, 250)

    /** Nothing on a device without a vibrator, and never an error. */
    fun doorbell(context: Context) {
        try {
            val vibrator = vibrator(context) ?: return
            if (!vibrator.hasVibrator()) return
            vibrate(vibrator)
        } catch (error: RuntimeException) {
            Log.w(TAG, "could not vibrate", error)
        }
    }

    @Suppress("DEPRECATION")
    private fun vibrate(vibrator: Vibrator) {
        when {
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU ->
                vibrator.vibrate(
                    VibrationEffect.createWaveform(DOORBELL, -1),
                    VibrationAttributes.createForUsage(VibrationAttributes.USAGE_NOTIFICATION),
                )
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.O ->
                vibrator.vibrate(VibrationEffect.createWaveform(DOORBELL, -1), notification())
            else -> vibrator.vibrate(DOORBELL, -1, notification())
        }
    }

    private fun notification(): AudioAttributes =
        AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_NOTIFICATION).build()

    @Suppress("DEPRECATION")
    private fun vibrator(context: Context): Vibrator? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            context.getSystemService(VibratorManager::class.java)?.defaultVibrator
        } else {
            context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        }
}
