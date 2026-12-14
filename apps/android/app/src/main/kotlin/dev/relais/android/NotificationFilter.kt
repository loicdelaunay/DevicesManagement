package dev.relais.android

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.service.quicksettings.TileService
import org.json.JSONArray
import org.json.JSONObject
import java.text.Collator
import java.util.Locale

/**
 * Choix des notifications recopiées sur les autres appareils.
 *
 * - un interrupteur général (pause rapide, aussi depuis la tuile des réglages
 *   rapides et la notification du service) ;
 * - un choix par application, avec une valeur par défaut pour les applications
 *   qui n'ont pas été réglées une à une (« tout activer / tout désactiver »
 *   change cette valeur et efface les exceptions).
 */
object NotificationFilter {
    private const val PREFS = "notification_sharing"
    private const val KEY_DEFAULT = "default_enabled"
    private const val KEY_ALLOWED = "allowed"
    private const val KEY_BLOCKED = "blocked"
    private const val KEY_SEEN = "seen"
    private const val LABEL_PREFIX = "label:"

    private fun prefs(context: Context): SharedPreferences =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    // Les ensembles renvoyés par SharedPreferences ne doivent pas être modifiés : copie.
    private fun set(prefs: SharedPreferences, key: String): MutableSet<String> =
        HashSet(prefs.getStringSet(key, emptySet()) ?: emptySet())

    /**
     * Interrupteur général : c'est la fonction de synchronisation « notifications »
     * du cœur (même réglage que Paramètres › Synchronisation).
     */
    @Suppress("UNUSED_PARAMETER")
    fun isEnabled(context: Context): Boolean = RelaisNative.featureEnabled("notifications")

    /** L'application est-elle partagée (indépendamment de l'interrupteur général) ? */
    fun appEnabled(context: Context, pkg: String): Boolean {
        val prefs = prefs(context)
        return when {
            pkg in set(prefs, KEY_BLOCKED) -> false
            pkg in set(prefs, KEY_ALLOWED) -> true
            else -> prefs.getBoolean(KEY_DEFAULT, true)
        }
    }

    /** Une notification de cette application doit-elle être recopiée ? */
    fun allows(context: Context, pkg: String): Boolean = isEnabled(context) && appEnabled(context, pkg)

    /** Retient une application qui a publié une notification (et son nom). */
    fun markSeen(context: Context, pkg: String, label: String) {
        val prefs = prefs(context)
        val seen = set(prefs, KEY_SEEN)
        if (pkg in seen && prefs.getString(LABEL_PREFIX + pkg, null) == label) return
        seen.add(pkg)
        prefs.edit().putStringSet(KEY_SEEN, seen).putString(LABEL_PREFIX + pkg, label).apply()
    }

    /** Le cœur prévient ensuite par « features_changed » ([onFeaturesChanged]). */
    @Suppress("UNUSED_PARAMETER")
    fun setEnabled(context: Context, enabled: Boolean) {
        RelaisNative.setFeature("notifications", enabled)
    }

    /**
     * Fonctions de synchronisation changées (interface, tuile, notification) :
     * notifications republiées ou retirées, surveillances redémarrées.
     */
    fun onFeaturesChanged(context: Context) {
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            RelaisService.instance?.restartMonitors()
            refreshIndicators(context)
        }
        NotificationService.instance?.resync()
    }

    fun toggle(context: Context) = setEnabled(context, !isEnabled(context))

    fun setApp(context: Context, pkg: String, enabled: Boolean) {
        val prefs = prefs(context)
        val allowed = set(prefs, KEY_ALLOWED)
        val blocked = set(prefs, KEY_BLOCKED)
        allowed.remove(pkg)
        blocked.remove(pkg)
        if (enabled != prefs.getBoolean(KEY_DEFAULT, true)) {
            (if (enabled) allowed else blocked).add(pkg)
        }
        prefs.edit().putStringSet(KEY_ALLOWED, allowed).putStringSet(KEY_BLOCKED, blocked).apply()
        NotificationService.instance?.resync(pkg)
    }

    /** « Tout activer » / « Tout désactiver » : y compris les applications installées plus tard. */
    fun setAll(context: Context, enabled: Boolean) {
        prefs(context).edit()
            .putBoolean(KEY_DEFAULT, enabled)
            .putStringSet(KEY_ALLOWED, emptySet())
            .putStringSet(KEY_BLOCKED, emptySet())
            .apply()
        NotificationService.instance?.resync()
    }

    /** Applications proposées : celles du lanceur et celles qui ont déjà publié une notification. */
    private fun knownApps(context: Context): List<Pair<String, String>> {
        val prefs = prefs(context)
        val pm = context.packageManager
        val apps = HashMap<String, String>()
        val launcher = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        runCatching {
            pm.queryIntentActivities(launcher, 0).forEach {
                apps[it.activityInfo.packageName] = it.loadLabel(pm).toString()
            }
        }
        set(prefs, KEY_SEEN).forEach { pkg ->
            if (pkg !in apps) apps[pkg] = prefs.getString(LABEL_PREFIX + pkg, null) ?: pkg
        }
        apps.remove(context.packageName)
        val collator = Collator.getInstance(Locale.FRENCH)
        return apps.entries.map { it.key to it.value }.sortedWith { a, b -> collator.compare(a.second, b.second) }
    }

    /** Réglages pour l'interface : {enabled, apps: [{package, name, enabled}]}. */
    fun json(context: Context): String {
        val apps = JSONArray()
        knownApps(context).forEach { (pkg, name) ->
            apps.put(JSONObject().put("package", pkg).put("name", name).put("enabled", appEnabled(context, pkg)))
        }
        return JSONObject().put("enabled", isEnabled(context)).put("apps", apps).toString()
    }

    /** Met à jour la tuile des réglages rapides et la notification du service. */
    private fun refreshIndicators(context: Context) {
        runCatching {
            TileService.requestListeningState(context, ComponentName(context, SharingTileService::class.java))
        }
        RelaisService.instance?.refreshNotification()
    }
}
