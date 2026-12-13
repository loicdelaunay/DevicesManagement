package dev.relais.android

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Handler
import android.os.Looper
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Presse-papiers du téléphone. Android ne laisse lire le presse-papiers qu'à
 * l'application au premier plan : la lecture sert au bouton « Envoyer » de
 * l'interface ; l'écriture (texte copié sur un ordinateur) marche toujours.
 */
object Clipboard {
    private val main = Handler(Looper.getMainLooper())

    private fun manager(context: Context): ClipboardManager =
        context.getSystemService(ClipboardManager::class.java)

    /** Texte actuel (vide si indisponible). Appelable depuis n'importe quel fil. */
    fun read(context: Context): String {
        if (Looper.myLooper() == Looper.getMainLooper()) return readNow(context)
        var text = ""
        val done = CountDownLatch(1)
        main.post {
            text = readNow(context)
            done.countDown()
        }
        done.await(2, TimeUnit.SECONDS)
        return text
    }

    private fun readNow(context: Context): String = runCatching {
        manager(context).primaryClip?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)?.coerceToText(context)?.toString()
    }.getOrNull().orEmpty()

    /** Copie un texte reçu d'un autre appareil. */
    fun set(context: Context, text: String) {
        main.post {
            manager(context).setPrimaryClip(ClipData.newPlainText(context.getString(R.string.app_name), text))
        }
    }
}
