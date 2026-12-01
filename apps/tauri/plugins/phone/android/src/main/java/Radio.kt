// The phone's Bluetooth Low Energy, lent to its home for one "Something
// new" flow (`docs/architecture/new-devices.md`, "The borrowed radio").
// Called from Rust only (`phone/radio.rs` in the app, through PhonePlugin's
// `radio*` commands), never from the page. The link in Rust narrows what
// the home asks to the phone's rules first; this side holds them too
// (RadioRules.kt):
// - one device at a time, connected without pairing: a device the phone is
//   bonded with is refused, so is an operation that needs pairing, and a
//   bond starting with the device stops the connection at once (checked
//   around every operation and by Android's broadcast; Android may show its
//   own prompt for a moment: not verified on a real phone);
// - at most 512 bytes an operation, scans of at most 30 s;
// - nothing it carries is logged (it may be the home's Wi-Fi password).
//
// Each operation blocks its caller (PhonePlugin runs them on a thread of
// their own) until GATT's callback answers or its time is up.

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
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicReference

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

@SuppressLint("MissingPermission") // asked first, by PhonePlugin.radioPermission
class Radio(private val context: Context) {
    companion object {
        private const val TAG = "VestaRadio"
        private const val STEP_MS = 10_000L
        /** The largest ATT MTU there is; the device's answer decides. */
        private const val ASK_MTU = 517
    }

    private val lock = Any()
    private var gatt: BluetoothGatt? = null
    private var remote: BluetoothDevice? = null
    private var mtu = 23
    private var pending: CompletableFuture<Any?>? = null
    private var bondWatch: BroadcastReceiver? = null

    /** Ends the scan listening now, if any ([cancelScan]). */
    private val scanStop = AtomicReference<CountDownLatch?>(null)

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

    /**
     * Listens for advertisements carrying one of `ids` (manufacturer ids)
     * or `services`, at most [RadioRules.MAX_SCAN_MS]. Android scans
     * actively, so scan responses come too.
     */
    fun scan(ids: Set<Int>, services: Set<UUID>, listenMs: Long): List<RadioHeard> {
        val scanner = adapter().bluetoothLeScanner ?: throw RadioFailure(RadioFailure.OFF)
        val filters = ids.map { ScanFilter.Builder().setManufacturerData(it, ByteArray(0)).build() } +
            services.map { ScanFilter.Builder().setServiceUuid(ParcelUuid(it)).build() }
        if (filters.isEmpty()) throw RadioFailure(RadioFailure.REFUSED)
        val settings = ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build()
        val heard = LinkedHashMap<String, ScanResult>()
        val callback = object : ScanCallback() {
            override fun onScanResult(callbackType: Int, result: ScanResult) {
                synchronized(heard) { heard[result.device.address] = result }
            }

            override fun onBatchScanResults(results: MutableList<ScanResult>) {
                synchronized(heard) { results.forEach { heard[it.device.address] = it } }
            }
        }
        val stop = CountDownLatch(1)
        scanStop.set(stop)
        scanner.startScan(filters, settings, callback)
        try {
            stop.await(RadioRules.listen(listenMs), TimeUnit.MILLISECONDS)
        } finally {
            scanner.stopScan(callback)
            scanStop.compareAndSet(stop, null)
        }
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
    }

    private val callback = object : BluetoothGattCallback() {
        override fun onConnectionStateChange(gatt: BluetoothGatt, status: Int, newState: Int) {
            if (newState == BluetoothProfile.STATE_CONNECTED && status == BluetoothGatt.GATT_SUCCESS) {
                complete(true)
            } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                fail(RadioFailure.OUT_OF_REACH)
                // Gone: later operations find nothing connected.
                close()
            }
        }

        override fun onMtuChanged(gatt: BluetoothGatt, mtu: Int, status: Int) {
            if (status == BluetoothGatt.GATT_SUCCESS) this@Radio.mtu = mtu
            complete(true)
        }

        override fun onServicesDiscovered(gatt: BluetoothGatt, status: Int) {
            if (status == BluetoothGatt.GATT_SUCCESS) complete(true) else fail(RadioFailure.OUT_OF_REACH)
        }

        override fun onCharacteristicWrite(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            status: Int,
        ) {
            answered(status, true)
        }

        override fun onCharacteristicRead(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            value: ByteArray,
            status: Int,
        ) {
            answered(status, value)
        }

        @Deprecated("Android 12 and older")
        @Suppress("DEPRECATION")
        override fun onCharacteristicRead(
            gatt: BluetoothGatt,
            characteristic: BluetoothGattCharacteristic,
            status: Int,
        ) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                answered(status, characteristic.value ?: ByteArray(0))
            }
        }
    }

    private fun answered(status: Int, value: Any) {
        when {
            status == BluetoothGatt.GATT_SUCCESS -> complete(value)
            RadioRules.wantsPairing(status) -> {
                // Never paired: let it go before anything asks to.
                Log.w(TAG, "a device wanted pairing: refused, let go")
                fail(RadioFailure.REFUSED)
                close()
            }
            else -> fail(RadioFailure.REFUSED)
        }
    }

    private fun complete(value: Any?) {
        synchronized(lock) { pending?.complete(value) }
    }

    private fun fail(code: String) {
        synchronized(lock) { pending?.completeExceptionally(RadioFailure(code)) }
    }

    /** Starts `start` and waits for its callback, at most [STEP_MS]. */
    private fun step(start: (BluetoothGatt?) -> Boolean): Any? {
        val future = CompletableFuture<Any?>()
        val current = synchronized(lock) {
            pending = future
            gatt
        }
        if (!start(current)) throw RadioFailure(RadioFailure.REFUSED)
        return try {
            future.get(STEP_MS, TimeUnit.MILLISECONDS)
        } catch (_: TimeoutException) {
            // Its answer may still come, and answer the next operation:
            // let the device go instead.
            close()
            throw RadioFailure(RadioFailure.TIMEOUT)
        } catch (error: java.util.concurrent.ExecutionException) {
            throw (error.cause as? RadioFailure) ?: RadioFailure(RadioFailure.REFUSED)
        } finally {
            synchronized(lock) { if (pending === future) pending = null }
        }
    }

    /**
     * Connects to `device` (a handle from [scan]) without pairing, and
     * lists its services. One at a time: another is let go first.
     */
    fun connect(device: String): Pair<List<RadioService>, Int> {
        close()
        val found = try {
            adapter().getRemoteDevice(device)
        } catch (_: IllegalArgumentException) {
            throw RadioFailure(RadioFailure.REFUSED)
        }
        // Bonded already (someone's own accessory): never this way.
        if (RadioRules.mustStop(found.bondState)) throw RadioFailure(RadioFailure.REFUSED)
        watchBonds(device)
        val connected = CompletableFuture<Any?>()
        synchronized(lock) {
            pending = connected
            remote = found
            gatt = found.connectGatt(context, false, callback, BluetoothDevice.TRANSPORT_LE)
        }
        try {
            connected.get(STEP_MS, TimeUnit.MILLISECONDS)
            unbonded()
            step { it?.requestMtu(ASK_MTU) == true }
            step { it?.discoverServices() == true }
            unbonded()
        } catch (error: Exception) {
            close()
            throw (error as? RadioFailure)
                ?: ((error.cause as? RadioFailure) ?: RadioFailure(RadioFailure.OUT_OF_REACH))
        }
        val services = synchronized(lock) { gatt?.services.orEmpty() }.map { service ->
            RadioService(service.uuid, service.characteristics.map { it.uuid })
        }
        Log.d(TAG, "connected: ${services.size} services")
        return services to (mtu - 3).coerceIn(20, RadioRules.MAX_BYTES)
    }

    private fun characteristic(service: UUID, characteristic: UUID): BluetoothGattCharacteristic {
        unbonded()
        return synchronized(lock) { gatt?.getService(service)?.getCharacteristic(characteristic) }
            ?: throw RadioFailure(RadioFailure.REFUSED)
    }

    /** A bond with the device connected, whatever started it: let go. */
    private fun unbonded() {
        val device = synchronized(lock) { remote } ?: throw RadioFailure(RadioFailure.GONE)
        if (RadioRules.mustStop(device.bondState)) {
            Log.w(TAG, "a bond with the device: let go, never paired")
            close()
            throw RadioFailure(RadioFailure.REFUSED)
        }
    }

    fun write(service: UUID, characteristic: UUID, bytes: ByteArray) {
        if (!RadioRules.fits(bytes.size)) throw RadioFailure(RadioFailure.REFUSED)
        val target = characteristic(service, characteristic)
        step { gatt ->
            gatt ?: return@step false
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

    fun read(service: UUID, characteristic: UUID): ByteArray {
        val target = characteristic(service, characteristic)
        val value = step { it?.readCharacteristic(target) == true } as? ByteArray
            ?: throw RadioFailure(RadioFailure.REFUSED)
        unbonded()
        if (!RadioRules.fits(value.size)) throw RadioFailure(RadioFailure.REFUSED)
        Log.d(TAG, "read: ${value.size} bytes")
        return value
    }

    /** Ends a scan at once (from any thread: the scan holds the radio's). */
    fun cancelScan() {
        scanStop.get()?.countDown()
    }

    /** Lets the device go. */
    fun close() {
        val (current, watch) = synchronized(lock) {
            val held = gatt to bondWatch
            gatt = null
            remote = null
            bondWatch = null
            pending?.completeExceptionally(RadioFailure(RadioFailure.GONE))
            pending = null
            held
        }
        current?.disconnect()
        current?.close()
        watch?.let {
            try {
                context.unregisterReceiver(it)
            } catch (_: IllegalArgumentException) {
            }
        }
    }

    /** A bond starting with the device connected stops the connection. */
    private fun watchBonds(device: String) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                @Suppress("DEPRECATION")
                val changed: BluetoothDevice? = intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE)
                val state = intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, RadioRules.BOND_NONE)
                if (changed?.address == device && RadioRules.mustStop(state)) {
                    Log.w(TAG, "a bond started with the device: let go, never paired")
                    fail(RadioFailure.REFUSED)
                    close()
                }
            }
        }
        val filter = IntentFilter(BluetoothDevice.ACTION_BOND_STATE_CHANGED)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            // Exported: a not-exported receiver never hears Bluetooth's
            // broadcasts ("Broadcasts overview", Android's docs). Only the
            // system can send this one, and a forged one could only make
            // the phone let go.
            context.registerReceiver(receiver, filter, Context.RECEIVER_EXPORTED)
        } else {
            context.registerReceiver(receiver, filter)
        }
        synchronized(lock) { bondWatch = receiver }
    }
}
