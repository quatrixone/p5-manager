package com.p5manager.app.core

import android.content.Context
import android.util.Log
import java.io.File

/**
 * P5 Manager's core, on this phone. It is the same Rust code that is the
 * server in Docker and the engine of the desktop app: it answers the API and
 * serves the web interface, and the app only has to start it and point a
 * WebView at the port it took.
 */
object Core {
    private const val TAG = "p5core"

    /** Starts the core, or returns the port it is already on. 0 means it failed. */
    private external fun start(dataDir: String, webDir: String): Int

    @Volatile private var port = 0

    init {
        System.loadLibrary("p5_mobile")
    }

    /**
     * The address the WebView loads. The web interface travels in the APK and
     * is unpacked once per version, because the core serves files from a
     * directory and an APK's assets are not one.
     */
    fun baseUrl(context: Context): String? {
        if (port == 0) {
            val data = File(context.filesDir, "core").apply { mkdirs() }
            val web = unpackWebUi(context)
            port = start(data.absolutePath, web?.absolutePath ?: "")
            if (port == 0) Log.e(TAG, "the core did not start")
        }
        return if (port == 0) null else "http://127.0.0.1:$port/"
    }

    /**
     * The web interface out of the APK, in a folder. Unpacked again whenever
     * the app's version changes, so an update is not left serving the old one.
     */
    private fun unpackWebUi(context: Context): File? {
        val version = try {
            context.packageManager.getPackageInfo(context.packageName, 0).longVersionCode.toString()
        } catch (_: Exception) {
            "0"
        }
        val root = File(context.filesDir, "web")
        val stamp = File(root, ".version")
        if (stamp.isFile && stamp.readText() == version && File(root, "index.html").isFile) {
            return root
        }
        root.deleteRecursively()
        root.mkdirs()
        return try {
            copyAssets(context, "web", root)
            if (!File(root, "index.html").isFile) {
                Log.w(TAG, "this build carries no web interface")
                return null
            }
            stamp.writeText(version)
            root
        } catch (e: Exception) {
            Log.e(TAG, "could not unpack the web interface: ${e.message}")
            null
        }
    }

    private fun copyAssets(context: Context, path: String, into: File) {
        val entries = context.assets.list(path) ?: return
        if (entries.isEmpty()) {
            // A leaf: this path is a file, not a folder.
            context.assets.open(path).use { input ->
                into.parentFile?.mkdirs()
                into.outputStream().use { input.copyTo(it) }
            }
            return
        }
        into.mkdirs()
        for (entry in entries) {
            copyAssets(context, "$path/$entry", File(into, entry))
        }
    }
}
