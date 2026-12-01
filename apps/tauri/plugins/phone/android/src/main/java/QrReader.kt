// The app's own reader for the code on the wall panel ("Add a phone"):
// ZXing's QR decoder (open source, Apache-2.0, plain Java). No Google
// services behind it, nothing to download, works offline.
//
// Plain Kotlin on the JVM, nothing of Android: CI runs this very file on a
// computer against codes made hard to read the way a screen at arm's length
// is (`../reader-tests`). CodeScanner.kt feeds it the camera's frames.

package org.usevesta.phone

import com.google.zxing.BarcodeFormat
import com.google.zxing.Binarizer
import com.google.zxing.DecodeHintType
import com.google.zxing.LuminanceSource
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ResultPoint
import com.google.zxing.common.BitMatrix
import com.google.zxing.common.DetectorResult
import com.google.zxing.common.GlobalHistogramBinarizer
import com.google.zxing.common.GridSampler
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.common.PerspectiveTransform
import com.google.zxing.qrcode.decoder.Decoder
import com.google.zxing.qrcode.detector.Detector

/**
 * Reads one QR code in a picture's brightness: a camera frame's Y plane
 * (YUV_420_888), one byte per pixel. Not thread-safe: one per scan.
 */
class QrReader {
    private val decoder = Decoder()

    /** The picture turned a quarter, kept between frames of the same size. */
    private var turned = ByteArray(0)

    /**
     * The text of the code in [luma], `width` × `height` pixels whose rows
     * start [rowStride] bytes apart, or null when there is no code in it or
     * it cannot be read in this picture (the next frame may do).
     *
     * Two ways of telling dark from light: per neighbourhood first (copes
     * with glare and uneven light across the code), then one threshold for
     * the whole picture (copes better with a blurred, low-contrast code).
     * Then both again on the picture turned a quarter: ZXing estimates the
     * code's size from its corners, and a code seen at a steep angle that
     * one way rounds wrong often reads the other way.
     */
    fun read(luma: ByteArray, width: Int, height: Int, rowStride: Int = width): String? {
        require(width > 0 && height > 0 && rowStride >= width) { "not a picture" }
        require(luma.size >= rowStride * (height - 1) + width) { "too few bytes for the picture" }
        return readAsIs(PlanarYUVLuminanceSource(luma, rowStride, height, 0, 0, width, height, false))
            ?: readAsIs(turn(luma, width, height, rowStride))
    }

    private fun readAsIs(source: LuminanceSource): String? =
        read(HybridBinarizer(source)) ?: read(GlobalHistogramBinarizer(source))

    /** The picture turned a quarter clockwise: `height` × `width`. */
    private fun turn(luma: ByteArray, width: Int, height: Int, rowStride: Int): LuminanceSource {
        if (turned.size != width * height) turned = ByteArray(width * height)
        for (y in 0 until height) {
            val row = y * rowStride
            val column = height - 1 - y
            for (x in 0 until width) turned[x * height + column] = luma[row + x]
        }
        return PlanarYUVLuminanceSource(turned, height, width, 0, 0, height, width, false)
    }

    // ZXing says "no code here" (or "not readable in this picture") with
    // exceptions; either way, the next try or the next frame is another go.

    private fun read(binarizer: Binarizer): String? {
        val image = attempt { binarizer.blackMatrix } ?: return null
        val found = attempt { Detector(image).detect(HINTS) } ?: return null
        return attempt { decoder.decode(found.bits, HINTS).text } ?: SecondLook(image).read(found, decoder)
    }

    /**
     * When the code's corners were found but its modules did not read: on
     * a code of 45 modules or more seen at an angle, ZXing often takes a
     * patch of data that looks like the small square near the bottom-right
     * corner (the alignment pattern) for it, and samples every module from
     * the wrong place. This looks for the real one around where the corners
     * say it is, nearest first. A wrong guess never reads: each block of the
     * code carries its own checksum (Reed–Solomon).
     */
    private class SecondLook(image: BitMatrix) : Detector(image) {
        fun read(found: DetectorResult, decoder: Decoder): String? {
            val points = found.points
            if (points.size < 3) return null
            val (bottomLeft, topLeft, topRight) = points
            val dimension = found.bits.width
            val moduleSize = calculateModuleSize(topLeft, topRight, bottomLeft)
            if (moduleSize < 1f) return null
            // Where a parallelogram puts the alignment pattern (as ZXing guesses it).
            val between = dimension - 7f
            val towards = 1f - 3f / between
            val guessX = topLeft.x + towards * (topRight.x - topLeft.x + bottomLeft.x - topLeft.x)
            val guessY = topLeft.y + towards * (topRight.y - topLeft.y + bottomLeft.y - topLeft.y)
            // One module across and down the code, in pixels.
            val acrossX = (topRight.x - topLeft.x) / between
            val acrossY = (topRight.y - topLeft.y) / between
            val downX = (bottomLeft.x - topLeft.x) / between
            val downY = (bottomLeft.y - topLeft.y) / between
            for ((across, down) in OFFSETS) {
                val x = guessX + across * acrossX + down * downX
                val y = guessY + across * acrossY + down * downY
                // ZXing's own search, in a small window around this guess.
                val alignment = attempt { findAlignmentInRegion(moduleSize, x.toInt(), y.toInt(), 2f) } ?: continue
                val bits = sample(topLeft, topRight, bottomLeft, alignment, dimension) ?: continue
                attempt { decoder.decode(bits, HINTS).text }?.let { return it }
            }
            return null
        }

        /** As ZXing's detector samples the modules, with this alignment pattern. */
        private fun sample(
            topLeft: ResultPoint,
            topRight: ResultPoint,
            bottomLeft: ResultPoint,
            alignment: ResultPoint,
            dimension: Int,
        ): BitMatrix? {
            val far = dimension - 3.5f
            val transform = PerspectiveTransform.quadrilateralToQuadrilateral(
                3.5f, 3.5f, far, 3.5f, far - 3f, far - 3f, 3.5f, far,
                topLeft.x, topLeft.y, topRight.x, topRight.y, alignment.x, alignment.y, bottomLeft.x, bottomLeft.y,
            )
            return attempt { GridSampler.getInstance().sampleGrid(image, dimension, dimension, transform) }
        }
    }

    private companion object {
        val HINTS: Map<DecodeHintType, Any> = mapOf(
            // Looks at every row, not every few: finds the small code of a
            // panel seen from a metre away.
            DecodeHintType.TRY_HARDER to true,
            DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
        )

        /** Where else to look for the alignment pattern, in modules from the guess: nearest first, up to four away. */
        val OFFSETS: List<Pair<Int, Int>> = (-4..4).flatMap { across -> (-4..4).map { down -> across to down } }
            .sortedBy { (across, down) -> across * across + down * down }

        inline fun <T> attempt(block: () -> T): T? =
            try {
                block()
            } catch (_: Exception) {
                null
            }
    }
}
