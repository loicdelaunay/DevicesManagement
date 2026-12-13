package dev.relais.android

import android.app.Notification
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import org.json.JSONArray
import org.json.JSONObject

/**
 * Recopie les notifications des autres applications vers les ordinateurs,
 * selon les choix de [NotificationFilter].
 */
class NotificationService : NotificationListenerService() {
    override fun onListenerConnected() {
        instance = this
        RelaisService.start(this)
        resync()
    }

    override fun onListenerDisconnected() {
        if (instance === this) instance = null
    }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        if (!shouldForward(sbn)) return
        NotificationFilter.markSeen(this, sbn.packageName, appName(sbn.packageName))
        if (NotificationFilter.allows(this, sbn.packageName)) publish(sbn)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        if (!shouldForward(sbn) || !NotificationFilter.allows(this, sbn.packageName)) return
        publishRemoved(sbn)
    }

    /**
     * Après un changement de réglage : republie les notifications désormais
     * partagées et retire des autres appareils celles qui ne le sont plus.
     * `pkg` limite la mise à jour à une application. Les notifications
     * republiées sont silencieuses : pas de nouvelle alerte sur les ordinateurs.
     */
    fun resync(pkg: String? = null) {
        val active = runCatching { activeNotifications?.toList() }.getOrNull() ?: return
        active.filter { shouldForward(it) && (pkg == null || it.packageName == pkg) }.forEach {
            if (NotificationFilter.allows(this, it.packageName)) publish(it, silent = true) else publishRemoved(it)
        }
    }

    private fun shouldForward(sbn: StatusBarNotification): Boolean {
        val n = sbn.notification
        return sbn.packageName != packageName &&
            !sbn.isOngoing &&
            n.flags and Notification.FLAG_GROUP_SUMMARY == 0 &&
            n.category != Notification.CATEGORY_PROGRESS
    }

    private fun appName(pkg: String): String = runCatching {
        packageManager.getApplicationLabel(packageManager.getApplicationInfo(pkg, 0)).toString()
    }.getOrDefault(pkg)

    private fun publishRemoved(sbn: StatusBarNotification) {
        RelaisNative.publish("notification_removed", JSONObject().put("key", sbn.key).toString())
    }

    private fun publish(sbn: StatusBarNotification, silent: Boolean = false) {
        val n = sbn.notification
        val extras = n.extras
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty()
        val text = (extras.getCharSequence(Notification.EXTRA_BIG_TEXT)
            ?: extras.getCharSequence(Notification.EXTRA_TEXT))?.toString().orEmpty()
        if (title.isEmpty() && text.isEmpty()) return
        val actions = JSONArray()
        n.actions?.forEachIndexed { index, action ->
            actions.put(
                JSONObject()
                    .put("id", index.toString())
                    .put("title", action.title?.toString().orEmpty())
                    .put("isReply", action.remoteInputs?.any { it.allowFreeFormInput } == true),
            )
        }
        val json = JSONObject()
            .put("key", sbn.key)
            .put("package", sbn.packageName)
            .put("appName", appName(sbn.packageName))
            .put("title", title)
            .put("text", text)
            .put("postedMs", sbn.postTime)
            .put("actions", actions)
            .put("ongoing", false)
            .put("silent", silent || (n.flags and Notification.FLAG_ONLY_ALERT_ONCE != 0 && sbn.isClearable.not()))
        RelaisNative.publish("notification_posted", json.toString())
    }

    /** Notification active par clé (pour les actions demandées par un ordinateur). */
    fun find(key: String): StatusBarNotification? = runCatching {
        activeNotifications?.firstOrNull { it.key == key }
    }.getOrNull()

    companion object {
        @Volatile
        var instance: NotificationService? = null
            private set
    }
}
