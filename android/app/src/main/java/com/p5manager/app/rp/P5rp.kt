package com.p5manager.app.rp

import android.content.Context
import android.util.Log
import org.json.JSONObject
import java.io.DataInputStream
import java.io.File
import java.io.IOException

/** One record off p5rp's stdout: a video frame, an Opus packet, or the audio header. */
data class RpRecord(val kind: Char, val flags: Int, val timeUs: Long, val data: ByteArray) {
    val keyFrame: Boolean get() = flags and 1 != 0
    val framesLost: Boolean get() = flags and 2 != 0
}

/**
 * p5rp, the Remote Play session helper, as this app runs it: the very same
 * program the desktop sidecar spawns, built for the phone and shipped in the
 * APK's library directory - the only place Android lets an app execute a file
 * from. It speaks the protocol its header documents: records on stdout, one
 * JSON event a line on stderr, one command a line on stdin.
 *
 * shortcut: a child process rather than JNI, so the stream crosses a pipe and
 * the pairing keys travel in its environment. Worth revisiting only if the
 * copy shows up in battery or latency measurements.
 */
class P5rp(private val binary: File) {

    companion object {
        private const val TAG = "p5rp"
        private const val HEADER = 14

        fun of(context: Context): P5rp = P5rp(File(context.applicationInfo.nativeLibraryDir, "libp5rp.so"))

        /** Reads one record, or null at the end of the stream. */
        @Throws(IOException::class)
        fun readRecord(input: DataInputStream): RpRecord? {
            val head = ByteArray(HEADER)
            var read = 0
            while (read < HEADER) {
                val n = input.read(head, read, HEADER - read)
                if (n < 0) return null
                read += n
            }
            val kind = head[0].toInt().toChar()
            val flags = head[1].toInt() and 0xff
            var size = 0L
            for (i in 2..5) size = (size shl 8) or (head[i].toLong() and 0xff)
            var time = 0L
            for (i in 6..13) time = (time shl 8) or (head[i].toLong() and 0xff)
            if (size < 0 || size > 32L * 1024 * 1024) throw IOException("p5rp sent a $size byte record")
            val data = ByteArray(size.toInt())
            input.readFully(data)
            return RpRecord(kind, flags, time, data)
        }
    }

    /** Settings for one session, as p5rp's own switches. */
    data class Options(
        val resolution: Int = 720,
        val fps: Int = 60,
        val bitrateKbit: Int = 0,
        val codec: String = "h264",
        val audio: Boolean = true,
    )

    /**
     * Pairs with a console that shows its "link device" PIN. Blocking; the
     * console answers within seconds or not at all.
     */
    fun regist(ip: String, ps5: Boolean, accountId: String, pin: String, broadcast: Boolean = false): JSONObject {
        val args = mutableListOf(binary.absolutePath, "regist", "--host", ip)
        if (!ps5) args += "--ps4"
        if (broadcast) args += "--broadcast"
        val process = ProcessBuilder(args).apply {
            environment()["P5RP_ACCOUNT_ID"] = accountId
            environment()["P5RP_PIN"] = pin
        }.start()
        val stderr = Thread { process.errorStream.bufferedReader().forEachLine { Log.i(TAG, it) } }
        stderr.isDaemon = true
        stderr.start()
        val line = process.inputStream.bufferedReader().readText().trim().lines().lastOrNull { it.startsWith("{") }
        process.waitFor()
        return if (line == null) JSONObject().put("ok", false).put("error", "p5rp said nothing")
        else runCatching { JSONObject(line) }.getOrElse {
            JSONObject().put("ok", false).put("error", "p5rp answered something unreadable")
        }
    }

    /** Starts a session. The caller gets records and events until it stops. */
    fun start(console: Console, options: Options, onRecord: (RpRecord) -> Unit, onEvent: (JSONObject) -> Unit): Session {
        val args = mutableListOf(
            binary.absolutePath, "--host", console.ip,
            "--res", options.resolution.toString(), "--fps", options.fps.toString(),
            "--codec", options.codec,
        )
        if (!console.ps5) args += "--ps4"
        if (options.bitrateKbit > 0) { args += "--bitrate"; args += options.bitrateKbit.toString() }
        if (options.audio) args += "--audio"
        val process = ProcessBuilder(args).apply {
            environment()["P5RP_REGIST_KEY"] = console.registKey
            environment()["P5RP_MORNING"] = console.morning
        }.start()
        return Session(process, onRecord, onEvent)
    }

    /** A running session: records out, commands in. */
    class Session(
        private val process: Process,
        onRecord: (RpRecord) -> Unit,
        onEvent: (JSONObject) -> Unit,
    ) {
        @Volatile private var stopped = false
        private val stdin = process.outputStream.bufferedWriter()

        private val reader = thread("p5rp-records") {
            val input = DataInputStream(process.inputStream.buffered(1 shl 16))
            try {
                while (!stopped) onRecord(readRecord(input) ?: break)
            } catch (e: IOException) {
                if (!stopped) Log.w(TAG, "record stream ended: ${e.message}")
            }
        }

        private val events = thread("p5rp-events") {
            try {
                process.errorStream.bufferedReader().forEachLine { line ->
                    val json = runCatching { JSONObject(line) }.getOrNull()
                    if (json != null) onEvent(json) else Log.i(TAG, line)
                }
            } catch (e: IOException) {
                if (!stopped) Log.w(TAG, "event stream ended: ${e.message}")
            }
        }

        val alive: Boolean get() = process.isAlive

        /** One command line, as p5rp's header spells them ("btn cross 1"). */
        fun command(line: String) {
            if (stopped) return
            try {
                synchronized(stdin) { stdin.write(line); stdin.write("\n"); stdin.flush() }
            } catch (e: IOException) {
                Log.w(TAG, "command '$line' did not reach p5rp: ${e.message}")
            }
        }

        fun button(name: String, down: Boolean) = command("btn $name ${if (down) 1 else 0}")
        fun trigger(which: String, value: Int) = command("trigger $which ${value.coerceIn(0, 255)}")
        fun stick(which: String, x: Int, y: Int) =
            command("stick $which ${x.coerceIn(-32768, 32767)} ${y.coerceIn(-32768, 32767)}")
        fun touch(action: String, x: Int = 0, y: Int = 0) =
            if (action == "up") command("touch up") else command("touch $action $x $y")
        fun requestKeyFrame() = command("idr")
        /** Puts the console back into rest mode and ends the session. */
        fun standby() = command("standby")

        fun stop() {
            if (stopped) return
            stopped = true
            runCatching { synchronized(stdin) { stdin.write("stop\n"); stdin.flush() } }
            // It leaves on its own once stdin closes; a session that does not
            // is killed rather than left holding the console.
            runCatching { stdin.close() }
            if (!process.waitFor(2, java.util.concurrent.TimeUnit.SECONDS)) process.destroyForcibly()
            runCatching { reader.interrupt() }
            runCatching { events.interrupt() }
        }

        private companion object {
            fun thread(name: String, body: () -> Unit) = Thread(body, name).apply { isDaemon = true; start() }
        }
    }
}
