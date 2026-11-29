// The foreground service that keeps the home running on the wall tablet.
//
// The hub itself runs in this app's process, started by the Rust side when
// the panel first opens (Tauri starts our Rust code with the first
// activity). This service does not start the hub: it keeps the process at
// foreground priority while the hub runs, so Android does not freeze it,
// kill it or cut its network when the screen is off or the app is in the
// background, and it shows the quiet notice that says so. The Rust side
// starts it right after the hub starts and stops it when the hub stops
// (`PanelPlugin.startHome` / `stopHome`).

package com.usevesta.panel

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.util.Log

class HomeService : Service() {
    companion object {
        private const val TAG = "VestaHome"
        private const val CHANNEL = "vesta_home"
        private const val NOTIFICATION = 1
        /**
         * Its own id: Android cancels the foreground notice's id when the
         * service stops, also in a process it restarted.
         */
        private const val STOPPED_NOTIFICATION = 2
        private const val ACTION_START = "com.usevesta.panel.action.START_HOME"
        private const val LOCK_TAG = "vesta:home"

        /**
         * How long a service that Android restarted on its own waits for the
         * hub to start in the new process (it does when VESTA opens by itself
         * when the tablet starts, see `HomeScreen`) before it says the home
         * stopped.
         */
        private const val STOPPED_GRACE_MS = 15_000L

        /**
         * The hub runs in this process. Set only by [start] and [stop], which
         * the Rust side calls (through the plugin) when it starts and stops
         * the hub; a fresh process always starts with `false`.
         */
        @Volatile
        internal var hubRunning = false
            private set

        /** Told when Android stops this service while the hub still runs. */
        @Volatile
        internal var onStoppedByAndroid: (() -> Unit)? = null

        /** The hub has started: keep it running and say so. */
        fun start(context: Context) {
            hubRunning = true
            manager(context)?.cancel(STOPPED_NOTIFICATION)
            val intent = Intent(context, HomeService::class.java).setAction(ACTION_START)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        /** The hub has stopped on purpose: drop the notice and the locks. */
        fun stop(context: Context) {
            hubRunning = false
            context.stopService(Intent(context, HomeService::class.java))
        }

        /** Shows the notice again, e.g. once notifications are allowed. */
        fun refresh(context: Context) {
            if (hubRunning) {
                manager(context)?.notify(NOTIFICATION, running(context))
            }
        }

        private fun manager(context: Context): NotificationManager? =
            context.getSystemService(NotificationManager::class.java)

        private fun channel(context: Context) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
            val channel = NotificationChannel(
                CHANNEL,
                context.getString(R.string.vesta_channel_name),
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = context.getString(R.string.vesta_channel_description)
                setShowBadge(false)
            }
            manager(context)?.createNotificationChannel(channel)
        }

        private fun builder(context: Context): Notification.Builder {
            channel(context)
            @Suppress("DEPRECATION")
            val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                Notification.Builder(context, CHANNEL)
            } else {
                Notification.Builder(context).setPriority(Notification.PRIORITY_LOW)
            }
            builder
                .setSmallIcon(R.drawable.vesta_notification)
                .setShowWhen(false)
                .setLocalOnly(true)
            openPanel(context)?.let { builder.setContentIntent(it) }
            return builder
        }

        /** "Your home is running on this screen": only while the hub runs. */
        private fun running(context: Context): Notification =
            builder(context)
                .setContentTitle(context.getString(R.string.vesta_home_running))
                .setOngoing(true)
                .setCategory(Notification.CATEGORY_SERVICE)
                .build()

        /** "Your home stopped on this screen. Tap to start it again." */
        private fun stopped(context: Context): Notification =
            builder(context)
                .setContentTitle(context.getString(R.string.vesta_home_stopped))
                .setContentText(context.getString(R.string.vesta_home_stopped_tap))
                .setAutoCancel(true)
                .setCategory(Notification.CATEGORY_STATUS)
                .build()

        /** Tapping the notice opens the panel (which starts the home if needed). */
        private fun openPanel(context: Context): PendingIntent? {
            val launch = context.packageManager.getLaunchIntentForPackage(context.packageName)
                ?: return null
            return PendingIntent.getActivity(
                context,
                0,
                launch,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
        }
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private val handler = Handler(Looper.getMainLooper())
    private var stoppingOnPurpose = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_START) {
            // Started with startForegroundService: go to the foreground first,
            // whatever happens next, or Android stops the app.
            if (!goForeground()) {
                stoppingOnPurpose = true
                stopSelf()
                return START_NOT_STICKY
            }
            if (!hubRunning) {
                // The hub stopped again before this ran.
                stoppingOnPurpose = true
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        // Android restarted this service in a new process after the old one
        // died. Our Rust side only starts with the panel, so the home is not
        // running here unless the panel opens in the meantime.
        // (Android 15 does not let it open the panel from here, not even as
        // the tablet's Home screen: "Background activity launch blocked".)
        Log.w(TAG, "restarted by Android without the home")
        handler.postDelayed({
            if (!hubRunning) {
                manager(this)?.notify(STOPPED_NOTIFICATION, stopped(this))
                stoppingOnPurpose = true
                stopSelf()
            }
        }, STOPPED_GRACE_MS)
        return START_NOT_STICKY
    }

    /** Foreground with the notice, then the locks. False if Android refused. */
    private fun goForeground(): Boolean {
        val notification = running(this)
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(
                    NOTIFICATION,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
                )
            } else {
                startForeground(NOTIFICATION, notification)
            }
        } catch (error: Exception) {
            // ForegroundServiceStartNotAllowedException (Android 12+, started
            // from the background) or a SecurityException (a missing
            // permission). The hub keeps running, without the protection.
            Log.e(TAG, "could not keep the home running in the foreground", error)
            return false
        }
        acquireLocks()
        return true
    }

    /**
     * What the hub needs with the screen off, all night: the CPU (it answers
     * the panel and phones, and asks devices for their state), and Wi-Fi
     * packets sent to everyone (devices announce themselves by broadcast or
     * multicast, which Wi-Fi drops while the screen is off unless asked).
     * The tablet is a wall appliance on mains power.
     */
    private fun acquireLocks() {
        if (wakeLock == null) {
            val power = getSystemService(PowerManager::class.java)
            wakeLock = power?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, LOCK_TAG)?.apply {
                setReferenceCounted(false)
                acquire()
            }
        }
        val wifi = applicationContext.getSystemService(WifiManager::class.java) ?: return
        try {
            if (multicastLock == null) {
                multicastLock = wifi.createMulticastLock(LOCK_TAG).apply {
                    setReferenceCounted(false)
                    acquire()
                }
            }
            if (wifiLock == null) {
                // Keeps Wi-Fi out of power save with the screen off up to
                // Android 13; Android 14+ treats it as a low-latency lock,
                // which only applies with the screen on.
                @Suppress("DEPRECATION")
                wifiLock = wifi.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, LOCK_TAG).apply {
                    setReferenceCounted(false)
                    acquire()
                }
            }
        } catch (error: Exception) {
            Log.w(TAG, "could not hold the Wi-Fi locks", error)
        }
    }

    private fun releaseLocks() {
        wakeLock?.takeIf { it.isHeld }?.release()
        wakeLock = null
        multicastLock?.takeIf { it.isHeld }?.release()
        multicastLock = null
        wifiLock?.takeIf { it.isHeld }?.release()
        wifiLock = null
    }

    override fun onDestroy() {
        handler.removeCallbacksAndMessages(null)
        releaseLocks()
        if (hubRunning && !stoppingOnPurpose) {
            // Not stopped by the Rust side, which stops the hub first: the
            // hub must not keep running behind a notice that is gone.
            Log.w(TAG, "stopped by Android while the home was running")
            onStoppedByAndroid?.invoke()
        }
        super.onDestroy()
    }
}
