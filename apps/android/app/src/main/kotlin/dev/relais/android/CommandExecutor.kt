package dev.relais.android

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.RemoteInput
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.telecom.TelecomManager
import android.telephony.SmsManager
import android.telephony.SubscriptionManager
import android.util.Log
import org.json.JSONObject
import java.util.concurrent.Executors

/** Exécute les commandes envoyées par les ordinateurs et renvoie le résultat. */
object CommandExecutor {
    private val executor = Executors.newSingleThreadExecutor { r -> Thread(r, "relais-commands") }

    fun execute(context: Context, id: String, kind: String, json: String) {
        executor.execute {
            val error = try {
                val args = JSONObject(json)
                when (kind) {
                    "send_sms" -> sendSms(context, args)
                    "dismiss_notification" -> dismiss(args)
                    "notification_action" -> notificationAction(args)
                    "reply_notification" -> reply(context, args)
                    "call_control" -> callControl(context, args)
                    "dial" -> dial(context, args)
                    "ring" -> Ringer.ring(context)
                    "set_clipboard" -> Clipboard.set(context, args.getString("text"))
                    else -> throw IllegalArgumentException("commande inconnue : $kind")
                }
                null
            } catch (e: Exception) {
                Log.w("Relais", "commande $kind : ${e.message}")
                e.message ?: e.javaClass.simpleName
            }
            RelaisNative.reportResult(id, error == null, error.orEmpty())
        }
    }

    private fun require(context: Context, permission: String, what: String) {
        if (context.checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
            throw SecurityException("autorisation « $what » non accordée sur le téléphone")
        }
    }

    @SuppressLint("MissingPermission")
    private fun sendSms(context: Context, args: JSONObject) {
        require(context, Manifest.permission.SEND_SMS, "SMS")
        val address = args.getString("address")
        val body = args.getString("body")
        if (address.isBlank() || body.isEmpty()) throw IllegalArgumentException("destinataire ou message vide")
        var manager: SmsManager = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            context.getSystemService(SmsManager::class.java)
        } else {
            @Suppress("DEPRECATION")
            SmsManager.getDefault()
        }
        val slot = args.optInt("simSlot", 0)
        if (slot > 0 && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
            context.checkSelfPermission(Manifest.permission.READ_PHONE_STATE) == PackageManager.PERMISSION_GRANTED
        ) {
            val info = context.getSystemService(SubscriptionManager::class.java)
                .getActiveSubscriptionInfoForSimSlotIndex(slot)
            if (info != null) manager = manager.createForSubscriptionId(info.subscriptionId)
        }
        // Le système enregistre le message envoyé ; SmsSync le publiera comme message sortant.
        manager.sendMultipartTextMessage(address, null, manager.divideMessage(body), null, null)
    }

    private fun listener(): NotificationService =
        NotificationService.instance ?: throw IllegalStateException("accès aux notifications non accordé")

    private fun dismiss(args: JSONObject) {
        listener().cancelNotification(args.getString("key"))
    }

    private fun action(args: JSONObject): Notification.Action {
        val sbn = listener().find(args.getString("key"))
            ?: throw IllegalStateException("la notification n'existe plus")
        val index = args.getString("actionId").toIntOrNull() ?: -1
        return sbn.notification.actions?.getOrNull(index)
            ?: throw IllegalStateException("action introuvable")
    }

    private fun notificationAction(args: JSONObject) {
        action(args).actionIntent.send()
    }

    private fun reply(context: Context, args: JSONObject) {
        val action = action(args)
        val inputs = action.remoteInputs?.filter { it.allowFreeFormInput }?.takeIf { it.isNotEmpty() }
            ?: throw IllegalStateException("cette notification n'accepte pas de réponse")
        val results = Bundle()
        inputs.forEach { results.putCharSequence(it.resultKey, args.getString("text")) }
        val intent = Intent()
        RemoteInput.addResultsToIntent(inputs.toTypedArray(), intent, results)
        action.actionIntent.send(context, 0, intent)
    }

    @SuppressLint("MissingPermission")
    @Suppress("DEPRECATION")
    private fun callControl(context: Context, args: JSONObject) {
        require(context, Manifest.permission.ANSWER_PHONE_CALLS, "Appels")
        val telecom = context.getSystemService(TelecomManager::class.java)
        when (args.getString("action")) {
            "answer" -> telecom.acceptRingingCall()
            "reject", "hangup" -> if (!telecom.endCall()) throw IllegalStateException("aucun appel à terminer")
            else -> throw UnsupportedOperationException("action d'appel non prise en charge")
        }
    }

    @SuppressLint("MissingPermission")
    private fun dial(context: Context, args: JSONObject) {
        require(context, Manifest.permission.CALL_PHONE, "Appels")
        val number = args.getString("number").trim()
        if (number.isEmpty()) throw IllegalArgumentException("numéro vide")
        context.getSystemService(TelecomManager::class.java)
            .placeCall(Uri.fromParts("tel", number, null), Bundle())
    }
}
