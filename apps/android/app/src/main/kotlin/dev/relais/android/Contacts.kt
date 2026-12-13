package dev.relais.android

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.ContactsContract
import java.util.concurrent.ConcurrentHashMap

/** Nom d'un correspondant à partir de son numéro (cache en mémoire). */
object Contacts {
    private val cache = ConcurrentHashMap<String, String>()

    fun name(context: Context, number: String): String {
        if (number.isBlank()) return ""
        if (context.checkSelfPermission(Manifest.permission.READ_CONTACTS) != PackageManager.PERMISSION_GRANTED) return ""
        return cache.getOrPut(number) {
            runCatching {
                val uri = Uri.withAppendedPath(ContactsContract.PhoneLookup.CONTENT_FILTER_URI, Uri.encode(number))
                context.contentResolver.query(
                    uri, arrayOf(ContactsContract.PhoneLookup.DISPLAY_NAME), null, null, null,
                )?.use { c -> if (c.moveToFirst()) c.getString(0).orEmpty() else "" }.orEmpty()
            }.getOrDefault("")
        }
    }
}
