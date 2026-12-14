package dev.relais.android

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Log
import java.io.File

/**
 * Installation d'une nouvelle version de Relais (APK téléchargé et vérifié par
 * le cœur Rust) avec PackageInstaller : Android demande confirmation.
 */
object Updater {
    private const val TAG = "Relais"

    fun install(context: Context, path: String) {
        val apk = File(path)
        if (!apk.isFile) {
            Notifications.updateFailed(context, context.getString(R.string.update_missing))
            return
        }
        // Sources inconnues : l'utilisateur autorise Relais une fois, puis relance la mise à jour.
        if (!context.packageManager.canRequestPackageInstalls()) {
            runCatching {
                context.startActivity(
                    Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}"))
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                )
            }
            Notifications.updateFailed(context, context.getString(R.string.update_allow_installs))
            return
        }
        try {
            val installer = context.packageManager.packageInstaller
            val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
                setAppPackageName(context.packageName)
            }
            val id = installer.createSession(params)
            installer.openSession(id).use { session ->
                apk.inputStream().use { input ->
                    session.openWrite("relais.apk", 0, apk.length()).use { output ->
                        input.copyTo(output)
                        session.fsync(output)
                    }
                }
                // Le système complète l'intention avec le résultat : elle doit être modifiable.
                val status = PendingIntent.getBroadcast(
                    context,
                    id,
                    Intent(context, ActionReceiver::class.java).setAction(ActionReceiver.ACTION_INSTALL_STATUS),
                    PendingIntent.FLAG_UPDATE_CURRENT or
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0,
                )
                session.commit(status.intentSender)
            }
        } catch (e: Exception) {
            Log.w(TAG, "mise à jour : ${e.message}")
            Notifications.updateFailed(context, e.message ?: e.javaClass.simpleName)
        }
    }

    /** Résultat de l'installation (ActionReceiver). */
    fun onStatus(context: Context, intent: Intent) {
        when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                @Suppress("DEPRECATION")
                val confirm = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                }
                confirm?.let { runCatching { context.startActivity(it.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) } }
            }
            PackageInstaller.STATUS_SUCCESS -> Log.i(TAG, "mise à jour installée")
            PackageInstaller.STATUS_FAILURE_CONFLICT, PackageInstaller.STATUS_FAILURE_INCOMPATIBLE ->
                Notifications.updateFailed(context, context.getString(R.string.update_signature))
            PackageInstaller.STATUS_FAILURE_ABORTED -> Log.i(TAG, "mise à jour annulée")
            else -> Notifications.updateFailed(
                context,
                intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "code $status",
            )
        }
    }
}
