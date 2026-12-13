package dev.relais.android

import android.Manifest
import android.app.NotificationManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import org.json.JSONArray
import org.json.JSONObject

/** Autorisations nécessaires, affichées dans les paramètres de l'interface. */
object Permissions {
    private class Group(val id: String, val title: Int, val description: Int, val permissions: List<String>)

    private val runtimeGroups = buildList {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            add(Group("post_notifications", R.string.perm_post_title, R.string.perm_post_text, listOf(Manifest.permission.POST_NOTIFICATIONS)))
        }
        add(
            Group(
                "sms", R.string.perm_sms_title, R.string.perm_sms_text,
                listOf(Manifest.permission.READ_SMS, Manifest.permission.RECEIVE_SMS, Manifest.permission.SEND_SMS),
            ),
        )
        add(
            Group(
                "calls", R.string.perm_calls_title, R.string.perm_calls_text,
                listOf(
                    Manifest.permission.READ_PHONE_STATE, Manifest.permission.READ_CALL_LOG,
                    Manifest.permission.CALL_PHONE, Manifest.permission.ANSWER_PHONE_CALLS,
                ),
            ),
        )
        add(Group("contacts", R.string.perm_contacts_title, R.string.perm_contacts_text, listOf(Manifest.permission.READ_CONTACTS)))
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            @Suppress("DEPRECATION")
            add(
                Group(
                    "files", R.string.perm_files_title, R.string.perm_files_text,
                    listOf(Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.WRITE_EXTERNAL_STORAGE),
                ),
            )
        }
    }

    private fun granted(context: Context, group: Group) =
        group.permissions.all { context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED }

    private fun notificationAccess(context: Context): Boolean =
        context.getSystemService(NotificationManager::class.java)
            .isNotificationListenerAccessGranted(ComponentName(context, NotificationService::class.java))

    /** Service d'accessibilité de Relais activé (contrôle à distance) ? */
    private fun remoteControl(context: Context): Boolean {
        val enabled = Settings.Secure.getString(context.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES)
            ?: return false
        val component = ComponentName(context, RemoteControlService::class.java)
        return enabled.split(':').any {
            ComponentName.unflattenFromString(it) == component
        }
    }

    private fun batteryUnrestricted(context: Context): Boolean =
        context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName)

    fun statusJson(context: Context): String {
        val list = JSONArray()
        fun item(id: String, title: Int, text: Int, ok: Boolean) {
            list.put(
                JSONObject().put("id", id).put("title", context.getString(title))
                    .put("description", context.getString(text)).put("granted", ok),
            )
        }
        item("notification_access", R.string.perm_listener_title, R.string.perm_listener_text, notificationAccess(context))
        runtimeGroups.forEach { item(it.id, it.title, it.description, granted(context, it)) }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            item("files", R.string.perm_files_title, R.string.perm_files_text, Files.hasStorageAccess(context))
        }
        item("remote_control", R.string.perm_remote_title, R.string.perm_remote_text, remoteControl(context))
        item("battery", R.string.perm_battery_title, R.string.perm_battery_text, batteryUnrestricted(context))
        return list.toString()
    }

    fun request(context: Context, id: String) {
        when (id) {
            "notification_access" -> open(context, Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
            "remote_control" -> open(context, Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            "files" -> if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                open(
                    context,
                    Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:${context.packageName}")),
                )
            } else {
                requestRuntime(context, id)
            }
            "battery" -> open(
                context,
                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${context.packageName}")),
            )
            else -> requestRuntime(context, id)
        }
    }

    private fun requestRuntime(context: Context, id: String) {
        val group = runtimeGroups.firstOrNull { it.id == id } ?: return
        val activity = MainActivity.current
        val prefs = context.getSharedPreferences("relais", Context.MODE_PRIVATE)
        val askedBefore = prefs.getBoolean("asked_$id", false)
        val canAsk = activity != null &&
            (!askedBefore || group.permissions.any { activity.shouldShowRequestPermissionRationale(it) })
        if (canAsk) {
            prefs.edit().putBoolean("asked_$id", true).apply()
            activity!!.runOnUiThread { activity.requestPermissions(group.permissions.toTypedArray(), 1) }
        } else {
            // Refus définitif : seuls les réglages de l'application permettent de revenir dessus.
            open(context, Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${context.packageName}")))
        }
    }

    /** Au premier lancement, demande l'autorisation d'afficher des notifications (Android 13+). */
    fun requestNotificationsOnce(activity: MainActivity) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val prefs = activity.getSharedPreferences("relais", Context.MODE_PRIVATE)
        if (prefs.getBoolean("asked_post_notifications", false)) return
        prefs.edit().putBoolean("asked_post_notifications", true).apply()
        activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 2)
    }

    private fun open(context: Context, intent: Intent) {
        runCatching { context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
    }
}
