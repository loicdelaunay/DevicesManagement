package dev.relais.android

import android.app.DownloadManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.graphics.drawable.Icon
import android.provider.Settings

/** Canaux et notifications propres à Relais. */
object Notifications {
    const val CHANNEL_SERVICE = "service"
    const val CHANNEL_ALERTS = "alerts"
    const val CHANNEL_TRANSFERS = "transfers"
    const val ID_SERVICE = 1
    const val ID_RING = 2
    private const val ID_SCREEN_REQUEST = 3
    private const val ID_REMOTE_CONTROL = 4
    private const val ID_TRANSFER = 5
    private const val ID_UPDATE = 6

    fun createChannels(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_SERVICE,
                context.getString(R.string.channel_service),
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = context.getString(R.string.channel_service_description)
                setShowBadge(false)
            },
        )
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_ALERTS,
                context.getString(R.string.channel_alerts),
                NotificationManager.IMPORTANCE_HIGH,
            ),
        )
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_TRANSFERS,
                context.getString(R.string.channel_transfers),
                NotificationManager.IMPORTANCE_DEFAULT,
            ),
        )
    }

    private fun manager(context: Context) = context.getSystemService(NotificationManager::class.java)

    private fun notify(context: Context, id: Int, notification: Notification) {
        runCatching { manager(context).notify(id, notification) }
    }

    private fun openApp(context: Context): PendingIntent = PendingIntent.getActivity(
        context,
        0,
        Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        PendingIntent.FLAG_IMMUTABLE,
    )

    private fun broadcast(context: Context, action: String, requestCode: Int, session: String? = null): PendingIntent =
        PendingIntent.getBroadcast(
            context,
            requestCode,
            Intent(context, ActionReceiver::class.java).setAction(action).apply {
                session?.let { putExtra(ActionReceiver.EXTRA_SESSION, it) }
            },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

    private fun action(context: Context, title: Int, intent: PendingIntent): Notification.Action =
        Notification.Action.Builder(Icon.createWithResource(context, R.drawable.ic_notification), context.getString(title), intent)
            .build()

    fun stateText(context: Context, state: String): String = context.getString(
        when (state) {
            "connected" -> R.string.state_connected
            "connecting" -> R.string.state_connecting
            "revoked" -> R.string.state_revoked
            else -> R.string.state_offline
        },
    )

    /**
     * Notification permanente du service (obligatoire pour un service au premier
     * plan), avec les raccourcis : pause du partage des notifications, arrêt du
     * partage d'écran.
     */
    fun service(context: Context, state: String): Notification {
        val sharing = NotificationFilter.isEnabled(context)
        val viewer = ScreenShare.viewer
        val text = when {
            viewer != null -> context.getString(
                if (ScreenShare.direct) R.string.screen_sharing_direct else R.string.screen_sharing_relayed,
                viewer,
            )
            !sharing -> context.getString(R.string.state_with_pause, stateText(context, state))
            else -> stateText(context, state)
        }
        val builder = Notification.Builder(context, CHANNEL_SERVICE)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(text)
            .setContentIntent(openApp(context))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
        if (viewer != null) {
            builder.addAction(action(context, R.string.screen_stop, broadcast(context, ActionReceiver.ACTION_STOP_SCREEN, 2)))
        }
        builder.addAction(
            action(
                context,
                if (sharing) R.string.sharing_pause else R.string.sharing_resume,
                broadcast(context, ActionReceiver.ACTION_TOGGLE_SHARING, 1),
            ),
        )
        return builder.build()
    }

    fun ring(context: Context): Notification =
        Notification.Builder(context, CHANNEL_ALERTS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(R.string.ring_title))
            .setContentText(context.getString(R.string.ring_text))
            .setContentIntent(openApp(context))
            .setAutoCancel(true)
            .setCategory(Notification.CATEGORY_ALARM)
            .build()

    /** Un ordinateur demande l'écran : toucher la notification pour accepter. */
    fun screenRequest(context: Context, request: ScreenShare.Request) {
        val accept = PendingIntent.getActivity(
            context,
            3,
            ScreenCaptureActivity.intent(context, request.sessionId),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val notification = Notification.Builder(context, CHANNEL_ALERTS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(R.string.screen_request_title))
            .setContentText(context.getString(R.string.screen_request_text, request.from))
            .setContentIntent(accept)
            .setAutoCancel(true)
            .setTimeoutAfter(60_000)
            .setCategory(Notification.CATEGORY_CALL)
            .addAction(action(context, R.string.screen_allow, accept))
            .addAction(
                action(context, R.string.screen_deny, broadcast(context, ActionReceiver.ACTION_DENY_SCREEN, 4, request.sessionId)),
            )
            .build()
        notify(context, ID_SCREEN_REQUEST, notification)
    }

    fun cancelScreenRequest(context: Context) {
        manager(context).cancel(ID_SCREEN_REQUEST)
    }

    /** Gestes reçus alors que le service d'accessibilité est désactivé. */
    fun remoteControlDisabled(context: Context) {
        val settings = PendingIntent.getActivity(
            context,
            5,
            Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = Notification.Builder(context, CHANNEL_ALERTS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(R.string.remote_disabled_title))
            .setContentText(context.getString(R.string.remote_disabled_text))
            .setStyle(Notification.BigTextStyle().bigText(context.getString(R.string.remote_disabled_text)))
            .setContentIntent(settings)
            .setAutoCancel(true)
            .build()
        notify(context, ID_REMOTE_CONTROL, notification)
    }

    private fun downloads(context: Context): PendingIntent = PendingIntent.getActivity(
        context,
        6,
        Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        PendingIntent.FLAG_IMMUTABLE,
    )

    /** Mise à jour de Relais impossible (raison affichée). */
    fun updateFailed(context: Context, reason: String) {
        val notification = Notification.Builder(context, CHANNEL_ALERTS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(R.string.update_failed_title))
            .setContentText(reason)
            .setStyle(Notification.BigTextStyle().bigText(reason))
            .setContentIntent(openApp(context))
            .setAutoCancel(true)
            .build()
        notify(context, ID_UPDATE, notification)
    }

    /** Fichier reçu d'un ordinateur. */
    fun fileReceived(context: Context, name: String, from: String) {
        val notification = Notification.Builder(context, CHANNEL_TRANSFERS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(R.string.file_received_title, from))
            .setContentText(name)
            .setContentIntent(downloads(context))
            .setAutoCancel(true)
            .build()
        notify(context, ID_TRANSFER + (name.hashCode() and 0xffff), notification)
    }

    /** Envoi de fichiers partagés depuis une autre application. */
    fun transferStarted(context: Context, to: String, count: Int) {
        val notification = Notification.Builder(context, CHANNEL_TRANSFERS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.resources.getQuantityString(R.plurals.share_sending_files, count, count, to))
            .setProgress(0, 0, true)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .build()
        notify(context, ID_TRANSFER, notification)
    }

    fun transferDone(context: Context, to: String, sent: Int, error: String?) {
        val title = if (error == null) {
            context.resources.getQuantityString(R.plurals.share_sent_files, sent, sent, to)
        } else {
            context.getString(R.string.share_failed, to)
        }
        val notification = Notification.Builder(context, CHANNEL_TRANSFERS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setContentText(error.orEmpty())
            .setAutoCancel(true)
            .build()
        notify(context, ID_TRANSFER, notification)
    }
}
