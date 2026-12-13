package dev.relais.android

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Intent
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONObject

/**
 * Service d'accessibilité : rejoue sur le téléphone les gestes et la saisie
 * envoyés par l'ordinateur pendant un partage d'écran. Il n'agit que pendant
 * une session acceptée sur le téléphone et ne lit pas le contenu des écrans.
 */
class RemoteControlService : AccessibilityService() {
    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onUnbind(intent: Intent?): Boolean {
        if (instance === this) instance = null
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}

    override fun onInterrupt() {}

    /** Geste ou saisie au format produit par le cœur Rust (coordonnées normalisées). */
    fun perform(input: JSONObject) {
        when (input.optString("type")) {
            "tap" -> gesture(stroke(input.getDouble("x"), input.getDouble("y")), 60)
            "long_press" -> gesture(stroke(input.getDouble("x"), input.getDouble("y")), 800)
            "swipe" -> gesture(
                stroke(input.getDouble("x1"), input.getDouble("y1"), input.getDouble("x2"), input.getDouble("y2")),
                input.optLong("durationMs", 250).coerceIn(50, 3000),
            )
            "global" -> globalAction(input.optString("action"))
            "text" -> typeText(input.optString("text"))
        }
    }

    /** Taille réelle de l'écran (l'image partagée le couvre en entier). */
    private fun screenSize(): Pair<Float, Float> {
        val wm = getSystemService(WindowManager::class.java)
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bounds = wm.maximumWindowMetrics.bounds
            bounds.width().toFloat() to bounds.height().toFloat()
        } else {
            val size = android.graphics.Point()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealSize(size)
            size.x.toFloat() to size.y.toFloat()
        }
    }

    private fun stroke(x: Double, y: Double, x2: Double = x, y2: Double = y): Path {
        val (w, h) = screenSize()
        fun px(v: Double, max: Float) = (v.coerceIn(0.0, 1.0) * (max - 1)).toFloat()
        return Path().apply {
            moveTo(px(x, w), px(y, h))
            lineTo(px(x2, w), px(y2, h))
        }
    }

    private fun gesture(path: Path, durationMs: Long) {
        val description = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, durationMs))
            .build()
        dispatchGesture(description, null, null)
    }

    private fun globalAction(action: String) {
        val id = when (action) {
            "back" -> GLOBAL_ACTION_BACK
            "home" -> GLOBAL_ACTION_HOME
            "recents" -> GLOBAL_ACTION_RECENTS
            "notifications" -> GLOBAL_ACTION_NOTIFICATIONS
            "lock_screen" -> GLOBAL_ACTION_LOCK_SCREEN
            else -> return
        }
        performGlobalAction(id)
    }

    /** Ajoute le texte au champ qui a le focus. */
    private fun typeText(text: String) {
        if (text.isEmpty()) return
        val node = findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: return
        if (text == "\n") {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                node.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id)
            }
            return
        }
        val current = if (node.isShowingHintText) "" else node.text?.toString().orEmpty()
        val value = current + text
        node.performAction(
            AccessibilityNodeInfo.ACTION_SET_TEXT,
            Bundle().apply { putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, value) },
        )
        node.performAction(
            AccessibilityNodeInfo.ACTION_SET_SELECTION,
            Bundle().apply {
                putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, value.length)
                putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, value.length)
            },
        )
    }

    companion object {
        @Volatile
        var instance: RemoteControlService? = null
            private set
    }
}
