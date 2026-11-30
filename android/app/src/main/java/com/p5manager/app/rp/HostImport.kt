package com.p5manager.app.rp

import android.content.Context
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL

/**
 * What a running P5 Manager was set up with, read straight off it: the
 * settings, and the consoles with their Remote Play pairing. A console set up
 * in Docker is then set up on the phone too - no second pairing, no PIN.
 *
 * The regist key is stored on the server as the hex of its characters, which
 * is how the console sends it; p5rp wants the characters themselves, exactly
 * as the desktop sidecar passes them.
 */
object HostImport {

    /** The regist key as p5rp takes it: the characters the hex spells out. */
    fun registKeyFromHex(hex: String): String {
        val clean = hex.trim()
        require(clean.length % 2 == 0 && clean.all { it.isDigit() || it in 'a'..'f' || it in 'A'..'F' }) {
            "the stored regist key is not hex"
        }
        val text = StringBuilder()
        for (i in clean.indices step 2) {
            val code = clean.substring(i, i + 2).toInt(16)
            if (code != 0) text.append(code.toChar())
        }
        return text.toString()
    }

    /** The paired consoles a settings bundle carries. */
    fun consolesFromBundle(bundle: JSONObject): List<Console> {
        val profiles = bundle.optJSONArray("profiles") ?: return emptyList()
        val out = mutableListOf<Console>()
        for (i in 0 until profiles.length()) {
            val profile = profiles.optJSONObject(i) ?: continue
            val ip = profile.optString("ip_address").trim()
            if (ip.isEmpty()) continue
            val paired = runCatching { JSONObject(profile.optString("rp_user_profile")) }.getOrNull() ?: continue
            val hosts = paired.optJSONObject("data")?.optJSONObject("hosts") ?: continue
            val mac = hosts.keys().asSequence().firstOrNull() ?: continue
            val host = hosts.optJSONObject(mac) ?: continue
            val data = host.optJSONObject("data") ?: continue
            val registKey = runCatching { registKeyFromHex(data.optString("RegistKey")) }.getOrNull() ?: continue
            val morning = data.optString("RP-Key")
            if (registKey.isEmpty() || morning.length != 32) continue
            // The console's own type wins; the profile's is the fallback.
            val ps5 = when {
                host.optString("type").equals("PS4", true) -> false
                host.optString("type").equals("PS5", true) -> true
                else -> !profile.optString("console_type").equals("ps4", true)
            }
            out += Console(
                ip = ip,
                ps5 = ps5,
                registKey = registKey,
                morning = morning,
                nickname = data.optString("Nickname").ifBlank { profile.optString("name") },
            )
        }
        return out
    }

    /** The PSN account the consoles were paired with, if the bundle names one. */
    fun accountIdFromBundle(bundle: JSONObject): String? {
        val profiles = bundle.optJSONArray("profiles") ?: return null
        for (i in 0 until profiles.length()) {
            val id = profiles.optJSONObject(i)?.optString("psn_account_id")?.trim().orEmpty()
            if (id.isNotEmpty()) return id
        }
        return null
    }

    /** Settings a bundle carries, as plain strings. */
    fun settingsFromBundle(bundle: JSONObject): Map<String, String> {
        val settings = bundle.optJSONObject("settings") ?: return emptyMap()
        return settings.keys().asSequence().associateWith { settings.optString(it) }
    }

    /** Fetches the bundle. Blocking; call it off the main thread. */
    fun fetch(serverUrl: String, timeoutMs: Int = 8000): JSONObject {
        val url = URL("${serverUrl.trimEnd('/')}/api/settings/export")
        val connection = (url.openConnection() as HttpURLConnection).apply {
            connectTimeout = timeoutMs
            readTimeout = timeoutMs
            requestMethod = "GET"
        }
        try {
            if (connection.responseCode != 200) {
                throw IllegalStateException("P5 Manager answered HTTP ${connection.responseCode}")
            }
            return JSONObject(connection.inputStream.bufferedReader().readText())
        } finally {
            connection.disconnect()
        }
    }
}

/** The settings this phone took off a P5 Manager, kept as they came. */
class HostSettings(context: Context) {
    private val prefs = context.getSharedPreferences("p5m-host-settings", Context.MODE_PRIVATE)

    var serverUrl: String
        get() = prefs.getString("server_url", "") ?: ""
        set(value) = prefs.edit().putString("server_url", value).apply()

    val importedAt: Long get() = prefs.getLong("imported_at", 0)

    val all: Map<String, String>
        get() {
            val raw = prefs.getString("settings", null) ?: return emptyMap()
            return runCatching {
                val json = JSONObject(raw)
                json.keys().asSequence().associateWith { json.optString(it) }
            }.getOrDefault(emptyMap())
        }

    operator fun get(key: String): String? = all[key]

    fun save(settings: Map<String, String>) {
        val json = JSONObject()
        settings.forEach { (k, v) -> json.put(k, v) }
        prefs.edit()
            .putString("settings", json.toString())
            .putLong("imported_at", System.currentTimeMillis())
            .apply()
    }
}
