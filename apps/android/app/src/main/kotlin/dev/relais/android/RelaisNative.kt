package dev.relais.android

import android.util.Log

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

    @JvmStatic
    fun permissionsJson(): String = Permissions.statusJson(RelaisApp.instance)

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
