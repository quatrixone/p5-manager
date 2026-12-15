package com.p5manager.app.rp

import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.security.MessageDigest

/**
 * Device Discovery Protocol: how a console on the LAN says how it is, and how
 * it is woken. A few lines of text over UDP - SRCH asks, WAKEUP brings a
 * console out of rest mode, LAUNCH signs the account in on one that has just
 * woken. The PS5 listens on 9302 and speaks 00030010, the PS4 on 987 with
 * 00020020; both answer to 9303, so that is the port we send from when it is
 * free. Every message goes to both ports, so a console filed under the wrong
 * family is still found.
 */
object Ddp {
    const val STATUS_OK = 200
    const val STATUS_STANDBY = 620

    private val PORTS = mapOf(true to 9302, false to 987)
    private val VERSIONS = mapOf(true to "00030010", false to "00020020")
    private const val LOCAL_PORT = 9303

    fun message(kind: String, fields: Map<String, String> = emptyMap(), ps5: Boolean = true): ByteArray {
        val lines = mutableListOf("$kind * HTTP/1.1")
        fields.forEach { (k, v) -> lines += "$k:$v" }
        lines += "device-discovery-protocol-version:${VERSIONS[ps5]}"
        return (lines.joinToString("\n") + "\n").toByteArray()
    }

    /** A console's answer as a map: "status-code", "status", "host-type", "host-id"... */
    fun parse(data: ByteArray, length: Int, ip: String): Map<String, String> {
        val out = mutableMapOf<String, String>()
        val text = String(data, 0, length)
        for (raw in text.lines()) {
            val line = raw.trim()
            if (line.isEmpty()) continue
            val status = Regex("""HTTP/1\.1 (\d+) (.*)""").matchEntire(line)
            if (status != null) {
                out["status-code"] = status.groupValues[1]
                out["status"] = status.groupValues[2].trim()
            } else if (line.contains(":")) {
                val (k, v) = line.split(":", limit = 2)
                out[k.trim()] = v.trim()
            }
        }
        if (out.isNotEmpty()) out["host-ip"] = ip
        return out
    }

    /** WAKEUP's credential: the regist key's hex digits as a decimal number. */
    fun wakeCredential(registKeyHex: String): String {
        val key = registKeyHex.substringBefore('\u0000')
        require(key.isNotEmpty() && key.length <= 16) { "the regist key cannot wake this console - pair it again" }
        return key.toULong(16).toString()
    }

    /** LAUNCH's credential: sha256 of the decimal PSN account id. */
    fun launchCredential(accountId: String): String =
        MessageDigest.getInstance("SHA-256").digest(accountId.trim().toByteArray())
            .joinToString("") { "%02x".format(it) }

    private fun socket(): DatagramSocket =
        try { DatagramSocket(LOCAL_PORT) } catch (_: Exception) { DatagramSocket() }

    /** One console's status, or null when it does not answer. */
    fun status(ip: String, timeoutMs: Int = 2000): Map<String, String>? = socket().use { sock ->
        sock.soTimeout = timeoutMs
        val addr = InetAddress.getByName(ip)
        for (ps5 in listOf(true, false)) {
            val body = message("SRCH", ps5 = ps5)
            sock.send(DatagramPacket(body, body.size, addr, PORTS[ps5]!!))
        }
        val buf = ByteArray(2048)
        val deadline = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < deadline) {
            val packet = DatagramPacket(buf, buf.size)
            try { sock.receive(packet) } catch (_: Exception) { return null }
            if (packet.address.hostAddress != ip) continue
            val answer = parse(packet.data, packet.length, ip)
            if (answer.isNotEmpty()) return answer
        }
        return null
    }

    /** Wakes a console in rest mode. It answers nothing; the caller polls status. */
    fun wake(ip: String, registKeyHex: String) = socket().use { sock ->
        val credential = wakeCredential(registKeyHex)
        val addr = InetAddress.getByName(ip)
        for (ps5 in listOf(true, false)) {
            // A PS5 ignores a WAKEUP without these four client fields.
            val fields = mapOf(
                "client-type" to "vr",
                "auth-type" to "R",
                "model" to "w",
                "app-type" to "r",
                "user-credential" to credential,
            )
            val body = message("WAKEUP", fields, ps5)
            sock.send(DatagramPacket(body, body.size, addr, PORTS[ps5]!!))
        }
    }

    /** Signs the account in on a console that has just woken. */
    fun launch(ip: String, accountId: String) = socket().use { sock ->
        val credential = launchCredential(accountId)
        val addr = InetAddress.getByName(ip)
        for (ps5 in listOf(true, false)) {
            val body = message("LAUNCH", mapOf("user-credential" to credential), ps5)
            sock.send(DatagramPacket(body, body.size, addr, PORTS[ps5]!!))
        }
    }
}
