package dev.relais.android

import android.app.NativeActivity
import android.os.Build
import android.os.Bundle
import android.window.OnBackInvokedDispatcher

/**
 * Activité de l'interface : une NativeActivity dont le rendu et la logique sont
 * en Rust (Slint). Elle démarre le service d'arrière-plan et sert d'hôte aux
 * demandes d'autorisations.
 */
class MainActivity : NativeActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        current = this
        Permissions.requestNotificationsOnce(this)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            // Geste « retour » : l'application passe en arrière-plan au lieu de se fermer.
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
                moveTaskToBack(true)
            }
        }
    }

    override fun onResume() {
        super.onResume()
        current = this
        resumed = true
        // Une autorisation de stockage a pu être accordée dans les réglages.
        Files.configure(this)
        RelaisNative.uiResumed()
        if (RelaisNative.isPaired()) {
            RelaisService.start(this)
            RelaisNative.wake()
        }
    }

    @Deprecated("API système")
    @Suppress("GestureBackNavigation") // Android 12 et moins ; voir OnBackInvokedDispatcher ci-dessus.
    override fun onBackPressed() {
        // Ne pas détruire l'activité : l'interface Slint ne peut être initialisée
        // qu'une fois par processus. L'application passe simplement en arrière-plan.
        moveTaskToBack(true)
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        RelaisService.instance?.restartMonitors()
    }

    override fun onPause() {
        resumed = false
        super.onPause()
    }

    override fun onDestroy() {
        if (current === this) current = null
        super.onDestroy()
    }

    companion object {
        @Volatile
        var current: MainActivity? = null
            private set

        /** Interface au premier plan (une demande peut s'y afficher directement). */
        @Volatile
        var resumed = false
            private set
    }
}
