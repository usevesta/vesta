package com.usevesta.panel

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.util.Log

/**
 * The kind of network the device uses for the internet, as Android says it
 * (`ConnectivityManager.registerDefaultNetworkCallback`), told to Rust as a
 * `{"kind": "network", "network": "local" | "mobile" | "unknown"}` panel
 * event each time the network in use changes (another network, or another
 * kind), never for every change of signal or bandwidth.
 *
 * "mobile" only while no Wi-Fi or Ethernet network is connected at all, in
 * use or not: a home whose internet is down leaves the phone on its Wi-Fi
 * with mobile data in use, and the home network must still be tried there.
 *
 * - The phone's app: on mobile data it tries its home through its relays at
 *   once and sends nothing to home-network addresses (`set_network`).
 * - The wall tablet: the home's link looks at its paths again
 *   (`network_change`), told by the home's service ([HomeService]), which
 *   runs whenever the home does, with or without the panel.
 */
class NetworkWatch(context: Context, private val tell: (String) -> Unit) {
    companion object {
        private const val TAG = "VestaNetwork"

        /** Wi-Fi or Ethernet: there may be a home network. */
        private fun isLocal(caps: NetworkCapabilities): Boolean =
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)

        /**
         * What to tell for the network in use (`caps`, `null`: none), with
         * `localConnected`: a Wi-Fi or Ethernet network is connected.
         */
        fun kindOf(caps: NetworkCapabilities?, localConnected: Boolean): String = when {
            caps == null -> "unknown"
            isLocal(caps) -> "local"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) && !localConnected -> "mobile"
            else -> "unknown"
        }
    }

    private val manager = context.getSystemService(ConnectivityManager::class.java)

    /** The network in use and what it is, as Android last said. */
    private var network: Network? = null
    private var caps: NetworkCapabilities? = null

    /** The Wi-Fi and Ethernet networks connected now, in use or not. */
    private val locals = HashSet<Network>()

    /** The kind of the network in use now, as last told. */
    @Volatile
    var kind: String = "unknown"
        private set

    private val inUse = object : ConnectivityManager.NetworkCallback() {
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            useNetwork(network, caps)
        }

        override fun onLost(network: Network) {
            lostNetwork(network)
        }
    }

    private val local = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            localChanged(network, connected = true)
        }

        override fun onLost(network: Network) {
            localChanged(network, connected = false)
        }
    }

    @Synchronized
    private fun useNetwork(next: Network, nextCaps: NetworkCapabilities) {
        val before = network
        network = next
        caps = nextCaps
        report(before)
    }

    @Synchronized
    private fun lostNetwork(lost: Network) {
        if (lost != network) return
        network = null
        caps = null
        report(lost)
    }

    @Synchronized
    private fun localChanged(changed: Network, connected: Boolean) {
        if (connected) locals.add(changed) else locals.remove(changed)
        report(network)
    }

    /** Tells the kind now, if the network in use (was `before`) or its kind changed. */
    private fun report(before: Network?) {
        val next = kindOf(caps, locals.isNotEmpty())
        if (network == before && next == kind) return
        kind = next
        tell(next)
    }

    /**
     * The Wi-Fi and Ethernet networks first, so mobile data in use is never
     * told as "mobile" for a moment while one is connected. Without either
     * callback the kind stays "unknown" and the phone tries its home
     * network first everywhere, as before: slower away from home, never
     * wrong.
     */
    fun start() {
        val manager = manager ?: return
        try {
            // Every Wi-Fi or Ethernet network, with or without internet.
            val request = NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
            manager.registerNetworkCallback(request, local)
        } catch (error: RuntimeException) {
            Log.w(TAG, "cannot follow the Wi-Fi networks", error)
            return
        }
        try {
            manager.registerDefaultNetworkCallback(inUse)
        } catch (error: RuntimeException) {
            Log.w(TAG, "cannot follow the network in use", error)
        }
    }

    /** No more telling (the home's service, once the home has stopped). */
    fun stop() {
        val manager = manager ?: return
        for (callback in listOf(local, inUse)) {
            try {
                manager.unregisterNetworkCallback(callback)
            } catch (error: IllegalArgumentException) {
                // Never registered (start could not).
            }
        }
    }
}
