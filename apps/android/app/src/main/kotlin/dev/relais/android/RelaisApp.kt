package dev.relais.android

import android.app.AlarmManager
import android.app.Application
import android.app.PendingIntent
import android.content.Intent
import android.os.Process
import java.io.File

class RelaisApp : Application() {
    override fun onCreate() {
        super.onCreate()
        instance = this
        Notifications.createChannels(this)
        val dir = File(filesDir, "relais").apply { mkdirs() }
        // Initialise le cœur Rust (et le client si l'appareil est appairé) dès le
        // démarrage du processus, quel que soit le composant qui l'a lancé.
        RelaisNative.nativeInit(dir.absolutePath)
        Files.configure(this)
    }

    /** Relance le processus (interface Slint recréée dans un processus déjà initialisé). */
    fun restartProcess() {
        val intent = Intent(this, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
        val pending = PendingIntent.getActivity(
            this, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_CANCEL_CURRENT,
        )
        getSystemService(AlarmManager::class.java)
            .set(AlarmManager.RTC, System.currentTimeMillis() + 300, pending)
        Process.killProcess(Process.myPid())
    }

    companion object {
        lateinit var instance: RelaisApp
            private set
    }
}
