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
    private val mainHandler = android.os.Handler(android.os.Looper.getMainLooper())
    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            RelaisNative.wake()
            statusReporter?.let { reporter -> mainHandler.post { reporter.reportIfChanged() } }
        }
    }

    /** Partage d'écran en cours (type de service « projection » en plus). */
    @Volatile
    private var projecting = false

    override fun onCreate() {
        super.onCreate()
        instance = this
        enterForeground()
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

    /** Seules les fonctions de synchronisation actives sont surveillées. */
    private fun startMonitors() {
        if (RelaisNative.featureEnabled("messages")) smsSync = SmsSync(this).also { it.start() }
        if (RelaisNative.featureEnabled("calls")) callMonitor = CallMonitor(this).also { it.start() }
        if (RelaisNative.featureEnabled("status")) statusReporter = DeviceStatusReporter(this).also { it.start() }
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

    private fun enterForeground() {
        val notification = Notifications.service(this, RelaisNative.connectionState())
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING
            if (projecting) types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
            startForeground(Notifications.ID_SERVICE, notification, types)
        } else {
            startForeground(Notifications.ID_SERVICE, notification)
        }
    }

    /**
     * Ajoute ou retire le type « projection » du service au premier plan, exigé
     * par Android pendant une capture d'écran. Renvoie `false` en cas de refus.
     */
    fun setProjecting(enabled: Boolean): Boolean {
        projecting = enabled
        return try {
            enterForeground()
            true
        } catch (e: Exception) {
            Log.w("Relais", "service de projection : ${e.message}")
            projecting = false
            runCatching { enterForeground() }
            false
        }
    }

    /** Met à jour la notification permanente (état, pause du partage, écran partagé). */
    fun refreshNotification() {
        getSystemService(NotificationManager::class.java)
            .notify(Notifications.ID_SERVICE, Notifications.service(this, RelaisNative.connectionState()))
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
