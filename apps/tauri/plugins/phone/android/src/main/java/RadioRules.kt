// The phone's own rules for the Bluetooth it lends its home
// (`docs/architecture/new-devices.md`, "The borrowed radio"). The link
// (vesta-link's `radio::phone`, in Rust) enforces the same before anything
// reaches Radio.kt; these hold on the Android side whatever reaches it.
//
// Plain Kotlin on the JVM, nothing of Android: the reader's tests run this
// very file (reader-tests).

package org.usevesta.phone

import java.util.UUID

object RadioRules {
    /** The most one write, read or notification carries (a GATT value). */
    const val MAX_BYTES = 512

    /** The longest a scan listens, whatever is asked. */
    const val MAX_SCAN_MS = 30_000L

    /** Devices one scan keeps hearing; more are not kept (a flood). */
    const val MAX_HEARD = 256

    /** Advertisements one scan answers, the strongest first (the link's). */
    const val MAX_ADVERTS = 64

    /** `BluetoothDevice.BOND_NONE`. */
    const val BOND_NONE = 10

    /** `BluetoothDevice.BOND_BONDED`. */
    const val BOND_BONDED = 12

    /**
     * Standard profiles a device may offer besides its vendor's services:
     * Generic Access, Generic Attribute and Device Information.
     */
    val GENERIC = setOf(0x1800, 0x1801, 0x180A)

    /**
     * GATT statuses that mean the device wants pairing or encryption
     * (insufficient authentication 5, authorization 8, encryption 15, and
     * 137, `GATT_AUTH_FAIL`): the operation is refused, never answered by
     * pairing.
     */
    val PAIRING_STATUSES = setOf(5, 8, 15, 137)

    /** The Bluetooth Base UUID's low half, `8000-00805F9B34FB`. */
    private val BASE_LEAST = java.lang.Long.parseUnsignedLong("800000805F9B34FB", 16)

    /** The assigned number of a standard UUID; `null` for a vendor's own. */
    fun number(uuid: UUID): Int? =
        if ((uuid.mostSignificantBits and 0xFFFF_FFFFL) == 0x1000L &&
            uuid.leastSignificantBits == BASE_LEAST
        ) {
            (uuid.mostSignificantBits ushr 32).toInt()
        } else {
            null
        }

    /** A profile the SIG specifies beyond the generic ones (a keyboard's). */
    fun profileBeyondGeneric(uuid: UUID): Boolean =
        number(uuid)?.let { it in 0x1800..0x18FF && it !in GENERIC } ?: false

    /** Whether an operation failed because the device wanted pairing. */
    fun wantsPairing(status: Int): Boolean = status in PAIRING_STATUSES

    /** A bond starting with the connected device: the radio stops at once. */
    fun mustStop(bondState: Int): Boolean = bondState != BOND_NONE

    /** Whether the home may hear of an advertisement: a filter's id or service. */
    fun keep(ids: Set<Int>, services: Set<UUID>, heardIds: Set<Int>, heardServices: Set<UUID>): Boolean =
        heardIds.any { it in ids } || heardServices.any { it in services }

    /** Whether `bytes` fits one operation. */
    fun fits(bytes: Int): Boolean = bytes in 0..MAX_BYTES

    /** How long a scan listens: what was asked, within [MAX_SCAN_MS]. */
    fun listen(asked: Long): Long = asked.coerceIn(0L, MAX_SCAN_MS)
}
