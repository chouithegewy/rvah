package com.rvah.tor
import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.widget.*
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

class MainActivity : Activity() {
    private val executor = Executors.newSingleThreadScheduledExecutor()
    private lateinit var torLine: TextView
    private lateinit var streamLine: TextView
    private lateinit var log: TextView
    private val changes = ArrayDeque<String>()
    private var lastStatus = ""
    private lateinit var debug: DebugPlayback
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        startForegroundService(Intent(this, TorService::class.java))
        val body = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(32, 20, 32, 20) }
        setContentView(ScrollView(this).apply { addView(body) })
        fun text(value: String) = TextView(this).apply { text = value; textSize = 19f; body.addView(this) }
        text("RVAH Tor")
        torLine = text("Tor · starting")
        streamLine = text("No stream")
        val prefs = getSharedPreferences("settings", MODE_PRIVATE)
        fun setting(label: String, values: List<Int>, key: String, update: (Int) -> Unit) {
            text(label)
            body.addView(Spinner(this).apply {
                adapter = ArrayAdapter(this@MainActivity, android.R.layout.simple_spinner_dropdown_item, listOf("Automatic") + values.map { if (key == "budget") "$it MiB" else "$it tunnels" })
                val current = prefs.getLong(key, 0).toInt()
                setSelection(if (current == 0) 0 else values.indexOf(current) + 1)
                onItemSelectedListener = object : android.widget.AdapterView.OnItemSelectedListener {
                    override fun onNothingSelected(parent: android.widget.AdapterView<*>?) {}
                    override fun onItemSelected(parent: android.widget.AdapterView<*>?, view: android.view.View?, position: Int, id: Long) {
                        val chosen = if (position == 0) 0 else values[position - 1]
                        // Core loads saved settings when it starts. Ignore the initial
                        // selection callback so it cannot race a later control request.
                        if (prefs.getLong(key, 0) != chosen.toLong()) {
                            prefs.edit().putLong(key, chosen.toLong()).apply()
                            executor.execute { update(chosen) }
                        }
                    }
                }
            })
        }
        setting("Cache size", listOf(64, 128, 256, 512), "budget") { value -> Core.get(this).setBudget(if (value == 0) null else (value.toULong() * 1048576u)) }
        setting("Tunnel pool", listOf(8, 16, 32), "pool") { value -> Core.get(this).setPool(if (value == 0) null else value.toUInt()) }
        // A stream starts with its pool and opens more while the film is short and every
        // tunnel carries a peer: one peer to a tunnel. Automatic is 256.
        setting("Most tunnels", listOf(64, 128, 256, 512), "pool_max") { value -> Core.get(this).setPoolMax(if (value == 0) null else value.toUInt()) }
        body.addView(Button(this).apply { text = "Clear cache"; setOnClickListener { executor.execute { Core.get(this@MainActivity).clearCache() } } })
        debug = DebugPlayback(this, body)
        debug.accept(intent)
        log = text("")
        executor.scheduleWithFixedDelay({
            try {
                val core = Core.peek()
                if (core == null) { runOnUiThread { torLine.text = "Tor · stopped"; streamLine.text = "No stream" }; return@scheduleWithFixedDelay }
                val tor = JSONObject(core.torStatusJson())
                val streams = JSONObject(core.listJson()).getJSONArray("streams")
                val status = if (streams.length() > 0) streams.getJSONObject(0) else null
                val line = status?.let(StatusFormat::line) ?: "No stream"
                runOnUiThread {
                    torLine.text = "Tor · " + if (tor.optBoolean("ready")) "connected" else "${tor.optInt("progress")}%"
                    streamLine.text = line
                    if (line != lastStatus) {
                        lastStatus = line; changes.addLast(line)
                        while (changes.size > 50) changes.removeFirst()
                        log.text = changes.joinToString("\n")
                    }
                    debug.status(status)
                }
            } catch (_: Exception) { runOnUiThread { torLine.text = "Tor · unavailable" } }
        }, 0, 1, TimeUnit.SECONDS)
    }
    override fun onNewIntent(intent: Intent) { super.onNewIntent(intent); setIntent(intent); debug.accept(intent) }
    override fun onDestroy() { executor.shutdownNow(); debug.close(); super.onDestroy() }
}
