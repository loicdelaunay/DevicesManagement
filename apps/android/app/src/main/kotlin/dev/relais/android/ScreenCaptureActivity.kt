package dev.relais.android

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.os.Bundle

/**
 * Accord de l'utilisateur pour un partage d'écran : confirmation (quel appareil
 * demande l'écran), puis demande de capture d'Android.
 */
class ScreenCaptureActivity : Activity() {
    private lateinit var sessionId: String

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        sessionId = intent.getStringExtra(EXTRA_SESSION).orEmpty()
        val request = ScreenShare.pending
        if (request == null || request.sessionId != sessionId) {
            finish()
            return
        }
        if (savedInstanceState != null) return // demande Android déjà affichée
        AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Light_Dialog_Alert)
            .setTitle(R.string.screen_request_title)
            .setMessage(getString(R.string.screen_request_text, request.from))
            .setPositiveButton(R.string.screen_allow) { _, _ ->
                val manager = getSystemService(MediaProjectionManager::class.java)
                @Suppress("DEPRECATION")
                startActivityForResult(manager.createScreenCaptureIntent(), REQUEST_CAPTURE)
            }
            .setNegativeButton(R.string.screen_deny) { _, _ -> refuse() }
            .setOnCancelListener { refuse() }
            .show()
    }

    private fun refuse() {
        ScreenShare.deny(this, sessionId, getString(R.string.screen_denied))
        finish()
    }

    @Deprecated("API système")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION")
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != REQUEST_CAPTURE) return
        if (resultCode == RESULT_OK && data != null) {
            ScreenShare.onConsent(this, sessionId, resultCode, data)
        } else {
            ScreenShare.deny(this, sessionId, getString(R.string.screen_denied))
        }
        finish()
    }

    companion object {
        private const val EXTRA_SESSION = "session"
        private const val REQUEST_CAPTURE = 1

        fun intent(context: Context, sessionId: String): Intent =
            Intent(context, ScreenCaptureActivity::class.java)
                .putExtra(EXTRA_SESSION, sessionId)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}
