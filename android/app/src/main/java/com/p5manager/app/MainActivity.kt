package com.p5manager.app

import android.annotation.SuppressLint
import android.webkit.JavascriptInterface
import android.content.Intent
import android.os.Bundle
import android.view.View
import android.view.WindowManager
import android.webkit.PermissionRequest
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import com.p5manager.app.core.Core
import com.p5manager.app.rp.ConsolesActivity
import com.p5manager.app.rp.RemotePlayActivity
import com.p5manager.app.rp.RpStore

/**
 * P5 Manager on the phone. By default the app is the whole thing: the Rust core
 * (the same code as the server and the desktop app) runs inside it, serves the
 * same web interface and talks straight to the console - PS5 Dump Forge does
 * the work there, and Remote Play is the native session. Pointing the phone at
 * a P5 Manager server instead still works, and then this is that server's UI.
 */
class MainActivity : AppCompatActivity() {
    private lateinit var store: ServerStore
    private lateinit var web: WebView
    private var fullscreenView: View? = null
    private var fullscreenCallback: WebChromeClient.CustomViewCallback? = null

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        store = ServerStore(this)
        // Standalone is the app itself: the Rust core answers the API and
        // serves the interface. A server is the other way round.
        val server = if (store.useServer) store.current else null
        val startUrl = server?.url ?: Core.baseUrl(applicationContext) ?: run {
            AlertDialog.Builder(this)
                .setMessage(R.string.core_failed)
                .setPositiveButton(R.string.switch_server) { _, _ -> pickServer() }
                .setCancelable(false)
                .show()
            return
        }

        web = WebView(this)
        setContentView(web)
        // The page is a live console view; letting the screen sleep in the
        // middle of a session is never what the user wants.
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        web.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            mediaPlaybackRequiresUserGesture = false
            useWideViewPort = true
            loadWithOverviewMode = true
            setSupportZoom(false)
        }
        // The app's own API and Remote Play are on this phone, so the page
        // can ask for them by name instead of through HTTP.
        web.addJavascriptInterface(Bridge(), "P5MAndroid")
        web.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                // Keep the manager in the app; send anything else (a project
                // page, a GitHub issue) to the browser.
                val host = request.url.host ?: return false
                return if (startUrl.contains(host)) false else {
                    startActivity(Intent(Intent.ACTION_VIEW, request.url))
                    true
                }
            }

            override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
                if (!request.isForMainFrame) return
                AlertDialog.Builder(this@MainActivity)
                    .setMessage(getString(R.string.offline, startUrl))
                    .setPositiveButton(R.string.retry) { _, _ -> view.loadUrl(startUrl) }
                    .setNegativeButton(R.string.switch_server) { _, _ -> pickServer() }
                    .setCancelable(false)
                    .show()
            }
        }
        web.webChromeClient = object : WebChromeClient() {
            // Remote Play's player goes fullscreen; so does the WebView.
            override fun onShowCustomView(view: View, callback: CustomViewCallback) {
                fullscreenView = view
                fullscreenCallback = callback
                addContentView(view, android.view.ViewGroup.LayoutParams(-1, -1))
                web.visibility = View.GONE
            }

            override fun onHideCustomView() {
                (fullscreenView?.parent as? android.view.ViewGroup)?.removeView(fullscreenView)
                fullscreenView = null
                fullscreenCallback?.onCustomViewHidden()
                web.visibility = View.VISIBLE
            }

            // The page only ever asks for what it needs to pair and stream.
            override fun onPermissionRequest(request: PermissionRequest) = request.grant(request.resources)
        }

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                when {
                    fullscreenView != null -> web.webChromeClient?.onHideCustomView()
                    web.canGoBack() -> web.goBack()
                    else -> finish()
                }
            }
        })

        web.loadUrl(savedInstanceState?.getString(STATE_URL) ?: startUrl)
    }

    private fun pickServer() {
        startActivity(Intent(this, SetupActivity::class.java).putExtra(SetupActivity.EXTRA_PICK, true))
        finish()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_URL, web.url)
    }

    /** What the page can ask the phone for; nothing a web page could do itself. */
    private inner class Bridge {
        @JavascriptInterface
        fun openRemotePlay(ip: String) {
            val console = RpStore(this@MainActivity).consoles.firstOrNull { it.ip == ip }
            runOnUiThread {
                if (console == null) startActivity(ConsolesActivity.intent(this@MainActivity))
                else startActivity(RemotePlayActivity.intent(this@MainActivity, console))
            }
        }

        @JavascriptInterface
        fun openConsoles() = runOnUiThread { startActivity(ConsolesActivity.intent(this@MainActivity)) }

        @JavascriptInterface
        fun openAppSettings() = runOnUiThread { startActivity(SettingsActivity.intent(this@MainActivity)) }
    }

    override fun onDestroy() {
        if (::web.isInitialized) web.destroy()
        super.onDestroy()
    }

    companion object {
        private const val STATE_URL = "url"
    }
}
