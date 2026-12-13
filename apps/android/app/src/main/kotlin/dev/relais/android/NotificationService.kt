package dev.relais.android

import android.app.Notification
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import org.json.JSONArray
import org.json.JSONObject

/** Recopie les notifications des autres applications vers les ordinateurs. */
class NotificationService : NotificationListenerService() {
    override fun onListenerConnected() {
        instance = this
        RelaisService.start(this)
        runCatching { activeNotifications?.forEach { publish(it) } }
    }

    override fun onListenerDisconnected() {
        if (instance === this) instance = null
    }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        publish(sbn)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        if (!shouldForward(sbn)) return
        RelaisNative.publish("notification_removed", JSONObject().put("key", sbn.key).toString())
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

    private fun publish(sbn: StatusBarNotification) {
        if (!shouldForward(sbn)) return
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
            .put("silent", n.flags and Notification.FLAG_ONLY_ALERT_ONCE != 0 && sbn.isClearable.not())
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
