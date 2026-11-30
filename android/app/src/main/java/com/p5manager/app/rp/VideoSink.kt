package com.p5manager.app.rp

import android.media.MediaCodec
import android.media.MediaFormat
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer

/**
 * The console's own H.264 / H.265 stream straight into the phone's hardware
 * decoder and onto the surface. The frames arrive as Annex B with the
 * parameter sets in front of every key frame, which is what MediaCodec wants,
 * so nothing is repacked on the way.
 */
class VideoSink(private val codec: String, private val width: Int, private val height: Int, private val fps: Int) {
    private var decoder: MediaCodec? = null
    private var started = false
    /** A decoder can only start on a key frame; frames before the first one are dropped. */
    private var sawKeyFrame = false

    private val mime = if (codec == "h265") MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC

    fun start(surface: Surface) {
        if (started) return
        val format = MediaFormat.createVideoFormat(mime, width, height).apply {
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            // Latency over smoothness: a Remote Play frame is worthless late.
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            if (android.os.Build.VERSION.SDK_INT >= 30) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        decoder = MediaCodec.createDecoderByType(mime).apply {
            configure(format, surface, null, 0)
            start()
        }
        started = true
    }

    /** One frame. Returns false when the decoder is gone and the session should stop. */
    fun frame(data: ByteArray, keyFrame: Boolean, timeUs: Long): Boolean {
        val dec = decoder ?: return false
        if (!sawKeyFrame) {
            if (!keyFrame) return true
            sawKeyFrame = true
        }
        return try {
            val index = dec.dequeueInputBuffer(20_000)
            if (index < 0) return true // the decoder is behind; dropping beats queueing
            val buffer: ByteBuffer = dec.getInputBuffer(index) ?: return true
            buffer.clear()
            buffer.put(data)
            dec.queueInputBuffer(index, 0, data.size, timeUs, 0)
            drain(dec)
            true
        } catch (e: IllegalStateException) {
            Log.w("VideoSink", "decoder gave up: ${e.message}")
            false
        }
    }

    private fun drain(dec: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        while (true) {
            val out = dec.dequeueOutputBuffer(info, 0)
            if (out < 0) break
            dec.releaseOutputBuffer(out, true)
        }
    }

    fun stop() {
        val dec = decoder ?: return
        decoder = null
        started = false
        runCatching { dec.stop() }
        runCatching { dec.release() }
    }

    companion object {
        /** The frame size p5rp's --res asks the console for. */
        fun sizeOf(resolution: Int): Pair<Int, Int> = when (resolution) {
            360 -> 640 to 360
            540 -> 960 to 540
            1080 -> 1920 to 1080
            else -> 1280 to 720
        }
    }
}
