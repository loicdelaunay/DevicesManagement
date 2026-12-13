package dev.relais.android

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.MediaScannerConnection
import android.os.Build
import android.os.Environment
import org.json.JSONObject
import java.io.File

/**
 * Fichiers du téléphone : stockage partagé parcouru depuis les ordinateurs
 * (avec l'autorisation « accès à tous les fichiers ») et dossier de réception
 * Téléchargements/Relais.
 */
object Files {
    /** Accès au stockage partagé accordé ? */
    fun hasStorageAccess(context: Context): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            context.checkSelfPermission(Manifest.permission.READ_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED
        }

    /** Dossier de réception : Téléchargements/Relais, sinon un dossier propre à l'application. */
    fun inboxDir(context: Context): File {
        @Suppress("DEPRECATION")
        val downloads = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "Relais")
        if (writable(downloads)) return downloads
        val own = context.getExternalFilesDir("Recus") ?: File(context.filesDir, "recus")
        own.mkdirs()
        return own
    }

    private fun writable(dir: File): Boolean = runCatching {
        dir.mkdirs()
        val probe = File(dir, ".relais-test")
        probe.writeText("")
        probe.delete()
        true
    }.getOrDefault(false)

    /** Transmet les dossiers au cœur Rust (au démarrage et quand l'autorisation change). */
    fun configure(context: Context) {
        val shared = if (hasStorageAccess(context)) {
            @Suppress("DEPRECATION")
            Environment.getExternalStorageDirectory().absolutePath
        } else {
            ""
        }
        RelaisNative.configureFiles(shared, inboxDir(context).absolutePath)
    }

    /** Fichier reçu d'un ordinateur : indexation (Galerie, Musique…) et notification. */
    fun onReceived(context: Context, json: String) {
        val data = JSONObject(json)
        val path = data.getString("path")
        MediaScannerConnection.scanFile(context, arrayOf(path), null, null)
        Notifications.fileReceived(context, data.optString("name"), data.optString("from"))
    }
}
