package dev.relais.android

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.BatteryManager
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.StatFs
import org.json.JSONObject

/** Envoie l'état du téléphone (batterie, réseau, stockage) aux autres appareils. */
class DeviceStatusReporter(private val context: Context) {
    private val handler = Handler(Looper.getMainLooper())
    private var lastBattery = -1
    private var lastCharging = false
    private val periodic = object : Runnable {
        override fun run() {
            reportNow()
            handler.postDelayed(this, PERIOD_MS)
        }
    }
    private val batteryReceiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, intent: Intent) {
            val level = batteryPercent(intent)
            val charging = isCharging(intent)
            if (level != lastBattery || charging != lastCharging) reportNow(intent)
        }
    }

    fun start() {
        context.registerReceiver(batteryReceiver, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        handler.post(periodic)
    }

    fun stop() {
        handler.removeCallbacks(periodic)
        runCatching { context.unregisterReceiver(batteryReceiver) }
    }

    private fun batteryPercent(intent: Intent?): Int {
        val level = intent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = intent?.getIntExtra(BatteryManager.EXTRA_SCALE, -1) ?: -1
        return if (level >= 0 && scale > 0) level * 100 / scale else -1
    }

    private fun isCharging(intent: Intent?): Boolean {
        val status = intent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        return status == BatteryManager.BATTERY_STATUS_CHARGING || status == BatteryManager.BATTERY_STATUS_FULL
    }

    private fun network(): String {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        val caps = cm.getNetworkCapabilities(cm.activeNetwork) ?: return ""
        return when {
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
            else -> ""
        }
    }

    fun reportNow(batteryIntent: Intent? = null) {
        val intent = batteryIntent ?: context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        lastBattery = batteryPercent(intent)
        lastCharging = isCharging(intent)
        val stat = StatFs(Environment.getDataDirectory().path)
        val json = JSONObject()
            .put("charging", lastCharging)
            .put("network", network())
            .put("storageTotal", stat.totalBytes)
            .put("storageFree", stat.availableBytes)
        if (lastBattery >= 0) json.put("battery", lastBattery)
        RelaisNative.updateStatus(json.toString())
    }

    private companion object {
        const val PERIOD_MS = 5 * 60 * 1000L
    }
}
