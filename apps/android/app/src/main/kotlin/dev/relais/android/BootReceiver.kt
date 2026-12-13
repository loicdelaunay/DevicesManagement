package dev.relais.android

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Relance la connexion au démarrage du téléphone et après une mise à jour de l'application. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED ->
                if (RelaisNative.isPaired()) RelaisService.start(context)
        }
    }
}
