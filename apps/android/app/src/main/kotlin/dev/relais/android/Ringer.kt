package dev.relais.android

import android.app.NotificationManager
import android.content.Context
import android.media.AudioAttributes
import android.media.Ringtone
import android.media.RingtoneManager
import android.os.Handler
import android.os.Looper
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager

/** « Faire sonner » : sonnerie et vibration pendant 15 secondes, même en silencieux. */
object Ringer {
    private var ringtone: Ringtone? = null
    private val handler = Handler(Looper.getMainLooper())

    fun ring(context: Context) {
        handler.post {
            stop()
            val uri = RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE)
                ?: RingtoneManager.getDefaultUri(RingtoneManager.TYPE_ALARM)
            ringtone = RingtoneManager.getRingtone(context, uri)?.apply {
                audioAttributes = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_ALARM)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                    .build()
                isLooping = true
                play()
            }
            runCatching {
                vibrator(context).vibrate(VibrationEffect.createWaveform(longArrayOf(0, 800, 400), 0))
            }
            context.getSystemService(NotificationManager::class.java)
                .notify(Notifications.ID_RING, Notifications.ring(context))
            handler.postDelayed({ stop(context) }, 15_000)
        }
    }

    private fun stop(context: Context? = null) {
        ringtone?.stop()
        ringtone = null
        context?.let { runCatching { vibrator(it).cancel() } }
    }

    private fun vibrator(context: Context): Vibrator =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            context.getSystemService(VibratorManager::class.java).defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            context.getSystemService(Vibrator::class.java)
        }
}
