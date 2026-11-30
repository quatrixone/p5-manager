package com.p5manager.app.rp

import android.content.Intent
import android.os.Bundle
import android.view.View
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.button.MaterialButton
import com.google.android.material.materialswitch.MaterialSwitch
import com.google.android.material.textfield.TextInputEditText
import com.p5manager.app.R
import java.util.concurrent.Executors

/**
 * Remote Play without a server: the consoles this phone itself has paired
 * with. Pairing talks to the console directly, so nothing here needs a
 * P5 Manager host to be running.
 */
class ConsolesActivity : AppCompatActivity() {
    private lateinit var store: RpStore
    private val work = Executors.newSingleThreadExecutor()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        store = RpStore(this)
        setContentView(R.layout.activity_consoles)

        val account = findViewById<TextInputEditText>(R.id.account)
        val ip = findViewById<TextInputEditText>(R.id.ip)
        val pin = findViewById<TextInputEditText>(R.id.pin)
        val ps4 = findViewById<MaterialSwitch>(R.id.ps4)
        val status = findViewById<TextView>(R.id.pairStatus)
        account.setText(store.accountId)

        findViewById<MaterialButton>(R.id.pair).setOnClickListener {
            val accountId = account.text?.toString().orEmpty().trim()
            val address = ip.text?.toString().orEmpty().trim()
            val code = pin.text?.toString().orEmpty().trim()
            if (accountId.isEmpty() || address.isEmpty() || code.length != 8) {
                status.text = getString(R.string.account_and_pin_needed)
                return@setOnClickListener
            }
            store.accountId = accountId
            status.text = getString(R.string.pairing, address)
            work.execute { pair(address, !ps4.isChecked, accountId, code, status) }
        }
        showPaired()
    }

    private fun pair(ip: String, ps5: Boolean, accountId: String, pin: String, status: TextView) {
        val answer = P5rp.of(this).regist(ip, ps5, accountId, pin)
        runOnUiThread {
            if (answer.optBoolean("ok")) {
                store.save(
                    Console(
                        ip = ip,
                        ps5 = ps5,
                        registKey = HostImport.registKeyFromHex(answer.optString("regist_key")),
                        morning = answer.optString("rp_key"),
                        nickname = answer.optString("nickname"),
                        target = answer.optInt("target", if (ps5) 1000100 else 1000),
                    )
                )
                status.text = getString(R.string.paired_ok, ip)
                showPaired()
            } else {
                status.text = getString(R.string.pair_failed, answer.optString("error", "unknown"))
            }
        }
    }

    private fun showPaired() {
        val consoles = store.consoles
        findViewById<TextView>(R.id.pairedLabel).visibility = if (consoles.isEmpty()) View.GONE else View.VISIBLE
        val list = findViewById<LinearLayout>(R.id.paired)
        list.removeAllViews()
        for (console in consoles) {
            val row = layoutInflater.inflate(R.layout.row_console, list, false)
            row.findViewById<TextView>(R.id.consoleLabel).text = console.label
            row.findViewById<TextView>(R.id.consoleStatus).text =
                "${console.ip} · ${if (console.ps5) "PS5" else "PS4"}"
            val play = { startActivity(RemotePlayActivity.intent(this, console)) }
            row.setOnClickListener { play() }
            row.findViewById<MaterialButton>(R.id.play).setOnClickListener { play() }
            row.findViewById<MaterialButton>(R.id.forgetConsole).setOnClickListener {
                store.remove(console.ip)
                showPaired()
            }
            list.addView(row)
        }
    }

    override fun onDestroy() {
        work.shutdownNow()
        super.onDestroy()
    }

    companion object {
        fun intent(from: android.content.Context) = Intent(from, ConsolesActivity::class.java)
    }
}
