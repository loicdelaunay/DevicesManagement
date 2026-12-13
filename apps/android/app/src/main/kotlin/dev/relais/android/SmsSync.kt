package dev.relais.android

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.database.ContentObserver
import android.os.Handler
import android.os.HandlerThread
import android.provider.Telephony
import org.json.JSONObject

/**
 * Synchronise les SMS : au premier lancement les 30 derniers jours, ensuite
 * chaque nouveau message (reçu ou envoyé, y compris depuis un ordinateur).
 */
class SmsSync(private val context: Context) {
    private val prefs = context.getSharedPreferences("relais", Context.MODE_PRIVATE)
    private val thread = HandlerThread("relais-sms").apply { start() }
    private val handler = Handler(thread.looper)
    private val observer = object : ContentObserver(handler) {
        override fun onChange(selfChange: Boolean) {
            sync()
        }
    }

    private fun granted() =
        context.checkSelfPermission(Manifest.permission.READ_SMS) == PackageManager.PERMISSION_GRANTED

    fun start() {
        if (!granted()) return
        context.contentResolver.registerContentObserver(Telephony.Sms.CONTENT_URI, true, observer)
        handler.post { sync() }
    }

    fun stop() {
        runCatching { context.contentResolver.unregisterContentObserver(observer) }
        thread.quitSafely()
    }

    private fun sync() {
        if (!granted() || !RelaisNative.isPaired()) return
        val last = prefs.getLong(KEY_LAST_ID, -1L)
        val (selection, args) = if (last < 0) {
            "${Telephony.Sms.DATE} > ?" to arrayOf((System.currentTimeMillis() - INITIAL_WINDOW_MS).toString())
        } else {
            "${Telephony.Sms._ID} > ?" to arrayOf(last.toString())
        }
        val projection = arrayOf(
            Telephony.Sms._ID, Telephony.Sms.THREAD_ID, Telephony.Sms.ADDRESS, Telephony.Sms.BODY,
            Telephony.Sms.DATE, Telephony.Sms.TYPE, Telephony.Sms.READ,
        )
        var maxId = last
        runCatching {
            context.contentResolver.query(
                Telephony.Sms.CONTENT_URI, projection, selection, args, "${Telephony.Sms._ID} ASC",
            )?.use { c ->
                var count = 0
                while (c.moveToNext() && count < MAX_PER_SYNC) {
                    val id = c.getLong(0)
                    val type = c.getInt(5)
                    if (type == Telephony.Sms.MESSAGE_TYPE_DRAFT) {
                        maxId = maxOf(maxId, id)
                        continue
                    }
                    val address = c.getString(2).orEmpty()
                    val json = JSONObject()
                        .put("id", "sms:$id")
                        .put("threadId", c.getLong(1).toString())
                        .put("address", address)
                        .put("contactName", Contacts.name(context, address))
                        .put("body", c.getString(3).orEmpty())
                        .put("outgoing", type != Telephony.Sms.MESSAGE_TYPE_INBOX)
                        .put("dateMs", c.getLong(4))
                        .put("read", c.getInt(6) == 1)
                    // Non publié (client arrêté) : on réessaiera au prochain changement.
                    if (!RelaisNative.publish("sms", json.toString())) break
                    maxId = maxOf(maxId, id)
                    count++
                }
            }
        }
        if (maxId != last) prefs.edit().putLong(KEY_LAST_ID, maxId).apply()
    }

    private companion object {
        const val KEY_LAST_ID = "sms_last_id"
        const val INITIAL_WINDOW_MS = 30L * 24 * 3600 * 1000
        const val MAX_PER_SYNC = 2000
    }
}
