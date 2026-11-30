package com.p5manager.app

import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.button.MaterialButton
import com.google.android.material.textfield.TextInputEditText
import com.p5manager.app.rp.ConsolesActivity
import com.p5manager.app.rp.HostImport
import com.p5manager.app.rp.HostSettings
import com.p5manager.app.rp.RpStore
import java.text.DateFormat
import java.util.Date
import java.util.concurrent.Executors

/**
 * The phone's own settings: the address of a running P5 Manager, and one
 * button that takes everything it was set up with - the settings, and the
 * consoles with their Remote Play pairing. A console set up in Docker needs
 * no second setup here.
 */
class SettingsActivity : AppCompatActivity() {
    private lateinit var host: HostSettings
    private lateinit var servers: ServerStore
    private lateinit var consoles: RpStore
    private val work = Executors.newSingleThreadExecutor()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        host = HostSettings(this)
        servers = ServerStore(this)
        consoles = RpStore(this)
        setContentView(R.layout.activity_settings)

        val address = findViewById<TextInputEditText>(R.id.serverAddress)
        val status = findViewById<TextView>(R.id.importStatus)
        address.setText(host.serverUrl.ifBlank { servers.current?.url ?: "" })
        status.text = summary()

        findViewById<MaterialButton>(R.id.importSettings).setOnClickListener {
            val url = normalizeServerUrl(address.text?.toString().orEmpty())
            if (url == null) {
                status.text = getString(R.string.address_unusable)
                return@setOnClickListener
            }
            host.serverUrl = url
            status.text = getString(R.string.importing, url)
            work.execute { pull(url, status) }
        }
        findViewById<MaterialButton>(R.id.useServer).setOnClickListener {
            startActivity(Intent(this, SetupActivity::class.java).putExtra(SetupActivity.EXTRA_PICK, true))
        }
        findViewById<MaterialButton>(R.id.openConsoles).setOnClickListener {
            startActivity(ConsolesActivity.intent(this))
        }
    }

    private fun pull(url: String, status: TextView) {
        val result = runCatching {
            val bundle = HostImport.fetch(url)
            host.save(HostImport.settingsFromBundle(bundle))
            val paired = HostImport.consolesFromBundle(bundle)
            paired.forEach { consoles.save(it) }
            HostImport.accountIdFromBundle(bundle)?.let { consoles.accountId = it }
            paired.size
        }
        runOnUiThread {
            status.text = result.fold(
                onSuccess = { count -> getString(R.string.imported, host.all.size, count) + "\n" + summary() },
                onFailure = { e -> getString(R.string.import_failed, e.message ?: e.javaClass.simpleName) },
            )
        }
    }

    private fun summary(): String {
        if (host.importedAt == 0L) return getString(R.string.nothing_imported)
        val when_ = DateFormat.getDateTimeInstance().format(Date(host.importedAt))
        return getString(R.string.imported_at, when_, host.all.size, consoles.consoles.size)
    }

    override fun onDestroy() {
        work.shutdownNow()
        super.onDestroy()
    }

    companion object {
        fun intent(from: Context) = Intent(from, SettingsActivity::class.java)
    }
}
