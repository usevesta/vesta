// The phone's Bluetooth Low Energy, lent to its home for one "Something
// new" flow (`docs/architecture/new-devices.md`, "The borrowed radio").
// Called from Rust only (`phone/radio.rs` in the app, through PhonePlugin's
// `radio*` commands), never from the page. The link in Rust narrows what
// the home asks to the phone's rules first; this side holds them too
// (RadioRules.kt):
// - one lending at a time ([begin]), ended by Rust or by the app leaving
//   the screen ([end]); every operation names its lending, and one of a
//   lending that ended is refused;
// - one device at a time, connected without pairing: a device the phone is
//   bonded with is refused, so is one that offers a standard profile beyond
//   the generic ones, and an operation that needs pairing; a bond with a
//   device of the lending, while it lasts, ends the lending (checked around
//   every operation and by Android's broadcast; Android may show its own
//   prompt for a moment: not verified on a real phone);
// - at most 512 bytes an operation, scans of at most 30 s;
// - nothing it carries is logged (it may be the home's Wi-Fi password).
//
// Each operation blocks its caller (PhonePlugin runs them on a thread of
// their own) until GATT's callback answers or its time is up; ending the
// lending answers it at once.

package org.usevesta.phone

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothStatusCodes
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.os.ParcelUuid
import android.util.Log
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

/** Why an operation did nothing: its `code` reaches Rust as-is. */
class RadioFailure(val code: String) : Exception(code) {
    companion object {
        const val GONE = "gone"
        const val OUT_OF_REACH = "out_of_reach"
        const val TIMEOUT = "timeout"
        const val REFUSED = "refused"
        const val OFF = "bluetooth_off"
    }
}

/** One advertisement heard: the device's handle stays in the app's Rust. */
class RadioHeard(
    val device: String,
    val manufacturerData: List<Pair<Int, ByteArray>>,
    val services: List<UUID>,
    val rssi: Int,
)

/** A service of the device connected, with its characteristics. */
class RadioService(val uuid: UUID, val characteristics: List<UUID>)

/**
 * The phone's Bluetooth. `onBond` is called (on Android's main thread)
 * when a bond with a device of the lending open ended that lending.
 */
@SuppressLint("MissingPermission") // asked first, by PhonePlugin.radioPermission
class Radio(private val context: Context, private val onBond: () -> Unit) {
    companion object {
        private const val TAG = "VestaRadio"
        private const val STEP_MS = 10_000L
        /** The largest ATT MTU there is; the device's answer decides. */
        private const val ASK_MTU = 517
        /** The ATT MTU before any is negotiated. */
        private const val FIRST_MTU = 23
    }

    // Everything below is guarded by `lock`.
    private val lock = Any()
    private var lendings = 0L
    /** The lending open now, if any. */
    private var open: Long? = null
    /** The devices connected in the lending open, or the last one. */
    private val watched = HashSet<String>()
    private var gatt: BluetoothGatt? = null
    private var remote: BluetoothDevice? = null
    private var mtu = FIRST_MTU
    private var pending: CompletableFuture<Any?>? = null
    private var scanStop: CountDownLatch? = null
    private var bondWatch: BroadcastReceiver? = null

    private fun adapter(): BluetoothAdapter {
        val manager = context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager
        val adapter = manager?.adapter ?: throw RadioFailure(RadioFailure.OFF)
        if (!adapter.isEnabled) throw RadioFailure(RadioFailure.OFF)
        return adapter
    }

    /** Whether Bluetooth is there and on. */
    fun ready(): Boolean = try {
        adapter()
        true
    } catch (_: RadioFailure) {
        false
    }

    /** Opens a new lending, ending any other; its number. */
    fun begin(): Long {
        end(null)
        watchBonds()
        return synchronized(lock) {
            lendings += 1
            open = lendings
            watched.clear()
            lendings
        }
    }

    /**
     * Ends `lending` (any lending with `null`): a scan ends, the device is
     * let go, and nothing more is done for it. Whether one was open.
     */
    fun end(lending: Long?): Boolean {
        val (was, latch) = synchronized(lock) {
            if (open == null || (lending != null && open != lending)) return false
            open = null
            val latch = scanStop
            scanStop = null
            true to latch
        }
        latch?.countDown()
        close()
        return was
    }

    /** Whether `lending` is the one open. */
    fun isOpen(lending: Long): Boolean = synchronized(lock) { open == lending }

    /** Throws unless `lending` is open; call it holding `lock`. */
    private fun mustBeOpen(lending: Long) {
        if (open != lending) throw RadioFailure(RadioFailure.GONE)
    }

    /**
     * Listens for advertisements carrying one of `ids` (manufacturer ids)
     * or `services`, at most [RadioRules.MAX_SCAN_MS]. Android scans
     * actively, so scan responses come too.
     */
    fun scan(lending: Long, ids: Set<Int>, services: Set<UUID>, listenMs: Long): List<RadioHeard> {
        val scanner = adapter().bluetoothLeScanner ?: throw RadioFailure(RadioFailure.OFF)
        val filters = ids.map { ScanFilter.Builder().setManufacturerData(it, ByteArray(0)).build() } +
            services.map { ScanFilter.Builder().setServiceUuid(ParcelUuid(it)).build() }
        if (filters.isEmpty()) throw RadioFailure(RadioFailure.REFUSED)
        val settings = ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build()
        val heard = LinkedHashMap<String, ScanResult>()
        fun hear(result: ScanResult) {
            synchronized(heard) {
                // Bounded: when full, the weakest makes room for a stronger
                // one, so a crowd heard first cannot keep a near device out.
                val address = result.device.address
                if (heard.size >= RadioRules.MAX_HEARD && address !in heard) {
                    val weakest = heard.values.minByOrNull { it.rssi } ?: return
                    if (weakest.rssi >= result.rssi) return
                    heard.remove(weakest.device.address)
                }
                heard[address] = result
            }
        }
        val callback = object : ScanCallback() {
            override fun onScanResult(callbackType: Int, result: ScanResult) = hear(result)

            override fun onBatchScanResults(results: MutableList<ScanResult>) = results.forEach(::hear)
        }
        val stop = CountDownLatch(1)
        synchronized(lock) {
            mustBeOpen(lending)
            scanStop = stop
        }
        scanner.startScan(filters, settings, callback)
        try {
            stop.await(RadioRules.listen(listenMs), TimeUnit.MILLISECONDS)
        } finally {
            scanner.stopScan(callback)
            synchronized(lock) { if (scanStop === stop) scanStop = null }
        }
        synchronized(lock) { mustBeOpen(lending) }
        val results = synchronized(heard) { heard.values.toList() }
        Log.d(TAG, "scan: ${results.size} heard")
        return results.mapNotNull { result ->
            val record = result.scanRecord ?: return@mapNotNull null
            val data = record.manufacturerSpecificData
            val pairs = (0 until (data?.size() ?: 0)).map { data!!.keyAt(it) to data.valueAt(it) }
            val uuids = record.serviceUuids?.map { it.uuid } ?: emptyList()
            if (!RadioRules.keep(ids, services, pairs.map { it.first }.toSet(), uuids.toSet())) {
                return@mapNotNull null
            }
            RadioHeard(result.device.address, pairs, uuids, result.rssi)
        }
            .sortedByDescending { it.rssi }
            .take(RadioRules.MAX_ADVERTS)
    }

    // Every callback acts only for the connection now, checked in the same
    // section as it acts: a late one of an earlier connection is ignored.
    private val callback = object : BluetoothGattCallback() {
        override fun onConnectionStateChange(gatt: BluetoothGatt, status: Int, newState: Int) {
            if (newState == BluetoothProfile.STATE_CONNECTED && status == BluetoothGatt.GATT_SUCCESS) {
                complete(gatt, true)
            } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                fail(gatt, RadioFailure.OUT_OF_REACH)
                // Gone: later operations find nothing connected.
                close { this@Radio.gatt === gatt }
            }
        }

        override fun onMtuChanged(gatt: BluetoothGatt, mtu: Int, status: Int) {
            synchronized(lock) {
                if (gatt !== this@Radio.gatt) return
                if (status == BluetoothGatt.GATT_SUCCESS) this@Radio.mtu = mtu
                pending?.complete(true)
            }
        }

        override fun onServicesDiscovered(gatt: BluetoothGatt, status: Int) {
            if (status == BluetoothGatt.GATT_SUCCESS) {
                complete(gatt, true)
            } else {
                fail(gatt, RadioFailure.OUT_OF_REACH)
            }
        }

        override fun onCharacteristicWrite(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            status: Int,
        ) {
            answered(gatt, status, true)
        }

        override fun onCharacteristicRead(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            value: ByteArray,
            status: Int,
        ) {
            answered(gatt, status, value)
        }

        @Deprecated("Android 12 and older")
        @Suppress("DEPRECATION")
        override fun onCharacteristicRead(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            status: Int,
        ) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                answered(gatt, status, characteristic.value ?: ByteArray(0))
            }
        }
    }

    private fun answered(gatt: BluetoothGatt, status: Int, value: Any) {
        when {
            status == BluetoothGatt.GATT_SUCCESS -> complete(gatt, value)
            RadioRules.wantsPairing(status) -> {
                // Never paired: let it go before anything asks to.
                Log.w(TAG, "a device wanted pairing: refused, let go")
                fail(gatt, RadioFailure.REFUSED)
                close { this.gatt === gatt }
            }
            else -> fail(gatt, RadioFailure.REFUSED)
        }
    }

    /** Answers the operation waiting, if `gatt` is still the connection. */
    private fun complete(gatt: BluetoothGatt, value: Any?) {
        synchronized(lock) { if (gatt === this.gatt) pending?.complete(value) }
    }

    private fun fail(gatt: BluetoothGatt, code: String) {
        synchronized(lock) {
            if (gatt === this.gatt) pending?.completeExceptionally(RadioFailure(code))
        }
    }

    /** Waits for `future`, at most [STEP_MS]; a late answer lets the device go. */
    private fun await(future: CompletableFuture<Any?>): Any? =
        try {
            future.get(STEP_MS, TimeUnit.MILLISECONDS)
        } catch (_: TimeoutException) {
            // Its answer may still come, and answer the next operation:
            // let the device go instead.
            close()
            throw RadioFailure(RadioFailure.TIMEOUT)
        } catch (error: ExecutionException) {
            throw (error.cause as? RadioFailure) ?: RadioFailure(RadioFailure.REFUSED)
        } catch (_: InterruptedException) {
            close()
            throw RadioFailure(RadioFailure.GONE)
        } finally {
            synchronized(lock) { if (pending === future) pending = null }
        }

    /** Starts `start` on the connection of `lending` and waits for its callback. */
    private fun step(lending: Long, start: (BluetoothGatt) -> Boolean): Any? {
        val future = CompletableFuture<Any?>()
        // Started under the lock: a lending that ended a moment ago never
        // gets this sent. Android's answer comes on another thread, later.
        synchronized(lock) {
            mustBeOpen(lending)
            val current = gatt ?: throw RadioFailure(RadioFailure.OUT_OF_REACH)
            pending = future
            if (!start(current)) {
                pending = null
                throw RadioFailure(RadioFailure.REFUSED)
            }
        }
        return await(future)
    }

    /**
     * Connects to `device` (a handle from [scan]) without pairing, and
     * lists its services. One at a time: another is let go first.
     */
    fun connect(lending: Long, device: String): Pair<List<RadioService>, Int> {
        close()
        val found = try {
            adapter().getRemoteDevice(device)
        } catch (_: IllegalArgumentException) {
            throw RadioFailure(RadioFailure.REFUSED)
        }
        // Bonded already (someone's own accessory): never this way.
        if (RadioRules.mustStop(found.bondState)) throw RadioFailure(RadioFailure.REFUSED)
        val connected = CompletableFuture<Any?>()
        synchronized(lock) {
            mustBeOpen(lending)
            watched.add(device)
            pending = connected
            remote = found
            gatt = found.connectGatt(context, false, callback, BluetoothDevice.TRANSPORT_LE)
        }
        val services = try {
            await(connected)
            unbonded()
            step(lending) { it.requestMtu(ASK_MTU) }
            step(lending) { it.discoverServices() }
            unbonded()
            synchronized(lock) { mustBeOpen(lending); gatt?.services.orEmpty() }
        } catch (error: Exception) {
            close()
            throw (error as? RadioFailure) ?: RadioFailure(RadioFailure.OUT_OF_REACH)
        }
        // A keyboard, a battery, a headset…: not a device being set up.
        if (services.any { RadioRules.profileBeyondGeneric(it.uuid) }) {
            close()
            throw RadioFailure(RadioFailure.REFUSED)
        }
        Log.d(TAG, "connected: ${services.size} services")
        val largest = synchronized(lock) { mtu } - 3
        return services.map { service ->
            RadioService(service.uuid, service.characteristics.map { it.uuid })
        } to largest.coerceIn(20, RadioRules.MAX_BYTES)
    }

    private fun characteristic(
        lending: Long,
        service: UUID,
        characteristic: UUID,
    ): BluetoothGattCharacteristic {
        unbonded()
        return synchronized(lock) {
            mustBeOpen(lending)
            gatt?.getService(service)?.getCharacteristic(characteristic)
        } ?: throw RadioFailure(RadioFailure.REFUSED)
    }

    /** A bond with the device connected, whatever started it: let go. */
    private fun unbonded() {
        val device = synchronized(lock) { remote } ?: throw RadioFailure(RadioFailure.OUT_OF_REACH)
        if (RadioRules.mustStop(device.bondState)) {
            Log.w(TAG, "a bond with the device: let go, never paired")
            close()
            throw RadioFailure(RadioFailure.REFUSED)
        }
    }

    fun write(lending: Long, service: UUID, characteristic: UUID, bytes: ByteArray) {
        if (!RadioRules.fits(bytes.size)) throw RadioFailure(RadioFailure.REFUSED)
        val target = characteristic(lending, service, characteristic)
        step(lending) { gatt ->
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                gatt.writeCharacteristic(
                    target,
                    bytes,
                    BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT,
                ) == BluetoothStatusCodes.SUCCESS
            } else {
                @Suppress("DEPRECATION")
                target.writeType = BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
                @Suppress("DEPRECATION")
                target.value = bytes
                @Suppress("DEPRECATION")
                gatt.writeCharacteristic(target)
            }
        }
        unbonded()
        Log.d(TAG, "write: ${bytes.size} bytes")
    }

    fun read(lending: Long, service: UUID, characteristic: UUID): ByteArray {
        val target = characteristic(lending, service, characteristic)
        val value = step(lending) { it.readCharacteristic(target) } as? ByteArray
            ?: throw RadioFailure(RadioFailure.REFUSED)
        unbonded()
        if (!RadioRules.fits(value.size)) throw RadioFailure(RadioFailure.REFUSED)
        Log.d(TAG, "read: ${value.size} bytes")
        return value
    }

    /** Lets the device of `lending` go; the lending stays open. */
    fun disconnect(lending: Long) {
        close { open == lending }
    }

    /**
     * Lets the device go, and answers what waits for it; with `only`,
     * only when it holds (checked under the lock, where it acts).
     */
    private fun close(only: (() -> Boolean)? = null) {
        val current = synchronized(lock) {
            if (only != null && !only()) return
            val current = gatt
            gatt = null
            remote = null
            mtu = FIRST_MTU
            pending?.completeExceptionally(RadioFailure(RadioFailure.GONE))
            pending = null
            current
        }
        current?.disconnect()
        current?.close()
    }

    /**
     * A bond with a device connected during the lending open ends it, even
     * when that device was already let go. Registered at the first lending,
     * for as long as the app runs. A bond that completes after the lending
     * ended (the person tapped "Pair" on Android's own prompt) cannot be
     * undone by an app: it is only noted, and the phone's Bluetooth
     * settings remove it.
     */
    private fun watchBonds() {
        synchronized(lock) { if (bondWatch != null) return }
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                @Suppress("DEPRECATION")
                val changed: BluetoothDevice? = intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE)
                val state = intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, RadioRules.BOND_NONE)
                val ours = synchronized(lock) { changed?.address in watched }
                if (ours && RadioRules.mustStop(state)) {
                    val ended = end(null)
                    if (state == RadioRules.BOND_BONDED) {
                        Log.w(TAG, "a device of the lending is now paired with the phone, not by the app")
                    } else {
                        Log.w(TAG, "a device of the lending started pairing: lending ended")
                    }
                    if (ended) onBond()
                }
            }
        }
        val filter = IntentFilter(BluetoothDevice.ACTION_BOND_STATE_CHANGED)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            // Exported: a not-exported receiver never hears Bluetooth's
            // broadcasts ("Broadcasts overview", Android's docs). Only the
            // system can send this one, and a forged one could only end a
            // lending.
            context.registerReceiver(receiver, filter, Context.RECEIVER_EXPORTED)
        } else {
            context.registerReceiver(receiver, filter)
        }
        synchronized(lock) { bondWatch = receiver }
    }
}
