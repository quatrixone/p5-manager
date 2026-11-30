package com.p5manager.app.rp

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/**
 * One paired console: what a session needs and nothing more. The regist key
 * and the morning key are the pairing - losing them means pairing again, so
 * they live here rather than being re-derived.
 */
data class Console(
    val ip: String,
    val ps5: Boolean,
    val registKey: String,
    val morning: String,
    val nickname: String = "",
    val target: Int = if (ps5) 1000100 else 1000,
) {
    val label: String get() = nickname.ifBlank { ip }

    fun toJson(): JSONObject = JSONObject()
        .put("ip", ip).put("ps5", ps5).put("regist_key", registKey)
        .put("morning", morning).put("nickname", nickname).put("target", target)

    companion object {
        fun fromJson(o: JSONObject) = Console(
            ip = o.getString("ip"),
            ps5 = o.optBoolean("ps5", true),
            registKey = o.getString("regist_key"),
            morning = o.getString("morning"),
            nickname = o.optString("nickname", ""),
            target = o.optInt("target", if (o.optBoolean("ps5", true)) 1000100 else 1000),
        )
    }
}

/** The consoles this phone has paired with, and the PSN account they belong to. */
class RpStore(context: Context) {
    private val prefs = context.getSharedPreferences("p5m-remoteplay", Context.MODE_PRIVATE)

    var accountId: String
        get() = prefs.getString("account_id", "") ?: ""
        set(value) = prefs.edit().putString("account_id", value.trim()).apply()

    val consoles: List<Console>
        get() {
            val raw = prefs.getString("consoles", null) ?: return emptyList()
            return runCatching {
                val arr = JSONArray(raw)
                (0 until arr.length()).map { Console.fromJson(arr.getJSONObject(it)) }
            }.getOrDefault(emptyList())
        }

    /** Saves a pairing, replacing an earlier one for the same address. */
    fun save(console: Console) {
        val kept = consoles.filterNot { it.ip == console.ip }
        write(kept + console)
    }

    fun remove(ip: String) = write(consoles.filterNot { it.ip == ip })

    private fun write(list: List<Console>) {
        val arr = JSONArray()
        list.forEach { arr.put(it.toJson()) }
        prefs.edit().putString("consoles", arr.toString()).apply()
    }
}
