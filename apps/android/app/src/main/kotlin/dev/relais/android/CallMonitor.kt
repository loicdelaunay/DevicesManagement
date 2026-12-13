package dev.relais.android

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.provider.CallLog
import android.telephony.TelephonyManager
import org.json.JSONObject
import java.util.UUID
import kotlin.concurrent.thread

/**
 * Suit les appels en temps réel (sonnerie, en cours, terminé, manqué) et
 * importe le journal d'appels récent au premier lancement.
 */
class CallMonitor(private val context: Context) {
    private data class Current(
        val id: String,
        var number: String,
        val startedMs: Long,
        val outgoing: Boolean,
        var answeredMs: Long = 0,
    )

    private val prefs = context.getSharedPreferences("relais", Context.MODE_PRIVATE)
    private var current: Current? = null
    private var registered = false

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, intent: Intent) {
            if (intent.action != TelephonyManager.ACTION_PHONE_STATE_CHANGED) return
            @Suppress("DEPRECATION")
            val number = intent.getStringExtra(TelephonyManager.EXTRA_INCOMING_NUMBER)
            onState(intent.getStringExtra(TelephonyManager.EXTRA_STATE), number)
        }
    }

    private fun granted(permission: String) =
        context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    fun start() {
        if (!granted(Manifest.permission.READ_PHONE_STATE)) return
        val filter = IntentFilter(TelephonyManager.ACTION_PHONE_STATE_CHANGED)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_EXPORTED)
        } else {
            context.registerReceiver(receiver, filter)
        }
        registered = true
        if (!prefs.getBoolean(KEY_LOG_IMPORTED, false)) thread(name = "relais-calllog") { importCallLog() }
    }

    fun stop() {
        if (registered) runCatching { context.unregisterReceiver(receiver) }
        registered = false
    }

    @Synchronized
    private fun onState(state: String?, number: String?) {
        val now = System.currentTimeMillis()
        when (state) {
            TelephonyManager.EXTRA_STATE_RINGING -> {
                val call = current
                if (call == null) {
                    current = Current(UUID.randomUUID().toString(), number.orEmpty(), now, outgoing = false)
                    publish(current!!, "ringing")
                } else if (!number.isNullOrEmpty() && call.number.isEmpty()) {
                    // Le système diffuse l'état deux fois : le numéro arrive dans la seconde.
                    call.number = number
                    publish(call, "ringing")
                }
            }
            TelephonyManager.EXTRA_STATE_OFFHOOK -> {
                val call = current
                if (call == null) {
                    current = Current(UUID.randomUUID().toString(), "", now, outgoing = true, answeredMs = now)
                    publish(current!!, "outgoing")
                } else if (!call.outgoing && call.answeredMs == 0L) {
                    call.answeredMs = now
                    publish(call, "active")
                }
            }
            TelephonyManager.EXTRA_STATE_IDLE -> {
                val call = current ?: return
                current = null
                val answered = call.answeredMs > 0
                val duration = if (answered) (now - call.answeredMs) / 1000 else 0
                val final = when {
                    call.outgoing -> "outgoing"
                    answered -> "ended"
                    else -> "missed"
                }
                if (call.outgoing && call.number.isEmpty()) call.number = lastOutgoingNumber()
                publish(call, final, duration)
            }
        }
    }

    private fun publish(call: Current, state: String, duration: Long = 0) {
        val json = JSONObject()
            .put("callId", call.id)
            .put("number", call.number)
            .put("contactName", Contacts.name(context, call.number))
            .put("state", state)
            .put("startedMs", call.startedMs)
            .put("durationSecs", duration)
        RelaisNative.publish("call", json.toString())
    }

    private fun lastOutgoingNumber(): String {
        if (!granted(Manifest.permission.READ_CALL_LOG)) return ""
        return runCatching {
            context.contentResolver.query(
                CallLog.Calls.CONTENT_URI, arrayOf(CallLog.Calls.NUMBER),
                "${CallLog.Calls.TYPE} = ?", arrayOf(CallLog.Calls.OUTGOING_TYPE.toString()),
                "${CallLog.Calls.DATE} DESC",
            )?.use { c -> if (c.moveToFirst()) c.getString(0).orEmpty() else "" }.orEmpty()
        }.getOrDefault("")
    }

    private fun importCallLog() {
        if (!granted(Manifest.permission.READ_CALL_LOG) || !RelaisNative.isPaired()) return
        runCatching {
            context.contentResolver.query(
                CallLog.Calls.CONTENT_URI,
                arrayOf(CallLog.Calls._ID, CallLog.Calls.NUMBER, CallLog.Calls.TYPE, CallLog.Calls.DATE, CallLog.Calls.DURATION),
                null, null, "${CallLog.Calls.DATE} DESC",
            )?.use { c ->
                var count = 0
                while (c.moveToNext() && count < 50) {
                    val number = c.getString(1).orEmpty()
                    val state = when (c.getInt(2)) {
                        CallLog.Calls.OUTGOING_TYPE -> "outgoing"
                        CallLog.Calls.MISSED_TYPE -> "missed"
                        CallLog.Calls.REJECTED_TYPE, CallLog.Calls.BLOCKED_TYPE -> "rejected"
                        else -> "ended"
                    }
                    val json = JSONObject()
                        .put("callId", "log:${c.getLong(0)}")
                        .put("number", number)
                        .put("contactName", Contacts.name(context, number))
                        .put("state", state)
                        .put("startedMs", c.getLong(3))
                        .put("durationSecs", c.getLong(4))
                    if (!RelaisNative.publish("call", json.toString())) return
                    count++
                }
            }
            prefs.edit().putBoolean(KEY_LOG_IMPORTED, true).apply()
        }
    }

    private companion object {
        const val KEY_LOG_IMPORTED = "call_log_imported"
    }
}
