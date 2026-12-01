// A phone camera looking at the wall panel's code, made up in software: the
// code as the panel draws it, seen through a pinhole camera from a distance
// and an angle, then what a real camera and a real screen add (blur, glare,
// moiré, a dim screen, a dark room, sensor noise). Deterministic: the same
// shot always gives the same frame, on any computer (StrictMath).

package org.usevesta.phone

import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import com.google.zxing.qrcode.encoder.Encoder
import java.util.Random
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.roundToInt

/**
 * The code the panel shows for [text]: level M, the smallest version that
 * holds it (as `crates/vesta-hub/src/qr.rs` makes it), drawn black on a
 * white card with a 4-module margin (`web/src/phones/QrCode.tsx`) in light
 * and dark themes alike.
 */
class PanelCode(val text: String) {
    val size: Int
    private val dark: BooleanArray

    init {
        val code = Encoder.encode(text, ErrorCorrectionLevel.M, mapOf(EncodeHintType.CHARACTER_SET to "ISO-8859-1"))
        val matrix = code.matrix
        size = matrix.width
        dark = BooleanArray(size * size) { matrix.get(it % size, it / size).toInt() == 1 }
    }

    /** Module (x, y) of the code, `false` in the margin and beyond. */
    fun isDark(x: Int, y: Int): Boolean = x in 0 until size && y in 0 until size && dark[y * size + x]

    companion object {
        const val MARGIN = 4
    }
}

/** A bright band across the screen: a window or a lamp reflected in it. */
data class Glare(
    /** Added light, in units of the card's white (1 is as bright again). */
    val strength: Double,
    /** Half-width of the band, in modules. */
    val widthModules: Double,
    val angleDegrees: Double = 70.0,
)

/** Bands where the screen's pixel grid and the camera's beat. */
data class Moire(
    /** How much darker the darkest band is, 0 to 1. */
    val amplitude: Double,
    /** Distance between bands, in modules. */
    val periodModules: Double = 3.0,
    val angleDegrees: Double = 20.0,
    /** Where the bands are, in periods: they slide as the phone moves. */
    val phase: Double = 0.0,
)

/** The light of the screen and the room, linear (1 is the card's white at a normal exposure). */
data class Light(
    /** The card's white. */
    val white: Double = 0.85,
    /** A dark module: backlight leaking through, the room reflected. */
    val black: Double = 0.05,
    /** The panel's page around the card: light theme by default. */
    val page: Double = 0.9,
    /** How much the camera brightens what it sees (auto-exposure). */
    val exposure: Double = 1.0,
    /** Light spilling from bright parts into dark ones (an overexposed screen), 0 to 1. */
    val bloom: Double = 0.0,
)

data class Shot(
    /** Size of a module at the code's centre, seen square-on, in camera pixels. */
    val pxPerModule: Double = 4.0,
    /** The phone turned in the hand. */
    val rollDegrees: Double = 0.0,
    /** Seen from the side: the panel turned about its vertical axis. */
    val yawDegrees: Double = 0.0,
    /** Seen from below or above. */
    val pitchDegrees: Double = 0.0,
    /** Out of focus or a shaking hand: Gaussian, sigma in camera pixels. */
    val blur: Double = 0.0,
    val glare: Glare? = null,
    val moire: Moire? = null,
    val light: Light = Light(),
    /** Sensor noise, sigma in 0–255 steps. */
    val noise: Double = 2.0,
    val seed: Long = 1,
)

/** A camera frame: brightness, one byte per pixel, as the Y plane of a phone's frames. */
class Frame(val width: Int, val height: Int, val luma: ByteArray)

object Camera {
    const val WIDTH = 1280
    const val HEIGHT = 720

    /** Focal length in pixels: about 68° across the frame, a phone's main camera. */
    const val FOCAL = 950.0

    /** Samples per pixel along each side: the sensor's pixels average what falls on them. */
    private const val SUPERSAMPLE = 3

    fun photograph(code: PanelCode, shot: Shot): Frame {
        val irradiance = project(code, shot)
        if (shot.blur > 0) gaussian(irradiance, shot.blur)
        val light = shot.light
        if (light.bloom > 0) {
            val spill = irradiance.copyOf()
            gaussian(spill, 6.0 * shot.pxPerModule)
            for (i in irradiance.indices) irradiance[i] += light.bloom * spill[i]
        }
        val random = Random(shot.seed)
        val luma = ByteArray(WIDTH * HEIGHT)
        for (i in irradiance.indices) {
            val linear = (irradiance[i] * light.exposure).coerceIn(0.0, 1.0)
            // The camera's tone curve, then noise, then 8 bits.
            val value = 255.0 * StrictMath.pow(linear, 1 / 2.2) + random.nextGaussian() * shot.noise
            luma[i] = value.roundToInt().coerceIn(0, 255).toByte()
        }
        return Frame(WIDTH, HEIGHT, luma)
    }

    /**
     * What reaches each pixel, linear: a pinhole camera at the origin
     * looking along +z, the panel's plane through a point straight ahead,
     * turned by yaw and pitch, the code turned by roll within it. Lengths
     * on the panel are in modules.
     */
    private fun project(code: PanelCode, shot: Shot): DoubleArray {
        val distance = FOCAL / shot.pxPerModule
        val yaw = StrictMath.toRadians(shot.yawDegrees)
        val pitch = StrictMath.toRadians(shot.pitchDegrees)
        // Panel axes: x across, y down, n towards the camera's back.
        val ex = doubleArrayOf(StrictMath.cos(yaw), 0.0, -StrictMath.sin(yaw))
        val ey = doubleArrayOf(StrictMath.sin(yaw) * StrictMath.sin(pitch), StrictMath.cos(pitch), StrictMath.cos(yaw) * StrictMath.sin(pitch))
        val n = doubleArrayOf(StrictMath.sin(yaw) * StrictMath.cos(pitch), -StrictMath.sin(pitch), StrictMath.cos(yaw) * StrictMath.cos(pitch))
        val roll = StrictMath.toRadians(shot.rollDegrees)
        val (cosRoll, sinRoll) = StrictMath.cos(roll) to StrictMath.sin(roll)
        val half = code.size / 2.0
        val card = half + PanelCode.MARGIN
        val glare = shot.glare
        val glareNormal = glare?.let { StrictMath.toRadians(it.angleDegrees) }?.let { StrictMath.cos(it) to StrictMath.sin(it) }
        val moire = shot.moire
        val moireAxis = moire?.let { StrictMath.toRadians(it.angleDegrees) }?.let { StrictMath.cos(it) to StrictMath.sin(it) }
        val light = shot.light

        val out = DoubleArray(WIDTH * HEIGHT)
        val step = 1.0 / SUPERSAMPLE
        val planeDepth = distance * n[2]
        for (py in 0 until HEIGHT) {
            for (px in 0 until WIDTH) {
                var sum = 0.0
                for (sy in 0 until SUPERSAMPLE) {
                    for (sx in 0 until SUPERSAMPLE) {
                        val dx = (px + (sx + 0.5) * step - WIDTH / 2.0) / FOCAL
                        val dy = (py + (sy + 0.5) * step - HEIGHT / 2.0) / FOCAL
                        val facing = dx * n[0] + dy * n[1] + n[2]
                        if (facing <= 1e-9) continue
                        val t = planeDepth / facing
                        // The hit point, relative to the panel's centre.
                        val hx = t * dx
                        val hy = t * dy
                        val hz = t - distance
                        val u0 = hx * ex[0] + hy * ex[1] + hz * ex[2]
                        val v0 = hx * ey[0] + hy * ey[1] + hz * ey[2]
                        val u = u0 * cosRoll + v0 * sinRoll
                        val v = -u0 * sinRoll + v0 * cosRoll
                        var emitted = when {
                            abs(u) > card || abs(v) > card -> light.page
                            code.isDark((u + half).toFloor(), (v + half).toFloor()) -> light.black
                            else -> light.white
                        }
                        if (glare != null && glareNormal != null) {
                            val across = u * glareNormal.first + v * glareNormal.second
                            emitted += glare.strength * light.white * StrictMath.exp(-square(across / glare.widthModules))
                        }
                        sum += emitted
                    }
                }
                var value = sum / (SUPERSAMPLE * SUPERSAMPLE)
                if (moire != null && moireAxis != null) {
                    val along = (px * moireAxis.first + py * moireAxis.second) / (moire.periodModules * shot.pxPerModule) + moire.phase
                    value *= 1 - moire.amplitude * (0.5 + 0.5 * StrictMath.cos(2 * PI * along))
                }
                out[py * WIDTH + px] = value
            }
        }
        return out
    }

    private fun Double.toFloor(): Int = kotlin.math.floor(this).toInt()

    private fun square(value: Double): Double = value * value

    /** Separable Gaussian blur in place, edges clamped. */
    private fun gaussian(image: DoubleArray, sigma: Double) {
        val radius = ceil(3 * sigma).toInt().coerceAtLeast(1)
        val kernel = DoubleArray(2 * radius + 1) { StrictMath.exp(-square((it - radius).toDouble()) / (2 * sigma * sigma)) }
        val total = kernel.sum()
        for (i in kernel.indices) kernel[i] /= total
        val line = DoubleArray(maxOf(WIDTH, HEIGHT))
        for (y in 0 until HEIGHT) {
            for (x in 0 until WIDTH) {
                var acc = 0.0
                for (k in kernel.indices) acc += kernel[k] * image[y * WIDTH + (x + k - radius).coerceIn(0, WIDTH - 1)]
                line[x] = acc
            }
            System.arraycopy(line, 0, image, y * WIDTH, WIDTH)
        }
        for (x in 0 until WIDTH) {
            for (y in 0 until HEIGHT) {
                var acc = 0.0
                for (k in kernel.indices) acc += kernel[k] * image[(y + k - radius).coerceIn(0, HEIGHT - 1) * WIDTH + x]
                line[y] = acc
            }
            for (y in 0 until HEIGHT) image[y * WIDTH + x] = line[y]
        }
    }
}
