package com.p5manager.app.rp

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.DataInputStream

class RpTest {
    private fun record(kind: Char, flags: Int, timeUs: Long, body: ByteArray): ByteArray {
        val head = ByteArray(14)
        head[0] = kind.code.toByte()
        head[1] = flags.toByte()
        for (i in 0..3) head[2 + i] = ((body.size shr (24 - 8 * i)) and 0xff).toByte()
        for (i in 0..7) head[6 + i] = ((timeUs shr (56 - 8 * i)) and 0xff).toByte()
        return head + body
    }

    @Test
    fun `reads a video record as p5rp writes it`() {
        val body = byteArrayOf(0, 0, 0, 1, 0x65)
        val input = DataInputStream(ByteArrayInputStream(record('V', 3, 1_234_567, body)))
        val rec = P5rp.readRecord(input)!!
        assertEquals('V', rec.kind)
        assertEquals(1_234_567L, rec.timeUs)
        assertTrue(rec.keyFrame)
        assertTrue(rec.framesLost)
        assertEquals(body.toList(), rec.data.toList())
        assertNull("the stream ends after the last record", P5rp.readRecord(input))
    }

    @Test
    fun `reads records back to back`() {
        val stream = record('H', 0, 1, "2 48000 480".toByteArray()) +
            record('A', 0, 2, byteArrayOf(1, 2, 3))
        val input = DataInputStream(ByteArrayInputStream(stream))
        assertEquals("2 48000 480", String(P5rp.readRecord(input)!!.data))
        assertEquals('A', P5rp.readRecord(input)!!.kind)
    }

    @Test
    fun `a console answer becomes its status`() {
        val answer = """
            HTTP/1.1 620 Server Standby
            host-id:0011223344AA
            host-type:PS5
            host-name:PS5
        """.trimIndent().toByteArray()
        val parsed = Ddp.parse(answer, answer.size, "192.0.2.10")
        assertEquals("620", parsed["status-code"])
        assertEquals("Server Standby", parsed["status"])
        assertEquals("PS5", parsed["host-type"])
        assertEquals("192.0.2.10", parsed["host-ip"])
    }

    @Test
    fun `the wake credential is the regist key as a number`() {
        assertEquals("305419896", Ddp.wakeCredential("12345678"))
    }

    @Test
    fun `the launch credential is the account id hashed`() {
        // sha256("1234567890") - the console checks nothing else.
        assertEquals(
            "c775e7b757ede630cd0aa1113bd102661ab38829ca52a6422ab782862f268646",
            Ddp.launchCredential("1234567890"),
        )
    }

    @Test
    fun `a paired console survives the trip through json`() {
        val console = Console("192.0.2.10", true, "abcd1234", "00".repeat(16), "PS5")
        val back = Console.fromJson(console.toJson())
        assertEquals(console, back)
        assertEquals("PS5", back.label)
    }

    @Test
    fun `a pairing taken off a server becomes a console`() {
        // "3132333435363738" is "12345678": the server keeps the regist key as
        // the hex of its characters, p5rp wants the characters.
        val bundle = org.json.JSONObject(
            """
            {"p5manager_settings":1,
             "settings":{"upload_target_path":"/data/homebrew"},
             "profiles":[
               {"name":"PS5","ip_address":"192.0.2.10","console_type":"ps5","psn_account_id":"1234567890",
                "rp_user_profile":"{\"data\":{\"hosts\":{\"AA11\":{\"type\":\"PS5\",\"data\":{\"RegistKey\":\"3132333435363738\",\"RP-Key\":\"${"ab".repeat(16)}\",\"Nickname\":\"PS5\"}}}}}"},
               {"name":"not paired","ip_address":"192.0.2.11"}
             ]}
            """.trimIndent()
        )
        val consoles = HostImport.consolesFromBundle(bundle)
        assertEquals(1, consoles.size)
        assertEquals("12345678", consoles[0].registKey)
        assertEquals("PS5", consoles[0].nickname)
        assertTrue(consoles[0].ps5)
        assertEquals("1234567890", HostImport.accountIdFromBundle(bundle))
        assertEquals("/data/homebrew", HostImport.settingsFromBundle(bundle)["upload_target_path"])
        // The same key is what wakes it, as a number.
        assertEquals("305419896", Ddp.wakeCredential(consoles[0].registKey))
    }

    @Test
    fun `a regist key with padding loses it`() {
        assertEquals("1234", HostImport.registKeyFromHex("3132333400000000"))
    }

    @Test
    fun `a console with no nickname shows its address`() {
        assertEquals("192.0.2.11", Console("192.0.2.11", false, "a", "b").label)
    }
}
