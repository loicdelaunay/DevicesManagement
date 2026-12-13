package dev.relais.android

import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.widget.Toast
import kotlin.concurrent.thread

/** Ouvre un lien relais://pair?… (QR code ou lien partagé) et appaire le téléphone. */
class LinkActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val link = intent?.data?.toString()
        if (link == null) {
            finish()
            return
        }
        if (RelaisNative.isPaired()) {
            Toast.makeText(this, getString(R.string.already_paired), Toast.LENGTH_LONG).show()
            openMain()
            return
        }
        Toast.makeText(this, getString(R.string.pairing_in_progress), Toast.LENGTH_SHORT).show()
        val name = "${Build.MANUFACTURER.replaceFirstChar { it.uppercase() }} ${Build.MODEL}"
        thread(name = "relais-pair") {
            val reply = RelaisNative.pair(link, name)
            runOnUiThread {
                if (reply.startsWith("OK:")) {
                    Toast.makeText(
                        this, getString(R.string.paired_with_code, reply.removePrefix("OK:")), Toast.LENGTH_LONG,
                    ).show()
                    RelaisService.start(this)
                    // L'interface (si elle tournait sur l'écran d'appairage) est relancée.
                    if (MainActivity.current != null) RelaisApp.instance.restartProcess() else openMain()
                } else {
                    Toast.makeText(
                        this, getString(R.string.pairing_failed, reply.removePrefix("ERR:")), Toast.LENGTH_LONG,
                    ).show()
                    finish()
                }
            }
        }
    }

    private fun openMain() {
        startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        finish()
    }
}
