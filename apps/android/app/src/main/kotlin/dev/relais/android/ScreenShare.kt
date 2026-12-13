package dev.relais.android

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.WindowManager
import org.json.JSONObject
import java.io.ByteArrayOutputStream

/**
 * Partage de l'écran avec un ordinateur (contrôle à distance).
 *
 * 1. Un ordinateur demande l'écran : l'utilisateur accepte sur le téléphone
 *    (notification, ou directement si l'interface est ouverte), puis Android
 *    demande son propre accord de capture.
 * 2. Les images de l'écran sont compressées en JPEG et envoyées au cœur Rust.
 * 3. Les gestes reçus sont rejoués par [RemoteControlService].
 */
object ScreenShare {
    private const val TAG = "Relais"
    private const val REQUEST_TIMEOUT_MS = 60_000L

    class Request(val sessionId: String, val from: String, val maxWidth: Int, val fps: Int)

    private val main = Handler(Looper.getMainLooper())

    /** Demande en attente de l'accord de l'utilisateur. */
    @Volatile
    var pending: Request? = null
        private set

    // Ne retient que le contexte de l'application : pas de fuite d'activité.
    @SuppressLint("StaticFieldLeak")
    @Volatile
    private var capture: Capture? = null

    /** Nom de l'appareil qui regarde l'écran (null : aucun partage). */
    val viewer: String? get() = capture?.request?.from

    private var hintShown = false

    fun onRequest(context: Context, json: String) {
        val data = JSONObject(json)
        val request = Request(
            data.getString("sessionId"),
            data.optString("from").ifEmpty { context.getString(R.string.screen_unknown_device) },
            data.optInt("maxWidth", 720),
            data.optInt("fps", 15),
        )
        if (capture != null || pending != null) {
            RelaisNative.rejectScreen(request.sessionId, context.getString(R.string.screen_busy))
            return
        }
        pending = request
        val consent = ScreenCaptureActivity.intent(context, request.sessionId)
        if (MainActivity.resumed) {
            // Interface au premier plan : la demande s'affiche tout de suite.
            runCatching { context.startActivity(consent) }
                .onFailure { Notifications.screenRequest(context, request) }
        } else {
            Notifications.screenRequest(context, request)
        }
        main.postDelayed({
            if (pending?.sessionId == request.sessionId) {
                deny(context, request.sessionId, context.getString(R.string.screen_timeout))
            }
        }, REQUEST_TIMEOUT_MS)
    }

    /** Refus (bouton, délai dépassé, accord Android refusé). */
    fun deny(context: Context, sessionId: String, reason: String) {
        if (pending?.sessionId == sessionId) pending = null
        Notifications.cancelScreenRequest(context)
        RelaisNative.rejectScreen(sessionId, reason)
    }

    /** Accord Android obtenu : démarre la capture. */
    fun onConsent(context: Context, sessionId: String, resultCode: Int, data: Intent) {
        val request = pending?.takeIf { it.sessionId == sessionId } ?: return
        pending = null
        Notifications.cancelScreenRequest(context)
        val service = RelaisService.instance
        // Android exige un service au premier plan de type « projection » avant la capture.
        if (service == null || !service.setProjecting(true)) {
            RelaisNative.rejectScreen(sessionId, context.getString(R.string.screen_failed))
            return
        }
        val projection = runCatching {
            context.getSystemService(MediaProjectionManager::class.java).getMediaProjection(resultCode, data)
        }.getOrNull()
        if (projection == null) {
            service.setProjecting(false)
            RelaisNative.rejectScreen(sessionId, context.getString(R.string.screen_failed))
            return
        }
        hintShown = false
        capture = Capture(context.applicationContext, request, projection).also { it.start() }
        service.refreshNotification()
    }

    /** Geste ou saisie envoyé par l'ordinateur. */
    fun onInput(context: Context, json: String) {
        val data = JSONObject(json)
        if (capture?.request?.sessionId != data.optString("sessionId")) return
        val service = RemoteControlService.instance
        if (service == null) {
            // Service d'accessibilité désactivé : l'utilisateur est prévenu une fois par session.
            if (!hintShown) {
                hintShown = true
                Notifications.remoteControlDisabled(context)
            }
            return
        }
        service.perform(data.getJSONObject("input"))
    }

    /** La session est terminée côté ordinateur ou réseau. */
    fun onStopped(sessionId: String) {
        if (pending?.sessionId == sessionId) {
            pending = null
            Notifications.cancelScreenRequest(RelaisApp.instance)
        }
        if (capture?.request?.sessionId == sessionId) stopCapture()
    }

    /** Arrêt demandé sur le téléphone (notification). */
    fun stopByUser(context: Context) {
        val current = capture ?: return
        RelaisNative.rejectScreen(current.request.sessionId, context.getString(R.string.screen_stopped_by_user))
        stopCapture()
    }

    private fun stopCapture() {
        val current = capture ?: return
        capture = null
        current.stop()
        RelaisService.instance?.apply {
            setProjecting(false)
            refreshNotification()
        }
    }

    /** Capture de l'écran par un affichage virtuel et envoi des images. */
    private class Capture(
        private val context: Context,
        val request: Request,
        private val projection: MediaProjection,
    ) {
        private val thread = HandlerThread("relais-screen").apply { start() }
        private val handler = Handler(thread.looper)
        private val minIntervalMs = 1000L / request.fps.coerceIn(1, 30)
        private var reader: ImageReader? = null
        private var display: VirtualDisplay? = null
        private var width = 0
        private var height = 0
        private var lastFrameMs = 0L
        private var scheduled = false
        private var bitmap: Bitmap? = null
        private val output = ByteArrayOutputStream()
        @Volatile
        private var stopped = false

        private val displayListener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {}
            override fun onDisplayRemoved(displayId: Int) {}
            override fun onDisplayChanged(displayId: Int) {
                if (displayId == Display.DEFAULT_DISPLAY) handler.post { resizeIfRotated() }
            }
        }

        fun start() {
            // Obligatoire depuis Android 14, avant de créer l'affichage virtuel.
            projection.registerCallback(object : MediaProjection.Callback() {
                override fun onStop() {
                    main.post { if (capture === this@Capture) stopByUser(context) }
                }
            }, handler)
            val (w, h, dpi) = targetSize()
            width = w
            height = h
            val newReader = newReader(w, h)
            reader = newReader
            display = projection.createVirtualDisplay(
                "Relais", w, h, dpi, DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                newReader.surface, null, handler,
            )
            context.getSystemService(DisplayManager::class.java).registerDisplayListener(displayListener, handler)
        }

        fun stop() {
            stopped = true
            handler.post {
                runCatching { context.getSystemService(DisplayManager::class.java).unregisterDisplayListener(displayListener) }
                runCatching { display?.release() }
                runCatching { reader?.close() }
                runCatching { projection.stop() }
                bitmap?.recycle()
                bitmap = null
                thread.quitSafely()
            }
        }

        /** Taille d'image : le petit côté limité à `maxWidth` (dimensions paires). */
        private fun targetSize(): Triple<Int, Int, Int> {
            val wm = context.getSystemService(WindowManager::class.java)
            val (realW, realH) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val bounds = wm.maximumWindowMetrics.bounds
                bounds.width() to bounds.height()
            } else {
                val size = android.graphics.Point()
                @Suppress("DEPRECATION")
                wm.defaultDisplay.getRealSize(size)
                size.x to size.y
            }
            val dpi = context.resources.displayMetrics.densityDpi
            val scale = minOf(1f, request.maxWidth.coerceAtLeast(240) / minOf(realW, realH).toFloat())
            fun even(v: Float) = (v.toInt() / 2 * 2).coerceAtLeast(2)
            return Triple(even(realW * scale), even(realH * scale), (dpi * scale).toInt().coerceAtLeast(72))
        }

        private fun newReader(w: Int, h: Int): ImageReader =
            ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 2).apply {
                setOnImageAvailableListener({ onImageAvailable() }, handler)
            }

        /** Rotation de l'écran : nouvel affichage aux nouvelles dimensions. */
        private fun resizeIfRotated() {
            if (stopped) return
            val (w, h, dpi) = targetSize()
            if (w == width && h == height) return
            width = w
            height = h
            val old = reader
            val newReader = newReader(w, h)
            reader = newReader
            display?.resize(w, h, dpi)
            display?.surface = newReader.surface
            old?.close()
            bitmap?.recycle()
            bitmap = null
        }

        /**
         * Limite le débit : une image trop rapprochée de la précédente n'est pas
         * lue tout de suite ; la plus récente sera envoyée à l'échéance (l'écran
         * final d'une animation n'est donc jamais perdu).
         */
        private fun onImageAvailable() {
            if (stopped || scheduled) return
            val wait = lastFrameMs + minIntervalMs - SystemClock.uptimeMillis()
            if (wait > 0) {
                scheduled = true
                handler.postDelayed({
                    scheduled = false
                    sendLatest()
                }, wait)
            } else {
                sendLatest()
            }
        }

        private fun sendLatest() {
            if (stopped) return
            val image = runCatching { reader?.acquireLatestImage() }.getOrNull() ?: return
            lastFrameMs = SystemClock.uptimeMillis()
            val jpeg = try {
                val plane = image.planes[0]
                val pixelStride = plane.pixelStride
                val rowWidth = plane.rowStride / pixelStride
                val w = image.width
                val h = image.height
                val buffer = bitmap?.takeIf { it.width == rowWidth && it.height == h }
                    ?: Bitmap.createBitmap(rowWidth, h, Bitmap.Config.ARGB_8888).also {
                        bitmap?.recycle()
                        bitmap = it
                    }
                buffer.copyPixelsFromBuffer(plane.buffer)
                val frame = if (rowWidth != w) Bitmap.createBitmap(buffer, 0, 0, w, h) else buffer
                output.reset()
                frame.compress(Bitmap.CompressFormat.JPEG, 60, output)
                if (frame !== buffer) frame.recycle()
                Triple(output.toByteArray(), w, h)
            } catch (e: Exception) {
                Log.w(TAG, "image d'écran : ${e.message}")
                null
            } finally {
                image.close()
            }
            if (jpeg != null && !RelaisNative.pushScreenFrame(request.sessionId, jpeg.first, jpeg.second, jpeg.third)) {
                // Session fermée par l'ordinateur.
                main.post { onStopped(request.sessionId) }
            }
        }
    }
}
