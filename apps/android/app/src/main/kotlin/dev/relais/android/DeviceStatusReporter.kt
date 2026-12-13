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

/**
 * Envoie l'état du téléphone (batterie, réseau, stockage) aux autres appareils,
 * seulement quand il change : un pour cent de batterie, la charge, le type de
 * réseau, ou au moins 1 % du stockage. La vérification périodique ne réveille
 * pas le téléphone (minuterie suspendue en veille) et n'envoie rien sans changement.
 */
class DeviceStatusReporter(private val context: Context) {
    private val handler = Handler(Looper.getMainLooper())
    private var lastBattery = -1
    private var lastCharging = false
    private var lastNetwork = ""
    private var lastStorageFree = -1L
    private val periodic = object : Runnable {
        override fun run() {
            reportIfChanged()
            handler.postDelayed(this, PERIOD_MS)
        }
    }
    // Événements rares seulement (ACTION_BATTERY_CHANGED réveillerait l'application
    // à chaque variation de température ou de tension).
    private val powerReceiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, intent: Intent) {
            reportIfChanged()
        }
    }

    fun start() {
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_POWER_CONNECTED)
            addAction(Intent.ACTION_POWER_DISCONNECTED)
            addAction(Intent.ACTION_BATTERY_LOW)
            addAction(Intent.ACTION_BATTERY_OKAY)
            addAction(Intent.ACTION_SCREEN_ON)
        }
        context.registerReceiver(powerReceiver, filter)
        reportNow()
        handler.postDelayed(periodic, PERIOD_MS)
    }

    fun stop() {
        handler.removeCallbacks(periodic)
        runCatching { context.unregisterReceiver(powerReceiver) }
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

    /**
     * Envoie l'état s'il a nettement changé : charge branchée ou non, 5 points de
     * batterie (1 point sous 20 %), type de réseau, 1 % du stockage.
     */
    fun reportIfChanged() {
        val battery = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = batteryPercent(battery)
        val delta = kotlin.math.abs(level - lastBattery)
        val batteryMoved = isCharging(battery) != lastCharging || delta >= 5 || (level <= 20 && delta >= 1)
        val stat = StatFs(Environment.getDataDirectory().path)
        val storageMoved = lastStorageFree < 0 ||
            kotlin.math.abs(stat.availableBytes - lastStorageFree) >= stat.totalBytes / 100
        if (batteryMoved || network() != lastNetwork || storageMoved) reportNow(battery)
    }

    fun reportNow(batteryIntent: Intent? = null) {
        val intent = batteryIntent ?: context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        lastBattery = batteryPercent(intent)
        lastCharging = isCharging(intent)
        lastNetwork = network()
        val stat = StatFs(Environment.getDataDirectory().path)
        lastStorageFree = stat.availableBytes
        val json = JSONObject()
            .put("charging", lastCharging)
            .put("network", lastNetwork)
            .put("storageTotal", stat.totalBytes)
            .put("storageFree", stat.availableBytes)
        if (lastBattery >= 0) json.put("battery", lastBattery)
        RelaisNative.updateStatus(json.toString())
    }

    private companion object {
        const val PERIOD_MS = 10 * 60 * 1000L
    }
}
