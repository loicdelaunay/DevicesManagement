package dev.relais.android

import android.util.Log
import org.json.JSONObject

/**
 * Pont avec la bibliothèque Rust `librelais_android.so`.
 *
 * Les fonctions `external` sont implémentées en Rust (apps/android/rust/src/bridge.rs).
 * Les fonctions annotées `@JvmStatic` sans `external` sont appelées depuis Rust.
 */
object RelaisNative {
    private const val TAG = "Relais"

    /** Dernier état de connexion connu : connected, connecting, offline, revoked. */
    @Volatile
    var state: String = "offline"
        private set

    init {
        System.loadLibrary("relais_android")
    }

    /** Initialise le cœur ; renvoie `true` si l'appareil est appairé (le client est alors démarré). */
    @JvmStatic external fun nativeInit(dataDir: String): Boolean

    /** Appaire le téléphone (bloquant). Renvoie "OK:<code>" ou "ERR:<message>". */
    @JvmStatic external fun pair(link: String, name: String): String

    @JvmStatic external fun isPaired(): Boolean

    /** Publie un événement : notification_posted, notification_removed, sms, call. */
    @JvmStatic external fun publish(kind: String, json: String): Boolean

    @JvmStatic external fun reportResult(commandId: String, ok: Boolean, error: String)

    @JvmStatic external fun updateStatus(json: String)

    @JvmStatic external fun wake()

    @JvmStatic external fun connectionState(): String

    /** Dossier partagé (vide : aucun) et dossier de réception. */
    @JvmStatic external fun configureFiles(shared: String, inbox: String)

    /** Appareils en ligne : [{id, name, kind}]. */
    @JvmStatic external fun devicesJson(): String

    /** Envoie un fichier (bloquant). Renvoie "OK:<nom>" ou "ERR:<message>". */
    @JvmStatic external fun sendFile(target: String, path: String): String

    /** Copie un texte sur les ordinateurs en ligne ; renvoie leur nombre. */
    @JvmStatic external fun sendClipboard(text: String): Int

    /** Image JPEG de l'écran partagé ; `false` si la session est terminée. */
    @JvmStatic external fun pushScreenFrame(sessionId: String, jpeg: ByteArray, width: Int, height: Int): Boolean

    /**
     * Unité vidéo encodée (`codec` : « h264 » ou « av1 ») ; renvoie 0 (envoyée),
     * 1 (abandonnée : réseau en retard), 2 (abandonnée : produire une image clé)
     * ou -1 (session terminée).
     */
    @JvmStatic external fun pushScreenVideo(
        sessionId: String,
        data: ByteArray,
        width: Int,
        height: Int,
        codec: String,
        keyframe: Boolean,
    ): Int

    @JvmStatic external fun rejectScreen(sessionId: String, reason: String)

    @JvmStatic external fun stopScreen(sessionId: String)

    /** L'interface revient au premier plan (elle relit autorisations et réglages). */
    @JvmStatic external fun uiResumed()

    /** Fonction de synchronisation active ? (notifications, messages, calls, files, remote_control, clipboard, status) */
    @JvmStatic external fun featureEnabled(name: String): Boolean

    /** Active ou coupe une fonction de synchronisation sur ce téléphone. */
    @JvmStatic external fun setFeature(name: String, enabled: Boolean)

    // ----------------------------------------------------------- Appels depuis Rust

    @JvmStatic
    fun onCommand(id: String, kind: String, json: String) {
        CommandExecutor.execute(RelaisApp.instance, id, kind, json)
    }

    @JvmStatic
    fun onConnectionChanged(newState: String) {
        state = newState
        Log.i(TAG, "connexion : $newState")
        // Après un appairage depuis l'interface, le service n'est pas encore lancé.
        if (newState != "revoked" && RelaisService.instance == null && MainActivity.current != null) {
            RelaisService.start(RelaisApp.instance)
        }
        RelaisService.instance?.onConnectionChanged(newState)
    }

    /**
     * Événement du cœur ou de l'interface : partage d'écran, gestes, fichier
     * reçu, réglages de partage des notifications, presse-papiers.
     */
    @JvmStatic
    fun onEvent(kind: String, json: String) {
        val app = RelaisApp.instance
        try {
            when (kind) {
                "screen_request" -> ScreenShare.onRequest(app, json)
                "screen_input" -> ScreenShare.onInput(app, json)
                "screen_settings" -> ScreenShare.onSettings(json)
                "screen_path" -> ScreenShare.onPath(json)
                "screen_stopped" -> ScreenShare.onStopped(JSONObject(json).getString("sessionId"))
                "file_received" -> Files.onReceived(app, json)
                "features_changed" -> NotificationFilter.onFeaturesChanged(app)
                "install_update" -> Updater.install(app, JSONObject(json).getString("path"))
                "open_url" -> runCatching {
                    app.startActivity(
                        android.content.Intent(android.content.Intent.ACTION_VIEW, android.net.Uri.parse(JSONObject(json).getString("url")))
                            .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK),
                    )
                }
                "set_clipboard" -> Clipboard.set(app, JSONObject(json).getString("text"))
                "set_notification_sharing" ->
                    NotificationFilter.setEnabled(app, JSONObject(json).getBoolean("enabled"))
                "set_notification_app" -> JSONObject(json).let {
                    NotificationFilter.setApp(app, it.getString("package"), it.getBoolean("enabled"))
                }
                "set_all_notification_apps" ->
                    NotificationFilter.setAll(app, JSONObject(json).getBoolean("enabled"))
                else -> Log.w(TAG, "événement inconnu : $kind")
            }
        } catch (e: Exception) {
            Log.w(TAG, "événement $kind : ${e.message}")
        }
    }

    /** Valeur demandée par le cœur ou l'interface (null si inconnue). */
    @JvmStatic
    fun query(kind: String, arg: String): String? {
        val app = RelaisApp.instance
        return runCatching {
            when (kind) {
                "permissions" -> Permissions.statusJson(app)
                "clipboard" -> Clipboard.read(app)
                "notification_sharing" -> NotificationFilter.json(app)
                "cache_dir" -> app.cacheDir.absolutePath
                else -> null
            }
        }.onFailure { Log.w(TAG, "requête $kind ($arg) : ${it.message}") }.getOrNull()
    }

    @JvmStatic
    fun openSettings(kind: String) {
        Permissions.request(RelaisApp.instance, kind)
    }

    @JvmStatic
    fun ring() {
        Ringer.ring(RelaisApp.instance)
    }

    @JvmStatic
    fun restartUi() {
        RelaisApp.instance.restartProcess()
    }
}
