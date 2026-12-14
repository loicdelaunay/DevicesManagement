package dev.relais.android

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Boutons des notifications de Relais. */
class ActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            ACTION_TOGGLE_SHARING -> NotificationFilter.toggle(context)
            ACTION_STOP_SCREEN -> ScreenShare.stopByUser(context)
            ACTION_INSTALL_STATUS -> Updater.onStatus(context, intent)
            ACTION_DENY_SCREEN -> intent.getStringExtra(EXTRA_SESSION)?.let {
                ScreenShare.deny(context, it, context.getString(R.string.screen_denied))
            }
        }
    }

    companion object {
        const val ACTION_TOGGLE_SHARING = "dev.relais.android.TOGGLE_SHARING"
        const val ACTION_STOP_SCREEN = "dev.relais.android.STOP_SCREEN"
        const val ACTION_DENY_SCREEN = "dev.relais.android.DENY_SCREEN"
        const val ACTION_INSTALL_STATUS = "dev.relais.android.INSTALL_STATUS"
        const val EXTRA_SESSION = "session"
    }
}
