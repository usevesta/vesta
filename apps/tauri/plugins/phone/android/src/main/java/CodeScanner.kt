// The app's own scanner for the code on the wall panel: the back camera
// behind the page (AndroidX CameraX) and QrReader.kt on its frames. Nothing
// of Google's services: it reads on any Android phone, offline, at once.
//
// It looks like the system's scanner (Tauri's barcode-scanner plugin in its
// "windowed" mode): the camera fills the screen behind the WebView, which
// turns see-through while the page draws its frame and "Cancel" on top;
// afterwards the WebView gets its background back. The person cannot tell
// which of the two reads.
//
// One scan at a time, numbered by Rust (`ticket`), so that a "Cancel" that
// arrives before its scan has started still cancels it. The text read goes
// back to Rust only, in the answer to the scan, and is never logged.

package com.usevesta.phone

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.drawable.Drawable
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.util.Size
import android.view.ViewGroup
import android.webkit.WebView
import android.widget.FrameLayout
import androidx.camera.core.CameraSelector
import androidx.camera.core.CameraState
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LiveData
import androidx.lifecycle.LifecycleOwner
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

internal class CodeScanner(private val activity: Activity) {
    private companion object {
        const val TAG = "VestaPhone"

        /**
         * Frames to read: a module of a panel's code a metre away is still
         * about 2.5 pixels wide at this size (`reader-tests`).
         */
        val FRAME_SIZE = Size(1920, 1080)

        /** No frame this long after asking for the camera (while on screen): it did not start. */
        const val START_TIMEOUT_MS = 10_000L
    }

    /** A scan under way. Its fields are read by the frames' thread. */
    private class Scan(val ticket: Long, val invoke: Invoke) {
        @Volatile var over = false
        @Volatile var sawFrame = false
        val reader = QrReader()
        var frame = ByteArray(0)
    }

    private val main = Handler(Looper.getMainLooper())
    private val frames: ExecutorService = Executors.newSingleThreadExecutor()
    private val owner = activity as LifecycleOwner

    // Main thread only, from here on.
    private var webView: WebView? = null
    private var scan: Scan? = null
    private var cancelledUpTo = 0L
    private var provider: ProcessCameraProvider? = null
    private var cameraState: LiveData<CameraState>? = null
    private var preview: PreviewView? = null
    private var background: Drawable? = null
    private var watchdog: Runnable? = null

    fun attach(webView: WebView) {
        this.webView = webView
    }

    /** Answers `invoke` once: `{"result": "read", "text": …}`, or `cancelled`, `refused`, `failed`. */
    fun scan(ticket: Long, invoke: Invoke) = onMain {
        if (ticket <= cancelledUpTo) {
            invoke.resolve(answer("cancelled"))
            return@onMain
        }
        // A new scan ends the one before.
        finish("cancelled")
        val granted = ContextCompat.checkSelfPermission(activity, Manifest.permission.CAMERA) ==
            PackageManager.PERMISSION_GRANTED
        if (!granted) {
            invoke.resolve(answer("refused"))
            return@onMain
        }
        val view = webView
        if (view == null) {
            invoke.resolve(answer("failed"))
            return@onMain
        }
        val scan = Scan(ticket, invoke)
        this.scan = scan
        show(view)
        val future = ProcessCameraProvider.getInstance(activity)
        future.addListener({
            if (this.scan !== scan) return@addListener
            try {
                start(scan, future.get())
            } catch (error: Exception) {
                Log.w(TAG, "the camera did not start: ${error.javaClass.simpleName}")
                finish("failed")
            }
        }, ContextCompat.getMainExecutor(activity))
        watch(scan)
    }

    /** Cancels scan `ticket` (and any before it), even if it has not arrived yet. */
    fun cancel(ticket: Long) = onMain {
        if (ticket > cancelledUpTo) cancelledUpTo = ticket
        val current = scan ?: return@onMain
        if (current.ticket <= ticket) finish("cancelled")
    }

    private fun start(scan: Scan, provider: ProcessCameraProvider) {
        this.provider = provider
        val preview = Preview.Builder().build()
        preview.setSurfaceProvider(this.preview?.surfaceProvider)
        val analysis = ImageAnalysis.Builder()
            .setResolutionSelector(
                ResolutionSelector.Builder()
                    .setResolutionStrategy(
                        ResolutionStrategy(FRAME_SIZE, ResolutionStrategy.FALLBACK_RULE_CLOSEST_LOWER_THEN_HIGHER),
                    )
                    .build(),
            )
            // Read the newest frame; drop those that came while reading.
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .build()
        analysis.setAnalyzer(frames) { image -> analyze(scan, image) }
        provider.unbindAll()
        val camera = provider.bindToLifecycle(owner, CameraSelector.DEFAULT_BACK_CAMERA, preview, analysis)
        val state = camera.cameraInfo.cameraState
        cameraState = state
        state.observe(owner) { now ->
            val error = now.error ?: return@observe
            if (this.scan === scan && error.type == CameraState.ErrorType.CRITICAL) {
                Log.w(TAG, "the camera stopped: error ${error.code}")
                finish("failed")
            }
        }
    }

    /** On the frames' thread: one frame, read or not. */
    private fun analyze(scan: Scan, image: ImageProxy) {
        try {
            if (scan.over) return
            scan.sawFrame = true
            val plane = image.planes[0]
            val buffer = plane.buffer
            val size = buffer.remaining()
            if (scan.frame.size < size) scan.frame = ByteArray(size)
            buffer.get(scan.frame, 0, size)
            val text = scan.reader.read(scan.frame, image.width, image.height, plane.rowStride) ?: return
            scan.over = true
            main.post { if (this.scan === scan) finish("read", text) }
        } catch (error: Exception) {
            Log.w(TAG, "a frame could not be read: ${error.javaClass.simpleName}")
        } finally {
            image.close()
        }
    }

    /** Fails the scan when no frame came: the camera is in use elsewhere, or broken. */
    private fun watch(scan: Scan) {
        val check = object : Runnable {
            override fun run() {
                if (this@CodeScanner.scan !== scan || scan.sawFrame) return
                // Away from the screen, the camera waits for the person: so does this.
                if (!owner.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) {
                    main.postDelayed(this, START_TIMEOUT_MS)
                    return
                }
                Log.w(TAG, "the camera sent nothing")
                finish("failed")
            }
        }
        watchdog = check
        main.postDelayed(check, START_TIMEOUT_MS)
    }

    private fun finish(result: String, text: String? = null) {
        val scan = scan ?: return
        this.scan = null
        scan.over = true
        watchdog?.let(main::removeCallbacks)
        watchdog = null
        cameraState?.removeObservers(owner)
        cameraState = null
        provider?.unbindAll()
        hide()
        val answer = answer(result)
        if (text != null) answer.put("text", text)
        scan.invoke.resolve(answer)
    }

    /** The camera's picture behind the WebView, which turns see-through. */
    private fun show(view: WebView) {
        val parent = view.parent as? ViewGroup ?: return
        val preview = PreviewView(activity)
        preview.layoutParams = FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        )
        parent.addView(preview, 0)
        this.preview = preview
        background = view.background
        view.setBackgroundColor(Color.TRANSPARENT)
    }

    /** Back as before: as the system's scanner leaves it. */
    private fun hide() {
        val preview = preview ?: return
        this.preview = null
        (preview.parent as? ViewGroup)?.removeView(preview)
        val view = webView ?: return
        val saved = background
        background = null
        if (saved != null) view.background = saved else view.setBackgroundColor(Color.WHITE)
    }

    private fun answer(result: String) = JSObject().put("result", result)

    private fun onMain(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) block() else main.post(block)
    }
}
