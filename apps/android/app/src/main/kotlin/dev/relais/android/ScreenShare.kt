package dev.relais.android

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import org.json.JSONObject
import java.io.ByteArrayOutputStream

/**
 * Partage de l'écran avec un ordinateur (contrôle à distance).
 *
 * 1. Un ordinateur demande l'écran : l'utilisateur accepte sur le téléphone
 *    (notification, ou directement si l'interface est ouverte), puis Android
 *    demande son propre accord de capture.
 * 2. L'écran est encodé en vidéo par la puce du téléphone (MediaCodec, sans
 *    passer par le processeur) : AV1 si le téléphone a un encodeur AV1 matériel
 *    et que l'ordinateur le décode, sinon H.264 ; images JPEG en dernier recours
 *    (anciennes versions de l'ordinateur, encodeur indisponible).
 * 3. Les gestes reçus sont rejoués par [RemoteControlService].
 */
object ScreenShare {
    private const val TAG = "Relais"
    private const val REQUEST_TIMEOUT_MS = 60_000L
    private const val CODEC_AV1 = "av1"
    private const val CODEC_H264 = "h264"
    private const val CODEC_JPEG = "jpeg"
    private const val MIME_AV1 = "video/av01"

    /** Réponses de [RelaisNative.pushScreenVideo]. */
    private const val PUSH_KEYFRAME = 2
    private const val PUSH_CLOSED = -1

    /**
     * Demande d'un ordinateur : définition (petit côté), images par seconde,
     * qualité JPEG, débit vidéo et formats qu'il sait décoder (du préféré au moins bon).
     */
    class Request(
        val sessionId: String,
        val from: String,
        val maxWidth: Int,
        val fps: Int,
        val quality: Int,
        val bitrateKbps: Int,
        val codecs: List<String>,
    )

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

    /** La vidéo part en direct (même réseau) plutôt que par le serveur. */
    @Volatile
    var direct = false
        private set

    private var hintShown = false

    fun onRequest(context: Context, json: String) {
        val data = JSONObject(json)
        val request = Request(
            data.getString("sessionId"),
            data.optString("from").ifEmpty { context.getString(R.string.screen_unknown_device) },
            data.optInt("maxWidth", 720).takeIf { it > 0 } ?: 720,
            data.optInt("fps", 15).takeIf { it > 0 } ?: 15,
            data.optInt("quality", 60).takeIf { it > 0 } ?: 60,
            data.optInt("bitrateKbps", 8000).takeIf { it > 0 } ?: 8000,
            data.optJSONArray("codecs")?.let { list -> List(list.length()) { list.optString(it) } }
                ?: listOf(CODEC_JPEG),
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
        direct = false
        capture = Capture(context.applicationContext, request, projection).also { it.start() }
        service.refreshNotification()
    }

    /** L'ordinateur change définition, images par seconde, qualité ou débit (0 = inchangé). */
    fun onSettings(json: String) {
        val data = JSONObject(json)
        val current = capture?.takeIf { it.request.sessionId == data.optString("sessionId") } ?: return
        current.update(
            data.optInt("maxWidth"), data.optInt("fps"), data.optInt("quality"), data.optInt("bitrateKbps"),
        )
    }

    /** Chemin de la vidéo : direct (même réseau) ou par le serveur. */
    fun onPath(json: String) {
        val data = JSONObject(json)
        if (capture?.request?.sessionId != data.optString("sessionId")) return
        direct = data.optBoolean("direct")
        RelaisService.instance?.refreshNotification()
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

    /**
     * Capture de l'écran par un affichage virtuel, créé une seule fois (exigence
     * d'Android 14) : seule sa surface de destination change quand la définition,
     * le format ou l'orientation changent.
     */
    private class Capture(
        private val context: Context,
        val request: Request,
        private val projection: MediaProjection,
    ) {
        private val thread = HandlerThread("relais-screen").apply { start() }
        private val handler = Handler(thread.looper)
        // Réglages modifiables pendant la session (fil de capture uniquement).
        private var maxWidth = request.maxWidth
        private var fps = request.fps.coerceIn(1, 120)
        private var quality = request.quality.coerceIn(10, 95)
        private var bitrateKbps = request.bitrateKbps.coerceIn(500, 100_000)
        /** Formats encore possibles, du préféré au moins bon (un format en échec est retiré). */
        private val formats = request.codecs.filter { it == CODEC_AV1 || it == CODEC_H264 }.toMutableList()
        private var display: VirtualDisplay? = null
        private var output: Output? = null
        @Volatile
        private var stopped = false

        private val displayListener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {}
            override fun onDisplayRemoved(displayId: Int) {}
            override fun onDisplayChanged(displayId: Int) {
                if (displayId == Display.DEFAULT_DISPLAY) handler.post { rebuild(onlyIfResized = true) }
            }
        }

        fun start() {
            // Obligatoire depuis Android 14, avant de créer l'affichage virtuel.
            projection.registerCallback(object : MediaProjection.Callback() {
                override fun onStop() {
                    main.post { if (capture === this@Capture) stopByUser(context) }
                }
            }, handler)
            handler.post {
                val first = createOutput()
                output = first
                display = projection.createVirtualDisplay(
                    "Relais", first.width, first.height, first.dpi,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, first.surface, null, handler,
                )
                context.getSystemService(DisplayManager::class.java).registerDisplayListener(displayListener, handler)
            }
        }

        fun stop() {
            stopped = true
            handler.post {
                runCatching { context.getSystemService(DisplayManager::class.java).unregisterDisplayListener(displayListener) }
                runCatching { display?.release() }
                output?.release()
                output = null
                runCatching { projection.stop() }
                thread.quitSafely()
            }
        }

        /** Nouveaux réglages demandés par l'ordinateur (0 = inchangé). */
        fun update(newWidth: Int, newFps: Int, newQuality: Int, newBitrateKbps: Int) {
            handler.post {
                if (stopped) return@post
                var restart = false
                if (newQuality > 0) quality = newQuality.coerceIn(10, 95)
                if (newBitrateKbps > 0) bitrateKbps = newBitrateKbps.coerceIn(500, 100_000)
                if (newFps > 0 && newFps.coerceIn(1, 120) != fps) {
                    fps = newFps.coerceIn(1, 120)
                    restart = true
                }
                if (newWidth > 0 && newWidth != maxWidth) {
                    maxWidth = newWidth
                    restart = true
                }
                if (restart) rebuild(onlyIfResized = false) else output?.applySettings()
            }
        }

        /** Dimensions réelles de l'écran (orientation actuelle). */
        private fun screenSize(): Pair<Int, Int> {
            val wm = context.getSystemService(WindowManager::class.java)
            return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val bounds = wm.maximumWindowMetrics.bounds
                bounds.width() to bounds.height()
            } else {
                val size = android.graphics.Point()
                @Suppress("DEPRECATION")
                wm.defaultDisplay.getRealSize(size)
                size.x to size.y
            }
        }

        /** Taille d'image visée : le petit côté limité à `maxWidth`, multiple de `align`. */
        private fun targetSize(align: Int, extraScale: Float = 1f): Pair<Int, Int> {
            val (realW, realH) = screenSize()
            val scale = minOf(1f, maxWidth.coerceAtLeast(240) / minOf(realW, realH).toFloat()) * extraScale
            fun aligned(v: Float) = (v.toInt() / align * align).coerceAtLeast(align)
            return aligned(realW * scale) to aligned(realH * scale)
        }

        private fun dpiFor(width: Int): Int {
            val realW = screenSize().first
            return (context.resources.displayMetrics.densityDpi * width / realW.toFloat()).toInt().coerceAtLeast(72)
        }

        /**
         * Rotation, définition ou images par seconde changées : nouvelle surface
         * (nouvel encodeur), branchée sur l'affichage virtuel existant.
         */
        private fun rebuild(onlyIfResized: Boolean) {
            if (stopped) return
            val current = output
            if (onlyIfResized && current != null && current.matches()) return
            val next = createOutput()
            output = next
            display?.resize(next.width, next.height, next.dpi)
            display?.surface = next.surface
            current?.release()
        }

        /** Premier format qui démarre : AV1/H.264 matériel, sinon JPEG. */
        private fun createOutput(): Output {
            while (formats.isNotEmpty()) {
                val format = formats.first()
                val video = runCatching { VideoOutput(format) }
                    .onFailure { Log.w(TAG, "encodeur $format indisponible : ${it.message}") }
                    .getOrNull()
                if (video != null) {
                    Log.i(TAG, "écran : ${video.describe()}")
                    return video
                }
                formats.removeAt(0)
            }
            return JpegOutput()
        }

        /** L'encodeur a échoué en cours de session : format suivant. */
        private fun failover(failed: Output, reason: String) {
            if (stopped || output !== failed) return
            Log.w(TAG, "encodeur en échec ($reason) : format suivant")
            if (failed is VideoOutput) formats.remove(failed.format)
            rebuild(onlyIfResized = false)
        }

        private fun sessionClosed() {
            main.post { onStopped(request.sessionId) }
        }

        /** Destination des images de l'affichage virtuel. */
        private abstract inner class Output {
            abstract val width: Int
            abstract val height: Int
            abstract val surface: Surface
            val dpi: Int get() = dpiFor(width)
            /** Toujours adaptée à l'orientation et à la définition actuelles. */
            abstract fun matches(): Boolean
            /** Qualité ou débit changés en cours de session. */
            open fun applySettings() {}
            abstract fun release()
        }

        /**
         * Vidéo encodée par la puce du téléphone : l'affichage virtuel dessine
         * directement dans la surface d'entrée de l'encodeur.
         */
        private inner class VideoOutput(val format: String) : Output() {
            private val mime = if (format == CODEC_AV1) MIME_AV1 else MediaFormat.MIMETYPE_VIDEO_AVC
            private val info = findEncoder(mime, hardwareOnly = format == CODEC_AV1)
                ?: throw IllegalStateException("aucun encodeur $mime")
            private val caps: MediaCodecInfo.VideoCapabilities =
                info.getCapabilitiesForType(mime).videoCapabilities
                    ?: throw IllegalStateException("capacités de ${info.name} inconnues")
            private val codec: MediaCodec
            override val width: Int
            override val height: Int
            override val surface: Surface
            private var released = false
            /** Paramètres de séquence (SPS/PPS, en-tête AV1), répétés devant chaque image clé. */
            private var config: ByteArray? = null
            private var lastKeyRequest = 0L
            private val alignment: Int
            /** Définition visée avant une éventuelle réduction pour l'encodeur. */
            private val requested: Pair<Int, Int>

            private val callback = object : MediaCodec.Callback() {
                override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {}

                override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}

                override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
                    val reason = e.diagnosticInfo ?: e.toString()
                    handler.post { failover(this@VideoOutput, reason) }
                }

                override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                    if (released || stopped) return
                    val packet = try {
                        val buffer = codec.getOutputBuffer(index)
                        if (buffer == null || info.size <= 0) {
                            null
                        } else {
                            buffer.position(info.offset)
                            buffer.limit(info.offset + info.size)
                            ByteArray(info.size).also { buffer.get(it) }
                        }
                    } catch (e: IllegalStateException) {
                        return // encodeur arrêté entre-temps
                    } finally {
                        runCatching { codec.releaseOutputBuffer(index, false) }
                    }
                    if (packet == null) return
                    if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                        config = sequenceHeader(packet)
                        return
                    }
                    val key = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                    val header = config
                    val data = if (key && header != null) header + packet else packet
                    when (RelaisNative.pushScreenVideo(request.sessionId, data, width, height, format, key)) {
                        PUSH_KEYFRAME -> requestKeyframe()
                        PUSH_CLOSED -> sessionClosed()
                    }
                }
            }

            init {
                alignment = maxOf(8, caps.widthAlignment, caps.heightAlignment)
                requested = targetSize(alignment)
                val (w, h) = fitSize()
                width = w
                height = h
                codec = MediaCodec.createByCodecName(info.name)
                try {
                    codec.setCallback(callback, handler)
                    try {
                        codec.configure(mediaFormat(full = true), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    } catch (e: Exception) {
                        // Certains encodeurs refusent les réglages facultatifs.
                        codec.reset()
                        codec.setCallback(callback, handler)
                        codec.configure(mediaFormat(full = false), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    }
                    surface = codec.createInputSurface()
                    codec.start()
                } catch (e: Exception) {
                    codec.release()
                    throw e
                }
            }

            fun describe() = "$format ${width}×$height, $fps i/s, $bitrateKbps kbit/s (${info.name})"

            /** Définition visée, réduite si l'encodeur ne la prend pas en charge. */
            private fun fitSize(): Pair<Int, Int> {
                var scale = 1f
                repeat(12) {
                    val (w, h) = targetSize(alignment, scale)
                    if (caps.isSizeSupported(w, h)) return w to h
                    scale *= 0.85f
                }
                throw IllegalStateException("définition non prise en charge")
            }

            private fun mediaFormat(full: Boolean) = MediaFormat.createVideoFormat(mime, width, height).apply {
                setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                setInteger(MediaFormat.KEY_BIT_RATE, bitrateKbps * 1000)
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                // Images clés à la demande seulement (perte, nouveau spectateur).
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 10)
                // Écran immobile : l'encodeur ne reçoit rien ; une image répétée
                // après 100 ms affine la qualité de l'image finale.
                setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000L)
                if (!full) return@apply
                setInteger(MediaFormat.KEY_PRIORITY, 0) // temps réel
                setInteger(MediaFormat.KEY_LATENCY, 1)
                if (mime == MediaFormat.MIMETYPE_VIDEO_AVC) {
                    // Profil de base : décodé partout, sans images réordonnées.
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline)
                }
                // Couleurs attendues par le décodeur de l'ordinateur.
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT601_NTSC)
                setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    setFloat(MediaFormat.KEY_MAX_FPS_TO_ENCODER, fps.toFloat())
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
            }

            override fun matches() = targetSize(alignment) == requested

            override fun applySettings() {
                if (released) return
                runCatching {
                    codec.setParameters(Bundle().apply {
                        putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitrateKbps * 1000)
                    })
                }
            }

            private fun requestKeyframe() {
                val now = SystemClock.uptimeMillis()
                if (released || now - lastKeyRequest < 50) return
                lastKeyRequest = now
                runCatching {
                    codec.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
                }
            }

            /**
             * Paramètres de séquence tels que le décodeur les attend : H.264 en
             * Annex B tel quel ; AV1 sans l'en-tête « av1C » de 4 octets s'il est présent.
             */
            private fun sequenceHeader(packet: ByteArray): ByteArray =
                if (format == CODEC_AV1 && packet.size > 4 && packet[0] == 0x81.toByte()) {
                    packet.copyOfRange(4, packet.size)
                } else {
                    packet
                }

            override fun release() {
                if (released) return
                released = true
                runCatching { codec.stop() }
                runCatching { codec.release() }
                runCatching { surface.release() }
            }
        }

        /** Images JPEG : repli universel (anciennes versions de l'ordinateur). */
        private inner class JpegOutput : Output() {
            override val width: Int
            override val height: Int
            private val reader: ImageReader
            override val surface: Surface get() = reader.surface
            private var lastFrameMs = 0L
            private var scheduled = false
            private var bitmap: Bitmap? = null
            private val jpeg = ByteArrayOutputStream()
            private var released = false

            init {
                val (w, h) = targetSize(2)
                width = w
                height = h
                reader = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 2).apply {
                    setOnImageAvailableListener({ onImageAvailable() }, handler)
                }
                Log.i(TAG, "écran : JPEG ${w}×$h")
            }

            override fun matches() = targetSize(2) == (width to height)

            /**
             * Limite le débit : une image trop rapprochée de la précédente n'est pas
             * lue tout de suite ; la plus récente sera envoyée à l'échéance (l'écran
             * final d'une animation n'est donc jamais perdu).
             */
            private fun onImageAvailable() {
                if (released || stopped || scheduled) return
                val wait = lastFrameMs + 1000L / fps - SystemClock.uptimeMillis()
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
                if (released || stopped) return
                val image = runCatching { reader.acquireLatestImage() }.getOrNull() ?: return
                lastFrameMs = SystemClock.uptimeMillis()
                val encoded = try {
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
                    jpeg.reset()
                    frame.compress(Bitmap.CompressFormat.JPEG, quality, jpeg)
                    if (frame !== buffer) frame.recycle()
                    Triple(jpeg.toByteArray(), w, h)
                } catch (e: Exception) {
                    Log.w(TAG, "image d'écran : ${e.message}")
                    null
                } finally {
                    image.close()
                }
                if (encoded != null &&
                    !RelaisNative.pushScreenFrame(request.sessionId, encoded.first, encoded.second, encoded.third)
                ) {
                    sessionClosed()
                }
            }

            override fun release() {
                if (released) return
                released = true
                runCatching { reader.close() }
                bitmap?.recycle()
                bitmap = null
            }
        }
    }

    /**
     * Encodeur pour un type vidéo : matériel de préférence (logiciel accepté pour
     * H.264 seulement, l'AV1 logiciel étant trop lent pour le temps réel).
     */
    private fun findEncoder(mime: String, hardwareOnly: Boolean): MediaCodecInfo? {
        val candidates = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { info ->
            info.isEncoder && info.supportedTypes.any { it.equals(mime, ignoreCase = true) }
        }
        val (hardware, software) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            candidates.filter { !it.isAlias }.partition { it.isHardwareAccelerated }
        } else {
            // Avant Android 10 : les encodeurs logiciels de Google sont reconnaissables à leur nom.
            candidates.partition { !it.name.startsWith("OMX.google.") && !it.name.startsWith("c2.android.") }
        }
        return hardware.firstOrNull() ?: if (hardwareOnly) null else software.firstOrNull()
    }
}
