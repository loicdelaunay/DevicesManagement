package dev.relais.android

import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.IBinder
import android.util.Log

/**
 * Service au premier plan (type remoteMessaging) : garde le processus et la
 * connexion au serveur actifs, et fait tourner la synchronisation des SMS,
 * des appels et de l'état du téléphone.
 */
class RelaisService : Service() {
    private var smsSync: SmsSync? = null
    private var callMonitor: CallMonitor? = null
    private var statusReporter: DeviceStatusReporter? = null
    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            RelaisNative.wake()
        }
    }

    override fun onCreate() {
        super.onCreate()
        instance = this
        val notification = Notifications.service(this, RelaisNative.connectionState())
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(Notifications.ID_SERVICE, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING)
        } else {
            startForeground(Notifications.ID_SERVICE, notification)
        }
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(networkCallback)
        startMonitors()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_STICKY

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        stopMonitors()
        runCatching { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(networkCallback) }
        instance = null
        super.onDestroy()
    }

    private fun startMonitors() {
        smsSync = SmsSync(this).also { it.start() }
        callMonitor = CallMonitor(this).also { it.start() }
        statusReporter = DeviceStatusReporter(this).also { it.start() }
    }

    private fun stopMonitors() {
        smsSync?.stop()
        callMonitor?.stop()
        statusReporter?.stop()
        smsSync = null
        callMonitor = null
        statusReporter = null
    }

    /** Après l'octroi d'autorisations : relance la lecture des SMS et des appels. */
    fun restartMonitors() {
        stopMonitors()
        startMonitors()
    }

    fun onConnectionChanged(state: String) {
        getSystemService(NotificationManager::class.java)
            .notify(Notifications.ID_SERVICE, Notifications.service(this, state))
        if (state == "connected") statusReporter?.reportNow()
    }

    companion object {
        @Volatile
        var instance: RelaisService? = null
            private set

        fun start(context: Context) {
            try {
                context.startForegroundService(Intent(context, RelaisService::class.java))
            } catch (e: Exception) {
                // Démarrage interdit depuis l'arrière-plan : il se fera à la prochaine ouverture.
                Log.w("Relais", "service non démarré : ${e.message}")
            }
        }
    }
}
