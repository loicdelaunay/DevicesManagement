package dev.relais.android

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.util.Log
import android.widget.Toast
import org.json.JSONArray
import java.io.File

/**
 * « Partager » → Relais depuis n'importe quelle application : envoie les
 * fichiers à un appareil (choisi s'il y en a plusieurs), ou copie le texte
 * partagé dans le presse-papiers des ordinateurs.
 */
class ShareActivity : Activity() {
    private class Device(val id: String, val name: String)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (!RelaisNative.isPaired()) {
            finishWith(getString(R.string.share_not_paired))
            return
        }
        val uris = streams(intent)
        if (uris.isEmpty()) {
            val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString().orEmpty()
            if (text.isEmpty()) {
                finish()
                return
            }
            val count = RelaisNative.sendClipboard(text)
            finishWith(
                if (count > 0) resources.getQuantityString(R.plurals.share_text_sent, count, count)
                else getString(R.string.share_no_device),
            )
            return
        }
        val devices = devices()
        when (devices.size) {
            0 -> finishWith(getString(R.string.share_no_device))
            1 -> send(devices[0], uris)
            else -> AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Light_Dialog_Alert)
                .setTitle(R.string.share_choose)
                .setItems(devices.map { it.name }.toTypedArray()) { _, which -> send(devices[which], uris) }
                .setOnCancelListener { finish() }
                .show()
        }
    }

    private fun finishWith(message: String) {
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
        finish()
    }

    @Suppress("DEPRECATION")
    private fun streams(intent: Intent): List<Uri> = when (intent.action) {
        Intent.ACTION_SEND -> listOfNotNull(
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
            } else {
                intent.getParcelableExtra(Intent.EXTRA_STREAM)
            },
        )
        Intent.ACTION_SEND_MULTIPLE ->
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
            } else {
                intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
            }.orEmpty()
        else -> emptyList()
    }

    /** Appareils en ligne, ordinateurs en premier. */
    private fun devices(): List<Device> {
        val list = JSONArray(RelaisNative.devicesJson())
        return (0 until list.length()).map { list.getJSONObject(it) }
            .sortedBy { if (it.optString("kind") == "desktop") 0 else 1 }
            .map { Device(it.getString("id"), it.getString("name")) }
    }

    private fun send(device: Device, uris: List<Uri>) {
        val app = applicationContext
        // Copie les fichiers tant que l'autorisation de lecture accordée à cette activité est valable.
        val files = uris.mapNotNull { copyToCache(it) }
        Toast.makeText(this, getString(R.string.share_sending, device.name), Toast.LENGTH_SHORT).show()
        finish()
        Thread({ upload(app, device, files) }, "relais-share").start()
    }

    private fun copyToCache(uri: Uri): File? = runCatching {
        val dir = File(cacheDir, "partage/${System.nanoTime()}").apply { mkdirs() }
        val file = File(dir, displayName(uri))
        contentResolver.openInputStream(uri)!!.use { input -> file.outputStream().use { input.copyTo(it) } }
        file
    }.onFailure { Log.w("Relais", "lecture de $uri : ${it.message}") }.getOrNull()

    private fun displayName(uri: Uri): String {
        val name = runCatching {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) it.getString(0) else null
            }
        }.getOrNull() ?: uri.lastPathSegment ?: "fichier"
        return name.substringAfterLast('/').ifBlank { "fichier" }
    }

    private companion object {
        fun upload(context: Context, device: Device, files: List<File>) {
            if (files.isEmpty()) {
                Notifications.transferDone(context, device.name, 0, context.getString(R.string.share_read_failed))
                return
            }
            Notifications.transferStarted(context, device.name, files.size)
            var sent = 0
            var error: String? = null
            for (file in files) {
                val reply = RelaisNative.sendFile(device.id, file.absolutePath)
                if (reply.startsWith("OK:")) sent++ else error = reply.removePrefix("ERR:")
                file.parentFile?.deleteRecursively()
            }
            Notifications.transferDone(context, device.name, sent, error)
        }
    }
}
