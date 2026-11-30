package com.p5manager.app.rp

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.util.AttributeSet
import android.view.MotionEvent
import android.view.View

/**
 * The pad for a phone with no gamepad: two sticks, the four face buttons, the
 * D-pad, the shoulders and the three small buttons, drawn flat over the
 * picture and sent on as the command lines p5rp reads. One finger per control,
 * so two sticks and a button at once work.
 */
class TouchControls(context: Context, attrs: AttributeSet? = null) : View(context, attrs) {

    /** Where a command goes; the session sets this. */
    var onCommand: ((String) -> Unit)? = null

    private class Button(val name: String, val label: String) {
        var cx = 0f; var cy = 0f; var r = 0f
        fun hit(x: Float, y: Float) = (x - cx) * (x - cx) + (y - cy) * (y - cy) <= r * r * 1.6f
    }

    private class Stick(val side: String) {
        var cx = 0f; var cy = 0f; var r = 0f
        var knobX = 0f; var knobY = 0f
        fun hit(x: Float, y: Float) = (x - cx) * (x - cx) + (y - cy) * (y - cy) <= r * r * 2.2f
    }

    private val buttons = listOf(
        Button("pyramid", "△"), Button("moon", "◯"), Button("cross", "✕"), Button("box", "□"),
        Button("up", "▲"), Button("down", "▼"), Button("left", "◀"), Button("right", "▶"),
        Button("l1", "L1"), Button("l2", "L2"), Button("r1", "R1"), Button("r2", "R2"),
        Button("share", "SH"), Button("ps", "PS"), Button("options", "OP"),
    )
    private val left = Stick("l")
    private val right = Stick("r")

    /** Which control each finger is holding. */
    private val heldButton = mutableMapOf<Int, Button>()
    private val heldStick = mutableMapOf<Int, Stick>()

    private val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.argb(60, 255, 255, 255) }
    private val edge = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.argb(140, 255, 255, 255); style = Paint.Style.STROKE; strokeWidth = 3f
    }
    private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.argb(200, 255, 255, 255); textAlign = Paint.Align.CENTER
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        val unit = minOf(w, h) * 0.085f
        text.textSize = unit * 0.7f
        val pad = unit * 1.3f

        left.r = unit * 1.8f
        left.cx = pad + left.r; left.cy = h - pad - left.r
        left.knobX = left.cx; left.knobY = left.cy

        right.r = unit * 1.8f
        right.cx = w - pad - right.r; right.cy = h - pad - right.r
        right.knobX = right.cx; right.knobY = right.cy

        fun place(name: String, cx: Float, cy: Float, r: Float = unit) {
            buttons.first { it.name == name }.also { it.cx = cx; it.cy = cy; it.r = r }
        }
        // Face buttons: a diamond above the right stick.
        val faceX = w - pad - unit * 2.4f
        val faceY = h - pad - unit * 6.4f
        place("pyramid", faceX, faceY - unit * 1.6f)
        place("moon", faceX + unit * 1.6f, faceY)
        place("cross", faceX, faceY + unit * 1.6f)
        place("box", faceX - unit * 1.6f, faceY)
        // D-pad: the same shape above the left stick.
        val dX = pad + unit * 2.4f
        val dY = h - pad - unit * 6.4f
        place("up", dX, dY - unit * 1.6f, unit * 0.85f)
        place("down", dX, dY + unit * 1.6f, unit * 0.85f)
        place("left", dX - unit * 1.6f, dY, unit * 0.85f)
        place("right", dX + unit * 1.6f, dY, unit * 0.85f)
        // Shoulders in the corners, where the fingers already are.
        place("l1", pad + unit, pad + unit, unit * 0.95f)
        place("l2", pad + unit * 3.2f, pad + unit, unit * 0.95f)
        place("r1", w - pad - unit, pad + unit, unit * 0.95f)
        place("r2", w - pad - unit * 3.2f, pad + unit, unit * 0.95f)
        // The three small ones, middle top.
        place("share", w / 2f - unit * 2.2f, pad + unit * 0.9f, unit * 0.75f)
        place("ps", w / 2f, pad + unit * 0.9f, unit * 0.75f)
        place("options", w / 2f + unit * 2.2f, pad + unit * 0.9f, unit * 0.75f)
    }

    override fun onDraw(canvas: Canvas) {
        for (stick in listOf(left, right)) {
            canvas.drawCircle(stick.cx, stick.cy, stick.r, edge)
            canvas.drawCircle(stick.knobX, stick.knobY, stick.r * 0.42f, fill)
        }
        for (b in buttons) {
            canvas.drawCircle(b.cx, b.cy, b.r, fill)
            canvas.drawCircle(b.cx, b.cy, b.r, edge)
            canvas.drawText(b.label, b.cx, b.cy + text.textSize * 0.35f, text)
        }
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val index = event.actionIndex
                grab(event.getPointerId(index), event.getX(index), event.getY(index))
            }
            MotionEvent.ACTION_MOVE -> {
                for (index in 0 until event.pointerCount) {
                    val stick = heldStick[event.getPointerId(index)] ?: continue
                    moveStick(stick, event.getX(index), event.getY(index))
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> {
                release(event.getPointerId(event.actionIndex))
            }
        }
        invalidate()
        return true
    }

    private fun grab(pointer: Int, x: Float, y: Float) {
        val button = buttons.firstOrNull { it.hit(x, y) }
        if (button != null) {
            heldButton[pointer] = button
            press(button, true)
            return
        }
        val stick = listOf(left, right).firstOrNull { it.hit(x, y) } ?: return
        heldStick[pointer] = stick
        moveStick(stick, x, y)
    }

    private fun release(pointer: Int) {
        heldButton.remove(pointer)?.let { press(it, false) }
        heldStick.remove(pointer)?.let { stick ->
            stick.knobX = stick.cx; stick.knobY = stick.cy
            onCommand?.invoke("stick ${stick.side} 0 0")
        }
    }

    private fun press(button: Button, down: Boolean) {
        if (button.name == "l2" || button.name == "r2") {
            onCommand?.invoke("trigger ${button.name} ${if (down) 255 else 0}")
        } else {
            onCommand?.invoke("btn ${button.name} ${if (down) 1 else 0}")
        }
    }

    private fun moveStick(stick: Stick, x: Float, y: Float) {
        var dx = (x - stick.cx) / stick.r
        var dy = (y - stick.cy) / stick.r
        val length = kotlin.math.hypot(dx, dy)
        if (length > 1f) { dx /= length; dy /= length }
        stick.knobX = stick.cx + dx * stick.r
        stick.knobY = stick.cy + dy * stick.r
        onCommand?.invoke("stick ${stick.side} ${(dx * 32767).toInt()} ${(dy * 32767).toInt()}")
    }
}
