package com.p5manager.app.rp

import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import com.p5manager.app.R
import java.util.concurrent.Executors

/**
 * The session itself: p5rp holds the console, the phone's own decoders turn
 * what it sends into picture and sound, and the touch overlay and any
 * connected gamepad go back the other way.
 */
class RemotePlayActivity : AppCompatActivity() {
    private var session: P5rp.Session? = null
    private var video: VideoSink? = null
    private val audio = AudioSink()
    private val work = Executors.newSingleThreadExecutor()
    private lateinit var console: Console
    private lateinit var status: TextView
    private var surfaceReady = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        console = Console(
            ip = intent.getStringExtra(EXTRA_IP) ?: return finish(),
            ps5 = intent.getBooleanExtra(EXTRA_PS5, true),
            registKey = intent.getStringExtra(EXTRA_REGIST) ?: return finish(),
            morning = intent.getStringExtra(EXTRA_MORNING) ?: return finish(),
            nickname = intent.getStringExtra(EXTRA_NICK) ?: "",
        )
        setContentView(R.layout.activity_remoteplay)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        hideSystemBars()

        status = findViewById(R.id.status)
        status.text = getString(R.string.connecting, console.label)
        findViewById<TouchControls>(R.id.controls).onCommand = { line -> session?.command(line) }

        val surface = findViewById<SurfaceView>(R.id.surface)
        surface.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {
                if (surfaceReady) return
                surfaceReady = true
                val (width, height) = VideoSink.sizeOf(RESOLUTION)
                video = VideoSink(CODEC, width, height, FPS).also { it.start(holder.surface) }
                work.execute { connect() }
            }

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit
            override fun surfaceDestroyed(holder: SurfaceHolder) = Unit
        })
    }

    /** Wakes the console when it is resting, then starts the session. */
    private fun connect() {
        val state = runCatching { Ddp.status(console.ip) }.getOrNull()
        if (state?.get("status-code") == Ddp.STATUS_STANDBY.toString()) {
            runOnUiThread { status.text = getString(R.string.waking, console.label) }
            runCatching { Ddp.wake(console.ip, console.registKey) }
            // The console needs a moment before it answers a session request.
            for (i in 0 until 30) {
                Thread.sleep(1000)
                if (runCatching { Ddp.status(console.ip) }.getOrNull()?.get("status-code")
                    == Ddp.STATUS_OK.toString()
                ) break
            }
        }
        session = P5rp.of(this).start(
            console,
            P5rp.Options(resolution = RESOLUTION, fps = FPS, codec = CODEC, audio = true),
            onRecord = ::record,
            onEvent = ::event,
        )
    }

    private fun record(rec: RpRecord) {
        when (rec.kind) {
            'V' -> if (video?.frame(rec.data, rec.keyFrame, rec.timeUs) == false) finishWith("the decoder stopped")
            'H' -> runCatching { audio.start(String(rec.data)) }
            'A' -> audio.packet(rec.data, rec.timeUs)
        }
    }

    private fun event(json: org.json.JSONObject) {
        when (json.optString("event")) {
            "connected" -> runOnUiThread { status.visibility = View.GONE }
            "quit" -> finishWith(json.optString("reason", json.optString("msg", "the console ended it")))
        }
    }

    private fun finishWith(reason: String) = runOnUiThread {
        if (isFinishing) return@runOnUiThread
        status.visibility = View.VISIBLE
        status.text = getString(R.string.session_ended, reason)
        status.postDelayed({ finish() }, 2500)
    }

    // ── Input ────────────────────────────────────────────────────────────────
    //
    // A gamepad paired with the phone is the better way to play, so its keys
    // and sticks go straight through; the overlay is for a phone on its own.

    override fun onKeyDown(code: Int, event: KeyEvent): Boolean =
        gamepad(code, true) || super.onKeyDown(code, event)

    override fun onKeyUp(code: Int, event: KeyEvent): Boolean =
        gamepad(code, false) || super.onKeyUp(code, event)

    private fun gamepad(code: Int, down: Boolean): Boolean {
        val session = session ?: return false
        val name = GAMEPAD[code] ?: return false
        when (name) {
            "l2", "r2" -> session.trigger(name, if (down) 255 else 0)
            else -> session.button(name, down)
        }
        return true
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        val session = session ?: return super.onGenericMotionEvent(event)
        if (event.source and InputDevice.SOURCE_JOYSTICK != InputDevice.SOURCE_JOYSTICK) {
            return super.onGenericMotionEvent(event)
        }
        fun axis(axis: Int) = (event.getAxisValue(axis) * 32767).toInt()
        session.stick("l", axis(MotionEvent.AXIS_X), axis(MotionEvent.AXIS_Y))
        session.stick("r", axis(MotionEvent.AXIS_Z), axis(MotionEvent.AXIS_RZ))
        session.trigger("l2", (event.getAxisValue(MotionEvent.AXIS_LTRIGGER) * 255).toInt())
        session.trigger("r2", (event.getAxisValue(MotionEvent.AXIS_RTRIGGER) * 255).toInt())
        return true
    }

    private fun hideSystemBars() {
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = (View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
            or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
            or View.SYSTEM_UI_FLAG_FULLSCREEN)
    }

    override fun onDestroy() {
        session?.stop()
        session = null
        video?.stop()
        audio.stop()
        work.shutdownNow()
        super.onDestroy()
    }

    companion object {
        // shortcut: one quality for every phone, which is what a 720p60 h264
        // session costs on a LAN. Settings for this belong in the app once
        // there is more than Remote Play in it.
        private const val RESOLUTION = 720
        private const val FPS = 60
        private const val CODEC = "h264"

        private const val EXTRA_IP = "ip"
        private const val EXTRA_PS5 = "ps5"
        private const val EXTRA_REGIST = "regist"
        private const val EXTRA_MORNING = "morning"
        private const val EXTRA_NICK = "nickname"

        private val GAMEPAD = mapOf(
            KeyEvent.KEYCODE_BUTTON_A to "cross",
            KeyEvent.KEYCODE_BUTTON_B to "moon",
            KeyEvent.KEYCODE_BUTTON_X to "box",
            KeyEvent.KEYCODE_BUTTON_Y to "pyramid",
            KeyEvent.KEYCODE_BUTTON_L1 to "l1",
            KeyEvent.KEYCODE_BUTTON_R1 to "r1",
            KeyEvent.KEYCODE_BUTTON_L2 to "l2",
            KeyEvent.KEYCODE_BUTTON_R2 to "r2",
            KeyEvent.KEYCODE_BUTTON_THUMBL to "l3",
            KeyEvent.KEYCODE_BUTTON_THUMBR to "r3",
            KeyEvent.KEYCODE_BUTTON_START to "options",
            KeyEvent.KEYCODE_BUTTON_SELECT to "share",
            KeyEvent.KEYCODE_BUTTON_MODE to "ps",
            KeyEvent.KEYCODE_DPAD_UP to "up",
            KeyEvent.KEYCODE_DPAD_DOWN to "down",
            KeyEvent.KEYCODE_DPAD_LEFT to "left",
            KeyEvent.KEYCODE_DPAD_RIGHT to "right",
        )

        fun intent(from: Context, console: Console): Intent =
            Intent(from, RemotePlayActivity::class.java)
                .putExtra(EXTRA_IP, console.ip)
                .putExtra(EXTRA_PS5, console.ps5)
                .putExtra(EXTRA_REGIST, console.registKey)
                .putExtra(EXTRA_MORNING, console.morning)
                .putExtra(EXTRA_NICK, console.nickname)
    }
}
