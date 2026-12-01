// The app's own code reader against the code the wall panel shows, made
// hard to read the way a screen at arm's length is. Each test walks from
// easy to hard, says where reading stops (`pairing.md` quotes it), and
// fails if that comes sooner than the limit below it.
//
// The links are made up: the shape and length of a real one (a home's key,
// a secret, one or two addresses), random bytes from a fixed seed and
// documentation addresses (192.0.2.0/24, 2001:db8::/32). Never a real home.

package com.usevesta.phone

import java.nio.ByteBuffer
import java.util.Base64
import java.util.Locale
import java.util.Random
import org.junit.AfterClass
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QrReaderTest {
    companion object {
        /** One address, as most homes: 56 bytes after the `#`. */
        val HOME = PanelCode(madeUpLink(seed = 7, v6 = false))

        /** An IPv4 and an IPv6 address: 75 bytes, one size larger. */
        val BUSY = PanelCode(madeUpLink(seed = 8, v6 = true))

        /** A 10-inch tablet draws the code about 85 mm wide: 49 modules with the margin. */
        private const val MODULE_MM_10_INCH = 1.7

        /** The scanner gets about ten frames a second (`CodeScanner.kt`). */
        private const val FRAMES_PER_THIRD_OF_A_SECOND = 3

        /** The scanner asks the camera for 1920×1080 frames: 1.5 times the pixels across of these. */
        private const val PHONE_FRAME_SCALE = 1920.0 / Camera.WIDTH

        private val found = mutableListOf<String>()

        /** `https://pair.usevesta.org/p#` and a payload shaped like `vesta-link`'s (`payload.rs`). */
        fun madeUpLink(seed: Long, v6: Boolean): String {
            val random = Random(seed)
            val payload = ByteBuffer.allocate(if (v6) 75 else 56)
            payload.put(1) // payload version
            payload.put(ByteArray(32).also(random::nextBytes)) // the home's key
            payload.put(ByteArray(16).also(random::nextBytes)) // the secret
            payload.put(4).put(byteArrayOf(192.toByte(), 0, 2, 10)).putShort(4433) // 192.0.2.10:4433
            if (v6) {
                payload.put(6).put(byteArrayOf(0x20, 0x01, 0x0d, 0xb8.toByte())).put(ByteArray(11)).put(0x10)
                payload.putShort(4433) // [2001:db8::10]:4433
            }
            return "https://pair.usevesta.org/p#" + Base64.getUrlEncoder().withoutPadding().encodeToString(payload.array())
        }

        /** How far from a 10-inch panel a module is [px] wide in the phone's 1920-pixel frames. */
        fun metresAway(px: Double): Double = Camera.FOCAL * PHONE_FRAME_SCALE * MODULE_MM_10_INCH / 1000 / px

        @JvmStatic
        @AfterClass
        fun sayTheLimits() {
            println("\nWhere the app's own reader stops (made-up camera, ${Camera.WIDTH}×${Camera.HEIGHT} frames):")
            found.sorted().forEach { println("  $it") }
        }
    }

    private fun reads(code: PanelCode, shot: Shot): Boolean {
        val frame = Camera.photograph(code, shot)
        return when (val text = QrReader().read(frame.luma, frame.width, frame.height)) {
            null -> false
            code.text -> true
            // Misreading would join the wrong home or fail oddly: never.
            else -> throw AssertionError("read something else: ${text.length} characters")
        }
    }

    /**
     * The hardest of [steps] (easy to hard) that reads, with every easier
     * step reading too; null when even the first does not.
     */
    private fun hardest(steps: List<Double>, shot: (Double) -> Shot, code: PanelCode = HOME): Double? {
        var last: Double? = null
        for (step in steps) {
            if (!reads(code, shot(step))) break
            last = step
        }
        return last
    }

    private fun range(from: Double, to: Double, by: Double): List<Double> {
        val count = ((to - from) / by).toInt()
        return (0..count).map { from + it * by }
    }

    private fun record(line: String) {
        synchronized(found) { found += line }
    }

    @Test
    fun the_codes_are_the_sizes_the_panel_draws() {
        // `qr.rs`: level M, the smallest version; 41 to 45 modules for a link with one address.
        assertEquals(103, HOME.text.length)
        assertEquals(41, HOME.size)
        assertEquals(128, BUSY.text.length)
        assertEquals(49, BUSY.size)
    }

    @Test
    fun a_sharp_code_square_on_reads_and_nothing_else_does() {
        assertTrue(reads(HOME, Shot()))
        assertTrue(reads(BUSY, Shot()))
        val blank = Frame(Camera.WIDTH, Camera.HEIGHT, ByteArray(Camera.WIDTH * Camera.HEIGHT) { 0x70 })
        assertNull(QrReader().read(blank.luma, blank.width, blank.height))
    }

    @Test
    fun rows_with_padding_read_like_any_other() {
        // Camera frames often have rows longer than the picture.
        val frame = Camera.photograph(HOME, Shot())
        val stride = frame.width + 64
        val padded = ByteArray(stride * frame.height)
        for (y in 0 until frame.height) System.arraycopy(frame.luma, y * frame.width, padded, y * stride, frame.width)
        assertEquals(HOME.text, QrReader().read(padded, frame.width, frame.height, stride))
    }

    @Test
    fun any_way_round() {
        for (degrees in 0 until 360 step 15) {
            assertTrue("turned $degrees°", reads(HOME, Shot(pxPerModule = 3.0, rollDegrees = degrees.toDouble())))
        }
        record("turned in the hand: any angle (every 15°, 3 px per module)")
    }

    @Test
    fun from_how_far() {
        val steps = range(4.0, 1.0, -0.25)
        val home = hardest(steps, { Shot(pxPerModule = it) })
        val busy = hardest(steps, { Shot(pxPerModule = it) }, BUSY)
        record("small: down to ${home} px per module (${"%.1f".format(Locale.ROOT, metresAway(home ?: 4.0))} m from a 10-inch panel); one address more: ${busy} px")
        assertTrue("smallest $home", home != null && home <= 3.0)
        assertTrue("smallest $busy", busy != null && busy <= 3.0)
    }

    @Test
    fun from_the_side() {
        // Six pixels per module: about 40 cm away. Nearer, the perspective is stronger.
        val steps = range(0.0, 80.0, 5.0)
        for (code in listOf(HOME, BUSY)) {
            val side = hardest(steps, { Shot(pxPerModule = 6.0, yawDegrees = it) }, code)
            val below = hardest(steps, { Shot(pxPerModule = 6.0, pitchDegrees = it) }, code)
            // From the side and half as much from below, the phone turned: the angle is in both directions at once.
            val both = hardest(steps, { Shot(pxPerModule = 6.0, yawDegrees = it, pitchDegrees = it / 2, rollDegrees = 20.0) }, code)
            record("seen at an angle (${code.size} modules, 6 px per module): from the side up to $side°, from below up to $below°, both at once up to $both° and ${(both ?: 0.0) / 2}°")
            val floor = if (code === HOME) 40 else 30
            assertTrue("${code.size}: side $side", side != null && side >= floor)
            assertTrue("${code.size}: below $below", below != null && below >= floor)
            assertTrue("${code.size}: both $both", both != null && both >= floor - 10)
        }
    }

    @Test
    fun out_of_focus() {
        val steps = range(0.0, 4.0, 0.25)
        val blur = hardest(steps, { Shot(pxPerModule = 4.0, blur = it) })
        record("out of focus: up to a blur of $blur px (${"%.2f".format(Locale.ROOT, (blur ?: 0.0) / 4.0)} module), 4 px per module")
        assertTrue("blur $blur", blur != null && blur >= 1.0)
    }

    @Test
    fun glare() {
        // A reflection half as bright as the card, then one that whites the code out.
        val steps = range(0.5, 12.0, 0.5)
        val soft = hardest(steps, { Shot(pxPerModule = 4.0, glare = Glare(strength = 0.5, widthModules = it)) })
        val white = hardest(steps, { Shot(pxPerModule = 4.0, glare = Glare(strength = 3.0, widthModules = it)) })
        val softly = if (soft == steps.last()) "any width tried (up to ${steps.last() * 2} modules)" else "a band ${soft?.times(2)} modules wide"
        record("glare through the middle of the code: half as bright as the card, $softly; whiting the modules out, a band ${white?.times(2)} modules wide (level M corrects no more)")
        assertTrue("soft glare $soft", soft != null && soft >= 3.0)
        assertTrue("white glare $white", white != null && white >= 0.5)
    }

    @Test
    fun moire() {
        val steps = range(0.0, 0.95, 0.05)
        val bands = hardest(steps, { Shot(pxPerModule = 4.0, moire = Moire(amplitude = it)) })
        val fine = hardest(steps, { Shot(pxPerModule = 4.0, moire = Moire(amplitude = it, periodModules = 1.3, angleDegrees = 35.0)) })
        record("moiré: bands up to ${percent(bands)} darker every 3 modules, ${percent(fine)} every 1.3 modules")
        assertTrue("moiré $bands", bands != null && bands >= 0.5)
    }

    @Test
    fun a_dim_screen() {
        // The whole screen dims (card and page alike) while its black stays
        // (the room reflected in the glass): less and less contrast.
        val steps = range(0.85, 0.06, -0.01)
        val dim = hardest(steps, { Shot(pxPerModule = 4.0, light = Light(white = it, black = 0.05, page = it), noise = 3.0) })
        record("a dim screen: down to a white ${"%.1f".format(Locale.ROOT, (dim ?: 1.0) / 0.05)} times as bright as its black (noise 3 steps)")
        assertTrue("dim $dim", dim != null && dim <= 0.15)
    }

    @Test
    fun dark_theme_in_a_dark_room() {
        // The white card on a dark page: the camera exposes for the dark room, the card burns out and bleeds into the modules.
        val steps = range(1.0, 6.0, 0.25)
        val glow = hardest(steps, { Shot(pxPerModule = 4.0, light = Light(page = 0.03, exposure = it, bloom = 0.15)) })
        record("dark theme, dark room: up to ${glow}× overexposed with light bleeding into the modules")
        assertTrue("overexposed $glow", glow != null && glow >= 2.0)
    }

    @Test
    fun everything_at_once_at_arms_length() {
        // About 40 cm away, a little from the side and below, the phone
        // turned, slightly out of focus, a soft reflection, moiré, noise;
        // and a hand that is never quite still: each of the frames the
        // scanner gets moves a little, and the moiré slides with it.
        val shot = Shot(
            pxPerModule = 6.0, rollDegrees = 12.0, yawDegrees = 12.0, pitchDegrees = 6.0, blur = 1.0,
            glare = Glare(strength = 0.4, widthModules = 3.0), moire = Moire(amplitude = 0.3), noise = 3.0,
        )
        val frames = (0 until FRAMES_PER_THIRD_OF_A_SECOND).map { frame ->
            shot.copy(
                rollDegrees = shot.rollDegrees + (frame % 3 - 1) * 1.5,
                moire = shot.moire?.copy(phase = frame * 0.23),
                seed = frame.toLong(),
            )
        }
        for (code in listOf(HOME, BUSY)) {
            val first = frames.indexOfFirst { reads(code, it) }
            record("at arm's length with everything at once (${code.size} modules): read in frame ${first + 1} of ${frames.size}")
            assertTrue("${code.size} modules: no frame read", first >= 0)
        }
        timePerFrame(Camera.photograph(HOME, shot))
    }

    private fun timePerFrame(frame: Frame) {
        val reader = QrReader()
        val runs = 10
        val started = System.nanoTime()
        repeat(runs) { reader.read(frame.luma, frame.width, frame.height) }
        val blank = ByteArray(frame.luma.size) { 0x70 }
        val startedBlank = System.nanoTime()
        repeat(runs) { reader.read(blank, frame.width, frame.height) }
        val ended = System.nanoTime()
        record("time per ${Camera.WIDTH}×${Camera.HEIGHT} frame on this computer: ${(startedBlank - started) / runs / 1_000_000} ms with a code, ${(ended - startedBlank) / runs / 1_000_000} ms without")
    }

    private fun percent(value: Double?): String = value?.let { "${(it * 100).toInt()} %" } ?: "none"
}
