package com.rvah.tor
import android.app.Activity
import android.content.*
import android.net.Uri
import android.os.*
import android.util.Log
import android.view.SurfaceView
import android.widget.*
import androidx.media3.common.*
import androidx.media3.exoplayer.ExoPlayer
import org.json.JSONObject
import java.util.concurrent.Executors

/** Test-only controls. Runtime hashes, names, URIs and exception details are never logged. */
class DebugPlayback(private val activity: Activity, body: LinearLayout) {
    private val executor = Executors.newSingleThreadExecutor()
    private val handler = Handler(Looper.getMainLooper())
    private val metrics = TextView(activity)
    private val input = EditText(activity).apply { hint = "Test info hash"; isSingleLine = true }
    private val surface = SurfaceView(activity)
    @Volatile private var closed = false
    private var player: ExoPlayer? = null
    private var streamId: String? = null
    private var pending = false
    // The player opens the stream as soon as its file is known, without waiting for "ready".
    private var openEarly = false
    private var playingSeen = false
    // While a test stream waits to start, its status is read ten times a second: the activity's own loop reads once a second.
    private val watchPending = object : Runnable {
        override fun run() {
            val id = streamId
            if (closed || !pending || id == null) return
            executor.execute {
                val status = try { JSONObject(Core.get(activity).statusJson(id)) } catch (_: Exception) { null }
                if (status != null && !status.has("error")) activity.runOnUiThread { status(status) }
            }
            handler.postDelayed(this, 100)
        }
    }
    private var external = false
    private var externalPackage: String? = null
    private var rendered = 0L
    private var dropped = 0L
    private var stalls = 0
    private var seekBuffers = 0
    private var stallMs = 0L
    private var bufferingSince = 0L
    private var bufferingForSeek = false
    private var started = 0L
    private var firstFrame = 0L
    private var seekAfterMs = -1L
    private var seekToMs = 0L
    private var seekDone = false
    private var playLimitMs = 120_000L
    private var runtimeS = 0
    private var prepareStarted = 0L
    private var cacheBytes = 0L
    private var cacheCapBytes = 0L
    private var tunnels = 0
    private var ejected = 0
    private var swaps = 0
    private var wastedBytes = 0L
    private var wastedRaceBytes = 0L
    private var wastedCancelledBytes = 0L
    private var repeatedBlocks = 0L
    private var peersLive = 0
    private var urgency = ""
    private var playerLeadS = 0.0
    private var bufferedS = 0.0
    @Volatile private var seekStarted = 0L
    @Volatile private var seekLatencyMs = -1L
    private var state = Player.STATE_IDLE
    private var everReady = false
    private val tick = object : Runnable {
        override fun run() {
            player?.let { p ->
                p.videoDecoderCounters?.let { it.ensureUpdated(); rendered = it.renderedOutputBufferCount.toLong(); dropped = it.droppedBufferCount.toLong() }
                val elapsed = SystemClock.elapsedRealtime() - started
                if (!seekDone && seekAfterMs >= 0 && elapsed >= seekAfterMs) { seekDone = true; seekStarted = SystemClock.elapsedRealtime(); p.seekTo(seekToMs); emit("seek", p.currentPosition) }
                val json = JSONObject().put("event", "sample").put("elapsed_ms", elapsed).put("position_ms", p.currentPosition).put("duration_ms", p.duration).put("rendered_frames", rendered).put("dropped_frames", dropped).put("stalls", stalls).put("seek_buffers", seekBuffers).put("stall_ms", stallMs + if (bufferingSince>0 && !bufferingForSeek) SystemClock.elapsedRealtime()-bufferingSince else 0L).put("state", state).put("first_frame_ms", firstFrame).put("seek_latency_ms", seekLatencyMs).put("cache_bytes", cacheBytes).put("cache_cap_bytes", cacheCapBytes).put("tunnels", tunnels).put("tunnels_ejected", ejected).put("swaps", swaps).put("wasted_bytes", wastedBytes).put("wasted_race_bytes", wastedRaceBytes).put("wasted_cancelled_bytes", wastedCancelledBytes).put("repeated_blocks", repeatedBlocks).put("peers_live", peersLive).put("urgency", urgency).put("player_lead_s", playerLeadS).put("buffered_s", bufferedS)
                metrics.text = json.toString()
                Log.i("RVAHTorTest", json.toString())
                if (elapsed >= playLimitMs) {
                    json.put("event", "summary")
                    Log.i("RVAHTorTest", json.toString())
                    stop()
                }
            }
            handler.postDelayed(this, 1000)
        }
    }
    init {
        body.addView(input)
        body.addView(Button(activity).apply { text = "Play test stream"; setOnClickListener { prepare(input.text.toString(), true) } })
        body.addView(Button(activity).apply { text = "Play test here (silent)"; setOnClickListener { prepare(input.text.toString(), false) } })
        body.addView(Button(activity).apply { text = "Seek +60 s"; setOnClickListener { player?.let { it.seekTo(it.currentPosition + 60_000) } } })
        body.addView(surface, LinearLayout.LayoutParams(-1, 300))
        body.addView(metrics)
        handler.post(tick)
    }
    private val releaseTestScreen = Runnable {
        if (player == null) activity.window.clearFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
    }
    fun accept(launcherIntent: Intent) {
        val intent = DebugControlReceiver.consume() ?: return
        if (intent.hasExtra("debug_hold_awake_ms")) {
            activity.window.addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            handler.removeCallbacks(releaseTestScreen)
            handler.postDelayed(releaseTestScreen, intent.getLongExtra("debug_hold_awake_ms", 0).coerceIn(1000, 1_800_000))
        }
        runtimeS = intent.getIntExtra("debug_runtime_s", runtimeS).coerceAtLeast(0)
        if (intent.hasExtra("debug_pool")) {
            val count=intent.getIntExtra("debug_pool",0)
            if (count >= 4 && (count and (count - 1)) == 0) Core.get(activity).setPool(count.toUInt())
        }
        if (intent.hasExtra("debug_cache_mib")) {
            val mib=intent.getLongExtra("debug_cache_mib",0)
            if (mib == 0L || mib in 32L..512L) Core.get(activity).setBudget(mib.takeIf { it>0 }?.toULong()?.times(1048576uL))
        }
        val signatureResult=activity.packageManager.checkSignatures(activity.packageName,"com.rvah.tv.debug")
        val matches=signatureResult == android.content.pm.PackageManager.SIGNATURE_MATCH
        Log.i("RVAHTorTest",JSONObject().put("event","control").put("host_signature_match",matches).put("host_signature_result",signatureResult).toString())
        playLimitMs = intent.getLongExtra("debug_play_ms", playLimitMs).coerceIn(1000, 1_800_000)
        openEarly = intent.getBooleanExtra("debug_open_early", false)
        if (intent.hasExtra("debug_seek_ms")) {
            val position = intent.getLongExtra("debug_seek_ms", 0).coerceAtLeast(0)
            seekToMs = position
            seekAfterMs = intent.getLongExtra("debug_seek_after_ms", -1)
            seekDone = false
            if (seekAfterMs < 0) { seekStarted = SystemClock.elapsedRealtime(); player?.seekTo(position) }
        }
        intent.getStringExtra("debug_hash")?.let {
            externalPackage = intent.getStringExtra("debug_external_package")
            prepare(it, externalPackage != null)
        }
        if (intent.getBooleanExtra("debug_stop", false)) stop()
    }
    private fun prepare(hash: String, useExternal: Boolean) {
        if (closed) return
        if (!Regex("[0-9a-fA-F]{40}").matches(hash)) { metrics.text = "Enter a 40-character hexadecimal info hash"; return }
        pending = false
        player?.release(); player = null
        external = useExternal
        prepareStarted = SystemClock.elapsedRealtime()
        activity.startForegroundService(Intent(activity, TorService::class.java))
        executor.execute {
            if (closed) return@execute
            try {
                val previous = streamId
                if (previous != null) Core.get(activity).stop(previous)
                val request = JSONObject().put("info_hash", hash).put("name", "Test stream").put("season", JSONObject.NULL).put("episode", JSONObject.NULL).put("runtime_s", if (runtimeS>0) runtimeS else JSONObject.NULL).put("trackers", org.json.JSONArray())
                val result = JSONObject(Core.get(activity).prepareJson(request.toString()))
                activity.runOnUiThread {
                    if (closed) {
                        if (result.has("stream_id")) Thread({ Core.peek()?.stop(result.getString("stream_id")) }, "test-cleanup").start()
                        return@runOnUiThread
                    }
                    if (result.has("stream_id")) { streamId = result.getString("stream_id"); pending = true; emit("prepared", 0); handler.removeCallbacks(watchPending); handler.post(watchPending) }
                    else { metrics.text = "Prepare failed: ${result.optJSONObject("error")?.optString("code")}"; emit("prepare_failed", 0) }
                }
            } catch (_: Exception) { activity.runOnUiThread { metrics.text = "Prepare failed"; emit("prepare_failed", 0) } }
        }
    }
    fun status(status: JSONObject?) {
        cacheBytes = status?.optLong("cache_bytes") ?: 0
        cacheCapBytes = status?.optLong("cache_cap_bytes") ?: 0
        tunnels = status?.optInt("tunnels") ?: 0
        ejected = status?.optInt("tunnels_ejected") ?: 0
        swaps = status?.optInt("swaps") ?: 0
        wastedBytes = status?.optLong("wasted_bytes") ?: 0
        wastedRaceBytes = status?.optLong("wasted_race_bytes") ?: 0
        wastedCancelledBytes = status?.optLong("wasted_cancelled_bytes") ?: 0
        repeatedBlocks = status?.optLong("repeated_blocks") ?: 0
        peersLive = status?.optInt("peers_live") ?: 0
        urgency = status?.optString("urgency") ?: ""
        playerLeadS = status?.optDouble("player_lead_s") ?: 0.0
        bufferedS = status?.optDouble("buffered_s") ?: 0.0
        if (!pending || status == null || status.optString("stream_id") != streamId) return
        val ready = status.optString("state") == "ready"
        if (!ready && !(openEarly && !status.isNull("file_bytes"))) return
        pending = false
        emit(if (ready) "ready" else "file_known", 0)
        val uri = Uri.parse("content://com.rvah.tor.stream/stream/$streamId")
        if (external) {
            try { activity.startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(uri, "video/*").addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION).apply { clipData = ClipData.newRawUri("Stream", uri); externalPackage?.let { setPackage(it) } }) }
            catch (_: ActivityNotFoundException) { metrics.text = "No video player installed" }
        } else {
            rendered = 0; dropped = 0; stalls = 0; seekBuffers = 0; stallMs = 0; bufferingSince = 0; bufferingForSeek = false; firstFrame = 0; seekLatencyMs = -1; seekStarted = 0; everReady = false; playingSeen = false; started = SystemClock.elapsedRealtime()
            activity.window.addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            player = ExoPlayer.Builder(activity).build().also { p ->
                // Tests never request audio focus or emit audio; TV volume is untouched.
                p.trackSelectionParameters = p.trackSelectionParameters.buildUpon().setTrackTypeDisabled(C.TRACK_TYPE_AUDIO, true).build()
                p.volume = 0f
                p.setVideoSurfaceView(surface)
                p.setVideoFrameMetadataListener { presentationUs, _, _, _ ->
                    if (seekStarted > 0 && kotlin.math.abs(presentationUs / 1000 - seekToMs) < 3000) {
                        seekLatencyMs = SystemClock.elapsedRealtime() - seekStarted
                        seekStarted = 0
                        Log.i("RVAHTorTest", JSONObject().put("event", "seek_frame").put("seek_latency_ms", seekLatencyMs).put("position_ms", presentationUs / 1000).toString())
                    }
                }
                p.addListener(object : Player.Listener {
                    override fun onPlaybackStateChanged(playbackState: Int) {
                        state = playbackState
                        if (playbackState == Player.STATE_BUFFERING && everReady && bufferingSince == 0L) {
                            bufferingSince = SystemClock.elapsedRealtime()
                            bufferingForSeek = seekStarted > 0
                            if (bufferingForSeek) seekBuffers++ else stalls++
                        }
                        if (playbackState == Player.STATE_READY) {
                            if (bufferingSince>0 && !bufferingForSeek) stallMs += SystemClock.elapsedRealtime()-bufferingSince
                            bufferingSince = 0
                            everReady = true
                        }
                        emit("state", p.currentPosition)
                    }
                    override fun onRenderedFirstFrame() { if (firstFrame == 0L) firstFrame = SystemClock.elapsedRealtime() - started; surface.requestRectangleOnScreen(android.graphics.Rect(0, 0, surface.width, surface.height), true); emit("first_frame", p.currentPosition) }
                    override fun onIsPlayingChanged(isPlaying: Boolean) { if (isPlaying && !playingSeen) { playingSeen = true; emit("playing", p.currentPosition) } }
                    override fun onPlayerError(error: PlaybackException) { Log.i("RVAHTorTest", JSONObject().put("event", "player_error").put("code", error.errorCode).toString()) }
                })
                p.setMediaItem(MediaItem.fromUri(uri)); p.prepare(); p.play()
                emit("player_started", 0)
            }
        }
    }
    private fun emit(event: String, position: Long) { Log.i("RVAHTorTest", JSONObject().put("event", event).put("position_ms", position).put("from_prepare_ms", if(prepareStarted>0) SystemClock.elapsedRealtime()-prepareStarted else 0).toString()) }
    private fun stop() {
        externalPackage = null
        handler.removeCallbacks(releaseTestScreen)
        pending = false
        player?.release(); player = null
        activity.window.clearFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        streamId?.let { id -> executor.execute { Core.peek()?.stop(id) } }
        streamId = null
    }
    fun close() { closed = true; handler.removeCallbacksAndMessages(null); stop(); executor.shutdown() }
}
