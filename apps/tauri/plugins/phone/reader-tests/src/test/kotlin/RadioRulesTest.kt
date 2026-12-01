// The phone's own rules for the Bluetooth it lends its home (RadioRules.kt),
// on the JVM: what a home could ask of it, and what it never does.

package org.usevesta.phone

import java.util.UUID
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RadioRulesTest {
    private fun assigned(number: Int): UUID =
        UUID.fromString(String.format("%08x-0000-1000-8000-00805f9b34fb", number))

    /** Shelly's RPC service: a vendor's own. */
    private val vendor = UUID.fromString("5f6d4f53-5f52-5043-5f53-56435f49445f")

    @Test
    fun standardUuidsAreToldFromVendorOnes() {
        assertEquals(0x1812, RadioRules.number(assigned(0x1812)))
        assertNull(RadioRules.number(vendor))
        assertTrue("a keyboard", RadioRules.profileBeyondGeneric(assigned(0x1812)))
        assertTrue("a battery", RadioRules.profileBeyondGeneric(assigned(0x180F)))
        for (generic in listOf(0x1800, 0x1801, 0x180A)) {
            assertFalse(RadioRules.profileBeyondGeneric(assigned(generic)))
        }
        assertFalse("Matter's", RadioRules.profileBeyondGeneric(assigned(0xFFF6)))
        assertFalse(RadioRules.profileBeyondGeneric(vendor))
    }

    @Test
    fun pairingIsNeverTheAnswer() {
        // Insufficient authentication, authorization, encryption; GATT_AUTH_FAIL.
        for (status in listOf(5, 8, 15, 137)) {
            assertTrue(RadioRules.wantsPairing(status))
        }
        assertFalse(RadioRules.wantsPairing(0))
        assertFalse(RadioRules.wantsPairing(133))
        // BOND_BONDING (11) or BOND_BONDED (12) with the device: stop.
        assertTrue(RadioRules.mustStop(11))
        assertTrue(RadioRules.mustStop(12))
        assertFalse(RadioRules.mustStop(RadioRules.BOND_NONE))
    }

    @Test
    fun onlyWhatTheFilterNamesIsTold() {
        val ids = setOf(0x0BA9)
        val services = setOf(vendor)
        assertTrue(RadioRules.keep(ids, services, setOf(0x0BA9), emptySet()))
        assertTrue(RadioRules.keep(ids, services, emptySet(), setOf(vendor)))
        assertFalse("someone else's", RadioRules.keep(ids, services, setOf(0x004C), setOf(assigned(0x180D))))
    }

    @Test
    fun sizesAndTimesAreBounded() {
        assertTrue(RadioRules.fits(512))
        assertFalse(RadioRules.fits(513))
        assertEquals(30_000L, RadioRules.listen(3_600_000L))
        assertEquals(0L, RadioRules.listen(-5L))
        assertEquals(5_000L, RadioRules.listen(5_000L))
    }
}
