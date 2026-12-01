// The foreground service that runs the home on the wall tablet.
//
// The home (the hub, and its link to phones) runs in this app's process,
// one per process, started by whichever comes first: the panel (Tauri
// starts our Rust side with the first activity) or this service, through
// the library's second entry point (NativeHome). Each time it starts, this
// service asks for the home: the one running, or a new one. So the home
// runs with nothing opened:
// - when the tablet has started, and when a new version of the app is
//   installed (HomeStarter, once the home has run here);
// - when Android starts this service again in a new process after the old
//   one died (a crash, Android or the tablet's maker killing it): it is
//   sticky;
// - and when the panel asks, right after its own home started (the service
//   finds it running).
//
// It keeps the process at foreground priority while the home runs, so
// Android does not freeze it, kill it or cut its network when the screen is
// off or the app is in the background, holds the locks the home needs, and
// shows the quiet notice that says so; it goes when the home stops. If the
// home cannot start, it says so ("Your home stopped on this screen"), never
// that it runs.

package org.usevesta.panel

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
        private const val ACTION_START = "org.usevesta.panel.action.START_HOME"
        /** The panel asked: its home runs in this process already. */
        private const val EXTRA_FROM_PANEL = "org.usevesta.panel.extra.FROM_PANEL"
        private const val LOCK_TAG = "vesta:home"

        /**
         * The home runs and a live instance of this service keeps it
         * running ([keeping]): it shows the notice and tells the home when
         * the network changes. A fresh process starts with `false`.
         */
        @Volatile
        internal var hubRunning = false
            private set

        /** Told when Android stops this service while the home still runs. */
        @Volatile
        internal var onStoppedByAndroid: (() -> Unit)? = null

        /**
         * Keep the home running, starting it if it is not: from the panel,
         * whose home has just started ([fromPanel]), and when the tablet has
         * started ([HomeStarter]). Throws if Android refuses a foreground
         * service now (Android 12+, from the background).
         */
        fun start(context: Context, fromPanel: Boolean = false) {
            manager(context)?.cancel(STOPPED_NOTIFICATION)
            val intent = Intent(context, HomeService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_FROM_PANEL, fromPanel)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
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

        /** "Starting your home on this screen": until the Rust side answers. */
        private fun starting(context: Context): Notification =
            builder(context)
                .setContentTitle(context.getString(R.string.vesta_home_starting))
                .setOngoing(true)
                .setCategory(Notification.CATEGORY_SERVICE)
                .build()

        /** "Your home is running on this screen": only while the home runs. */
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

        /** Tapping a notice opens the panel (which starts the home if needed). */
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
    private var network: NetworkWatch? = null
    private val handler = Handler(Looper.getMainLooper())

    // On the main thread only.
    /** This instance keeps the home running (its waiter, network watch, locks). */
    private var keeping = false
    private var starting = false
    private var stoppingOnPurpose = false
    private var destroyed = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Started by the panel or when the tablet started (ACTION_START), or
        // by Android again in a new process after the old one died (no
        // intent): in every case foreground first, whatever happens next,
        // or Android stops the app.
        if (intent == null) Log.i(TAG, "restarted by Android: starting the home")
        if (!goForeground(if (keeping) running(this) else starting(this))) {
            val fromPanel = intent?.getBooleanExtra(EXTRA_FROM_PANEL, false) == true
            if (!keeping && !starting && !fromPanel) {
                // Nothing runs the home now, and it would not stay running
                // here: say it stopped, never that it runs.
                manager(this)?.notify(STOPPED_NOTIFICATION, stopped(this))
            }
            // The panel's home keeps running while the panel shows,
            // without the protection.
            stoppingOnPurpose = true
            stopSelf()
            return START_NOT_STICKY
        }
        if (!keeping && !starting) startHome()
        return START_STICKY
    }

    /** Foreground with [notification], then the locks. False if Android refused. */
    private fun goForeground(notification: Notification): Boolean {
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
            // from the background without an exemption) or a
            // SecurityException (a missing permission).
            Log.e(TAG, "could not keep the home running in the foreground", error)
            return false
        }
        acquireLocks()
        return true
    }

    /** The home, from the Rust side, off the main thread (it takes a moment). */
    private fun startHome() {
        starting = true
        NativeLog.follow()
        val dataDir = dataDir.absolutePath
        val context = applicationContext
        Thread({
            val started = try {
                NativeHome.start(dataDir, context)
            } catch (error: LinkageError) {
                // Not the wall tablet's build: there is no home in it.
                Log.e(TAG, "this app has no home to run", error)
                false
            }
            handler.post { started(started) }
        }, "vesta-home-start").start()
    }

    private fun started(ok: Boolean) {
        starting = false
        if (!ok) {
            Log.w(TAG, "the home cannot run (the app's log says why)")
            manager(this)?.notify(STOPPED_NOTIFICATION, stopped(this))
            stoppingOnPurpose = true
            stopSelf()
            return
        }
        if (destroyed) {
            // Android stopped this service while the home was starting
            // (this runs all the same: onDestroy leaves it queued).
            stoppedByAndroid()
            return
        }
        keeping = true
        hubRunning = true
        HomeStarter.enable(this)
        manager(this)?.notify(NOTIFICATION, running(this))
        network = NetworkWatch(this) { NativeHome.networkChanged() }.also { it.start() }
        Thread({
            NativeHome.waitUntilStopped()
            handler.post { homeStopped() }
        }, "vesta-home").apply { isDaemon = true }.start()
    }

    /** The home stopped (the app closed it, or it failed): the notice goes. */
    private fun homeStopped() {
        // Only the instance that waited: a later one keeps its own.
        if (!keeping) return
        keeping = false
        hubRunning = false
        Log.i(TAG, "the home stopped")
        stoppingOnPurpose = true
        stopSelf()
    }

    /** The home must not keep running behind a notice that is gone. */
    private fun stoppedByAndroid() {
        Log.w(TAG, "stopped by Android while the home was running")
        keeping = false
        hubRunning = false
        Thread({ NativeHome.stop() }, "vesta-home-stop").start()
        onStoppedByAndroid?.invoke()
    }

    /**
     * What the home needs with the screen off, all night: the CPU (it answers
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
        // What is queued for this instance still runs and sees `destroyed`:
        // a home that finished starting meanwhile must be stopped too.
        destroyed = true
        network?.stop()
        network = null
        releaseLocks()
        // Not stopped because the home stopped: Android stopped it (the
        // person in "Active apps", or Android itself).
        if (keeping && !stoppingOnPurpose) stoppedByAndroid()
        // Whatever happens to the home now, this instance no longer keeps
        // it: the next one to start asks for it again.
        if (keeping) {
            keeping = false
            hubRunning = false
        }
        super.onDestroy()
    }
}
