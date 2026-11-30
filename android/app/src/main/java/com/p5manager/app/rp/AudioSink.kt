package com.p5manager.app.rp

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.util.Log
import java.nio.ByteBuffer

/**
 * The console's Opus packets, as they came, through the phone's Opus decoder
 * and out of the speaker. MediaCodec needs the three Opus setup buffers the
 * stream itself never carries, so they are built from the header p5rp sends
 * before the first packet.
 */
class AudioSink {
    private var decoder: MediaCodec? = null
    private var track: AudioTrack? = null

    /** `header` is p5rp's 'H' record: "channels rate frame_size". */
    fun start(header: String) {
        stop()
        val parts = header.trim().split(" ")
        val channels = parts.getOrNull(0)?.toIntOrNull() ?: 2
        val rate = parts.getOrNull(1)?.toIntOrNull() ?: 48000

        val format = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, rate, channels).apply {
            setByteBuffer("csd-0", ByteBuffer.wrap(opusHead(channels, rate)))
            setByteBuffer("csd-1", ByteBuffer.wrap(longLe(PRE_SKIP_NS)))
            setByteBuffer("csd-2", ByteBuffer.wrap(longLe(SEEK_PREROLL_NS)))
        }
        val channelMask = if (channels >= 2) AudioFormat.CHANNEL_OUT_STEREO else AudioFormat.CHANNEL_OUT_MONO
        val minBuffer = AudioTrack.getMinBufferSize(rate, channelMask, AudioFormat.ENCODING_PCM_16BIT)
        track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_GAME)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build()
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(rate)
                    .setChannelMask(channelMask)
                    .build()
            )
            .setBufferSizeInBytes(maxOf(minBuffer, 2 * minBuffer))
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()
            .also { it.play() }

        decoder = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS).apply {
            configure(format, null, null, 0)
            start()
        }
    }

    fun packet(data: ByteArray, timeUs: Long) {
        val dec = decoder ?: return
        val out = track ?: return
        try {
            val index = dec.dequeueInputBuffer(5_000)
            if (index >= 0) {
                val buffer = dec.getInputBuffer(index)
                if (buffer != null) {
                    buffer.clear()
                    buffer.put(data)
                    dec.queueInputBuffer(index, 0, data.size, timeUs, 0)
                }
            }
            val info = MediaCodec.BufferInfo()
            while (true) {
                val outIndex = dec.dequeueOutputBuffer(info, 0)
                if (outIndex < 0) break
                val buffer = dec.getOutputBuffer(outIndex)
                if (buffer != null && info.size > 0) {
                    val pcm = ByteArray(info.size)
                    buffer.position(info.offset)
                    buffer.get(pcm)
                    out.write(pcm, 0, pcm.size, AudioTrack.WRITE_NON_BLOCKING)
                }
                dec.releaseOutputBuffer(outIndex, false)
            }
        } catch (e: IllegalStateException) {
            Log.w("AudioSink", "audio decoder gave up: ${e.message}")
            stop()
        }
    }

    fun stop() {
        decoder?.let { runCatching { it.stop() }; runCatching { it.release() } }
        decoder = null
        track?.let { runCatching { it.pause() }; runCatching { it.release() } }
        track = null
    }

    private companion object {
        // What the Android decoder expects when the container carried the
        // Opus setup instead of the stream: 3.84 ms of pre-skip and the
        // standard 80 ms pre-roll, both in nanoseconds.
        const val PRE_SKIP_NS = 3_840_000L
        const val SEEK_PREROLL_NS = 80_000_000L

        fun opusHead(channels: Int, rate: Int): ByteArray {
            val head = ByteArray(19)
            "OpusHead".toByteArray().copyInto(head)
            head[8] = 1                      // version
            head[9] = channels.toByte()
            // pre-skip (little endian) stays 0: csd-1 carries it
            head[12] = (rate and 0xff).toByte()
            head[13] = ((rate shr 8) and 0xff).toByte()
            head[14] = ((rate shr 16) and 0xff).toByte()
            head[15] = ((rate shr 24) and 0xff).toByte()
            // output gain 0, channel mapping family 0
            return head
        }

        fun longLe(value: Long): ByteArray =
            ByteArray(8) { i -> ((value shr (8 * i)) and 0xff).toByte() }
    }
}
