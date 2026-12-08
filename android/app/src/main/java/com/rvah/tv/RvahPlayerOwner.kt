package com.rvah.tv

import android.app.ActivityManager
import android.content.Context
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.media3.common.C
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.TrackGroup
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.VideoSize
import androidx.media3.common.text.CueGroup
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.datasource.ResolvingDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.session.MediaSession
import java.io.File
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.rvah_android.AndroidCore
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePlaybackEvent
import uniffi.rvah_android.ScrobbleChange
import uniffi.rvah_android.ScrobbleTarget

/** What the player screen renders; updated from ExoPlayer callbacks (main thread). */
data class PlayerUi(
    val isPlaying: Boolean = false,
    /** What plays has been ready to show since it was asked for: it started, though the person may have paused it. */
    val ready: Boolean = false,
    val status: String = "",
    val failure: String? = null,
    /** Media buffered ahead of the playhead; only tracked in debug builds. */
    val bufferedAheadMs: Long = 0,
    /** How often this video stopped to buffer after it had started, and for how long in all; see [StallWatch]. */
    val stalls: Int = 0,
    val stalledMs: Long = 0,
    /** What a companion stream is doing, line by line (see [DebugPanel]); empty when it is not shown. */
    val debug: List<String> = emptyList(),
    /** The file's audio tracks this device can play. */
    val audio: List<TrackOption> = emptyList(),
    /** The file's subtitle tracks this device can show, with any added from online. */
    val subtitles: List<TrackOption> = emptyList(),
    /** Subtitles to be found online for what plays. */
    val online: OnlineFind = OnlineFind.Unavailable,
    /** The online file added to this video, by URL. */
    val onlineInUse: String? = null,
    /** Display aspect ratio reported by the decoder, including non-square pixels. */
    val videoAspectRatio: Float? = null,
    /** Text cues currently emitted by Media3; PlayerSurface does not draw them. */
    val subtitleCues: List<String> = emptyList(),
    /** Where the film is, and how long it is; -1 while not known. Read once a second. */
    val positionMs: Long = -1,
    val durationMs: Long = -1,
)

/** Finds subtitle files online for what plays; called on an IO thread. */
fun interface OnlineSubtitles {
    fun find(): List<SubtitleSpec>
}

/** Where looking online for subtitles stands, for this video. */
sealed interface OnlineFind {
    /** Nothing to ask: no subtitles add-on, or not a title it can name. */
    data object Unavailable : OnlineFind
    data object NotYet : OnlineFind
    data object Searching : OnlineFind
    data class Found(val files: List<SubtitleSpec>) : OnlineFind
    data class Failed(val message: String) : OnlineFind
}

/** One track of the playing file, as the Audio or Subtitles menu offers it. */
data class TrackOption(val name: String, val selected: Boolean, val group: TrackGroup, val index: Int)

/** The most `files/playback.log` grows to; it is cut to its newer half then. */
private const val PLAY_LOG_BYTES = 256 * 1024

/** How long a stall's note waits for the companion to say how the stream stands. */
private const val COMPANION_ANSWER_MS = 2_000L

/**
 * Activity-scoped Media3 player. Rust prepares and validates the source;
 * this class plays it and reports session-scoped state back to the core.
 */
class RvahPlayerOwner(
    context: Context,
    private val scope: CoroutineScope,
) : Player.Listener {
    /** Set once the Rust core has opened; callbacks before that are dropped. */
    @Volatile var core: AndroidCore? = null

    var ui by mutableStateOf(PlayerUi())
        private set

    private val requestHeaders = AtomicReference<Map<String, String>>(emptyMap())
    private val httpFactory = DefaultHttpDataSource.Factory().setAllowCrossProtocolRedirects(true)
    // A companion stream is read through a source of its own, which outlives the companion.
    private val dataSourceFactory = ResolvingDataSource.Factory(
        CompanionAwareDataSource.Factory(context, DefaultDataSource.Factory(context, httpFactory)),
    ) { dataSpec -> dataSpec.withAdditionalHeaders(requestHeaders.get()) }

    /** This device's read-ahead budget; see [BufferPlan]. */
    val bufferPlan: BufferPlan = run {
        val activities = context.getSystemService(ActivityManager::class.java)
        val memory = ActivityManager.MemoryInfo().also { activities.getMemoryInfo(it) }
        bufferPlan(Runtime.getRuntime().maxMemory(), memory.totalMem, activities.isLowRamDevice)
            .also { if (BuildConfig.DEBUG) Log.d("rvah", "buffer plan: $it") }
    }
    val player: ExoPlayer = ExoPlayer.Builder(context)
        .setMediaSourceFactory(DefaultMediaSourceFactory(dataSourceFactory))
        .setLoadControl(RvahLoadControl(bufferPlan) { active?.url })
        .build()
        .also {
            it.trackSelectionParameters = it.trackSelectionParameters.withLanguageDefaults()
            it.addListener(this)
        }
    private val mediaSession = MediaSession.Builder(context, player).build()
    @Volatile private var active: PlaybackSpec? = null

    /** The read-ahead budget of what plays, in bytes. */
    val bufferBytes: Int get() = bufferPlan.bytesFor(active?.url)

    private val activities = context.getSystemService(ActivityManager::class.java)
    private var stalls = StallWatch()

    /** Debug builds keep what [note] says here too: the log's buffer does not last a film. */
    private val playLog = File(context.filesDir, "playback.log")
    private val playLogWriter = Dispatchers.IO.limitedParallelism(1)

    /** Debug builds: a line about what plays, for the log and for `files/playback.log`. Never the title. */
    private fun note(line: String) {
        if (!BuildConfig.DEBUG) return
        Log.i("rvah", "play: $line")
        val stamped = "${java.text.SimpleDateFormat("MM-dd HH:mm:ss", java.util.Locale.ROOT).format(java.util.Date())} $line\n"
        // One writer at a time: cutting the file and adding to it must not cross.
        scope.launch(playLogWriter) {
            runCatching {
                if (playLog.length() > PLAY_LOG_BYTES) {
                    playLog.writeText(playLog.readText().takeLast(PLAY_LOG_BYTES / 2).substringAfter('\n'))
                }
                playLog.appendText(stamped)
            }
        }
    }

    /**
     * Stall number [n] has begun: say what the device and the companion
     * looked like, which tells whether Tor, the device's memory or the way
     * between the two apps held the video up (see [stallCause]).
     */
    private fun noteStall(n: Int) {
        ui = ui.copy(stalls = n)
        if (!BuildConfig.DEBUG) return
        val memory = ActivityManager.MemoryInfo().also { activities.getMemoryInfo(it) }
        val runtime = Runtime.getRuntime()
        val heapUsed = runtime.totalMemory() - runtime.freeMemory()
        val position = player.currentPosition
        val stream = active?.companionStream
        val channel = companion
        scope.launch {
            val read: CompanionRead? = if (stream == null || channel == null) {
                null
            } else {
                // A companion that hangs keeps its caller waiting for good:
                // the call is left behind after two seconds, and the line
                // says that no answer came.
                val asked = async(Dispatchers.IO) {
                    val answer = runCatching { channel.call("status", stream) }.getOrNull()
                    (answer as? CompanionAnswer.Json)?.let { CompanionRead.parse(it.json) }
                }
                withTimeoutOrNull(COMPANION_ANSWER_MS) { asked.await() }
            }
            val snapshot = StallSnapshot(
                position, heapUsed, runtime.maxMemory(), memory.availMem, memory.lowMemory,
                fromCompanion = stream != null, companion = read,
            )
            note(stallBegan(n, snapshot))
        }
    }
    private var progressJob: Job? = null
    /** What scrobbling add-ons hear about, for a title they can name; else null. */
    private var scrobbleTarget: ScrobbleTarget? = null
    private var scrobbles = ScrobbleState()
    private var finder: OnlineSubtitles? = null
    /** Whether this video's tracks were checked for English subtitles yet. */
    private var checkedForEnglish = false
    /** An online file just added, to pick once the player lists it. */
    private var pendingOnline: SubtitleSpec? = null

    /** The way to the companion app, which is told to stop a stream when playback leaves it. */
    @Volatile var companion: CompanionChannel? = null

    /** Whether a companion stream's details are shown over the player: the person's setting. */
    @Volatile var streamDetails: () -> Boolean = { false }

    /** When the try that led to what plays began, on the clock of [SystemClock.elapsedRealtime]. */
    @Volatile var tryBeganAtMs = 0L
    private var handedOverAtMs: Long? = null
    private var firstPictureAtMs: Long? = null
    private var detailsJob: Job? = null

    /**
     * While [spec] is a companion stream and the details are switched on,
     * read its status once a second and turn it into the lines the player
     * screen shows. The companion is asked off the main thread and given two
     * seconds; one that hangs is not asked again until it has answered, so
     * that hung calls do not pile up, and the lines say that no answer came.
     */
    private fun watchStream(spec: PlaybackSpec) {
        detailsJob?.cancel()
        detailsJob = null
        val stream = spec.companionStream ?: return
        val channel = companion ?: return
        detailsJob = scope.launch {
            watchStreamDetails(
                ask = {
                    withContext(Dispatchers.IO) {
                        StreamRead.of(runCatching { channel.call("status", stream) }.getOrNull(), SystemClock.elapsedRealtime())
                    }
                },
                shown = { streamDetails() },
                clock = {
                    StartClock(
                        tryBeganMs = tryBeganAtMs.takeIf { it > 0 } ?: requestedAtMs,
                        handedOverMs = handedOverAtMs,
                        firstPictureMs = firstPictureAtMs,
                    )
                },
                player = { PlayerNumbers(player.totalBufferedDuration, bufferBytes, ui.stalls) },
                nowMs = { SystemClock.elapsedRealtime() },
                show = { lines -> ui = ui.copy(debug = lines) },
            )
        }
    }

    /** The companion's stream this player holds, if it plays one. Readable from any thread. */
    val companionStream: String? get() = active?.companionStream

    /**
     * Whether an enabled add-on may use the companion app, as of the last
     * time the add-ons were listed: while it is so, the activity keeps the
     * companion's Tor running.
     */
    @Volatile var companionWanted = false

    /** Stop the companion's stream when playback moves from [previous] to [next]; the player is left when [next] is null. */
    private fun leaveCompanionStream(previous: PlaybackSpec?, next: PlaybackSpec?) {
        val stream = streamToStop(previous, next) ?: return
        val companion = companion ?: return
        // On the queue every prepare waits for: a stop sent late would take away a
        // stream that was prepared again under the same id. The queue outlives the
        // activity, so it is still sent when that and its scope are going away.
        RealAheadQueue.run { companion.call("stop", stream) }
    }

    /** Debug builds: when what plays was asked for, and whether its first picture was logged. */
    private var requestedAtMs = 0L
    private var firstPictureSaid = true

    /** [requestedAtMs]: when Play was pressed, on the elapsed-time clock; debug builds log the first picture from it. */
    fun play(
        spec: PlaybackSpec,
        scrobble: ScrobbleTarget? = null,
        online: OnlineSubtitles? = null,
        requestedAtMs: Long? = null,
    ) {
        this.requestedAtMs = requestedAtMs ?: 0
        firstPictureSaid = requestedAtMs == null
        leaveCompanionStream(active, spec)
        active = spec
        handedOverAtMs = SystemClock.elapsedRealtime()
        firstPictureAtMs = null
        watchStream(spec)
        scrobbleTarget = scrobble
        scrobbles = ScrobbleState()
        finder = online
        checkedForEnglish = false
        pendingOnline = null
        stalls = StallWatch()
        note("playing ${if (spec.companionStream != null) "a companion stream" else "a ${spec.protocol} stream"}, budget ${formatBytes(bufferPlan.bytesFor(spec.url).toLong())}")
        ui = PlayerUi(status = "Buffering…", online = if (online != null) OnlineFind.NotYet else OnlineFind.Unavailable)
        requestHeaders.set(spec.headers)
        // Each video starts from the language defaults, whatever was picked for the last.
        player.trackSelectionParameters = player.trackSelectionParameters
            .forNewVideo(silent = BuildConfig.DEBUG && DebugSilence.on)
        report(NativePlaybackEvent.Preparing)
        player.setMediaItem(spec.toMediaItem(), spec.resumePositionMs)
        player.prepare()
        player.play()
        progressJob?.cancel()
        progressJob = scope.launch {
            while (isActive) {
                delay(1_000)
                ui = ui.copy(
                    positionMs = player.currentPosition,
                    durationMs = player.duration.takeIf { it != C.TIME_UNSET } ?: -1,
                )
                if (BuildConfig.DEBUG) {
                    ui = ui.copy(
                        bufferedAheadMs = player.totalBufferedDuration,
                        stalledMs = stalls.stalledMs(SystemClock.elapsedRealtime()),
                    )
                }
                if (player.isPlaying) reportPlaying()
            }
        }
    }

    /** Show a failure that happened before the player got a source. */
    fun fail(message: String) {
        ui = PlayerUi(failure = message)
    }

    fun togglePlayPause() {
        if (player.isPlaying) player.pause() else player.play()
    }

    fun seekBy(deltaMs: Long) {
        val duration = player.duration.takeIf { it != C.TIME_UNSET } ?: Long.MAX_VALUE
        player.seekTo((player.currentPosition + deltaMs).coerceIn(0L, duration))
    }

    /** Play [option]'s track: an audio track, or subtitles (turning them on). */
    fun select(option: TrackOption) {
        player.trackSelectionParameters = player.trackSelectionParameters.buildUpon()
            .setTrackTypeDisabled(option.group.type, false)
            .setOverrideForType(TrackSelectionOverride(option.group, option.index))
            .build()
    }

    /** Look for subtitles online, once per video; [then] gets what was found. */
    fun findOnline(then: (List<SubtitleSpec>) -> Unit = {}) {
        val find = finder ?: return
        when (val state = ui.online) {
            is OnlineFind.Found -> return then(state.files)
            OnlineFind.Searching -> return
            else -> {}
        }
        val session = active?.sessionId
        ui = ui.copy(online = OnlineFind.Searching)
        scope.launch {
            val result = runCatching { withContext(Dispatchers.IO) { find.find() } }
            if (active?.sessionId != session) return@launch
            result
                .onSuccess { files ->
                    ui = ui.copy(online = OnlineFind.Found(files))
                    then(files)
                }
                .onFailure { ui = ui.copy(online = OnlineFind.Failed(it.userMessage())) }
        }
    }

    /**
     * Add [file] to the video (in place of an online file added before) and
     * pick it once it loads. The player prepares again from where it is.
     */
    fun useOnline(file: SubtitleSpec) {
        val spec = active ?: return
        val previous = ui.onlineInUse
        val withFile = spec.copy(subtitles = spec.subtitles.filterNot { it.url == previous } + file)
        active = withFile
        pendingOnline = file
        // Preparing again buffers again, which is no stall.
        stalls.seeked()
        ui = ui.copy(onlineInUse = file.url, subtitleCues = emptyList())
        val resumeAt = player.currentPosition
        val keepPlaying = player.playWhenReady
        player.trackSelectionParameters = player.trackSelectionParameters.buildUpon()
            .clearOverridesOfType(C.TRACK_TYPE_TEXT)
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
            .setPreferredTextLanguage(file.language)
            .build()
        player.setMediaItem(withFile.toMediaItem(preferredSubtitleUrl = file.url), resumeAt)
        player.prepare()
        player.playWhenReady = keepPlaying
    }

    fun subtitlesOff() {
        player.trackSelectionParameters = player.trackSelectionParameters.buildUpon()
            .clearOverridesOfType(C.TRACK_TYPE_TEXT)
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
            .build()
    }

    fun stop() {
        progressJob?.cancel()
        detailsJob?.cancel()
        detailsJob = null
        scrobble(scrobbles.stopped())
        scrobbleTarget = null
        val session = active
        active = null
        player.stop()
        leaveCompanionStream(session, null)
        ui = PlayerUi()
        if (session != null) {
            val core = core ?: return
            scope.launch(Dispatchers.IO) { runCatching { core.stopPlayback(session.sessionId) } }
        }
    }

    /** End a web source's session with its web player: Media3 has nothing to stop. */
    fun endWebSession(sessionId: ULong) {
        val core = core ?: return
        scope.launch(Dispatchers.IO) { runCatching { core.stopPlayback(sessionId) } }
    }

    override fun onPlaybackStateChanged(state: Int) {
        when (state) {
            Player.STATE_BUFFERING -> {
                ui = ui.copy(status = "Buffering…")
                report(NativePlaybackEvent.Buffering)
                // A video that waits while paused keeps nobody waiting.
                if (player.playWhenReady && stalls.buffering(SystemClock.elapsedRealtime())) noteStall(stalls.count)
            }
            Player.STATE_READY -> {
                stalls.ready(SystemClock.elapsedRealtime())?.let { lasted ->
                    ui = ui.copy(stalls = stalls.count, stalledMs = stalls.totalMs)
                    note(stallEnded(stalls.count, lasted, stalls.count, stalls.totalMs))
                }
                ui = ui.copy(ready = true, status = if (player.isPlaying) "" else "Paused")
                if (player.isPlaying) reportPlaying() else reportPaused()
            }
            Player.STATE_ENDED -> {
                ui = ui.copy(isPlaying = false, status = "Finished")
                scrobble(scrobbles.stopped())
                report(NativePlaybackEvent.Ended(player.currentPosition.toULong(), durationMs()))
            }
        }
    }

    override fun onPositionDiscontinuity(oldPosition: Player.PositionInfo, newPosition: Player.PositionInfo, reason: Int) {
        if (reason == Player.DISCONTINUITY_REASON_SEEK || reason == Player.DISCONTINUITY_REASON_SEEK_ADJUSTMENT) {
            stalls.seeked()
            // Where every seek went, as the player has it: the position on screen is read once a second.
            note(seekLine(oldPosition.positionMs, newPosition.positionMs, reason == Player.DISCONTINUITY_REASON_SEEK_ADJUSTMENT))
            ui = ui.copy(positionMs = newPosition.positionMs)
        }
    }

    override fun onRenderedFirstFrame() {
        if (firstPictureAtMs == null) firstPictureAtMs = SystemClock.elapsedRealtime()
        if (!BuildConfig.DEBUG || firstPictureSaid) return
        firstPictureSaid = true
        Log.i("rvah", "play: first picture after ${SystemClock.elapsedRealtime() - requestedAtMs} ms")
    }

    override fun onIsPlayingChanged(isPlaying: Boolean) {
        val ready = player.playbackState == Player.STATE_READY
        val status = when {
            isPlaying -> ""
            ready -> "Paused"
            else -> ui.status
        }
        ui = ui.copy(isPlaying = isPlaying, status = status)
        if (isPlaying) reportPlaying() else if (ready) reportPaused()
        // A stall while buffering is not a pause.
        if (isPlaying) scrobble(scrobbles.playing()) else if (ready) scrobble(scrobbles.paused())
    }

    /** Tell scrobbling add-ons, off the main thread; failures only reach the log. */
    private fun scrobble(change: ScrobbleChange?) {
        val target = scrobbleTarget ?: return
        val core = core ?: return
        change ?: return
        val progress = scrobbleProgress(player.currentPosition, durationMs()?.toLong())
        scope.launch(Dispatchers.IO) {
            runCatching { core.scrobble(change, target, progress) }
                .onSuccess { failed -> if (BuildConfig.DEBUG && failed.isNotEmpty()) Log.d("rvah", "scrobble $change: $failed") }
        }
    }

    override fun onPlayerError(error: PlaybackException) {
        val message = when (error.errorCode) {
            PlaybackException.ERROR_CODE_IO_BAD_HTTP_STATUS -> "The video server rejected the request."
            PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED -> "The video network connection failed."
            PlaybackException.ERROR_CODE_DECODING_FAILED -> "This device could not decode the video."
            else -> "Playback failed: ${error.errorCodeName}"
        }
        ui = ui.copy(isPlaying = false, failure = message)
        report(NativePlaybackEvent.Error(message))
    }

    /** The menus' choices; debug builds also log each file's tracks, selected ones starred. */
    override fun onTracksChanged(tracks: Tracks) {
        ui = ui.copy(audio = options(tracks, C.TRACK_TYPE_AUDIO), subtitles = options(tracks, C.TRACK_TYPE_TEXT))
        // An online file just added: pick it as soon as it is listed.
        pendingOnline?.let { wanted ->
            ui.subtitles.firstOrNull {
                val format = it.group.getFormat(it.index)
                subtitleTrackMatches(format.id, format.language, format.label, wanted)
            }?.let {
                pendingOnline = null
                select(it)
            }
        }
        // No English subtitles in the file: look online, once per video.
        if (!checkedForEnglish && finder != null && !tracks.isEmpty) {
            checkedForEnglish = true
            val english = tracks.groups.any { group ->
                group.type == C.TRACK_TYPE_TEXT &&
                    (0 until group.length).any { group.getTrackFormat(it).language?.startsWith(PREFERRED_LANGUAGE) == true }
            }
            if (!english) findOnline { files -> files.firstOrNull { it.language.startsWith(PREFERRED_LANGUAGE) }?.let(::useOnline) }
        }
        if (!BuildConfig.DEBUG) return
        for ((type, name) in listOf(C.TRACK_TYPE_AUDIO to "audio", C.TRACK_TYPE_TEXT to "subtitles")) {
            val line = tracks.groups.filter { it.type == type }.flatMap { group ->
                (0 until group.length).map { i ->
                    val format = group.getTrackFormat(i)
                    val default = if (format.selectionFlags and C.SELECTION_FLAG_DEFAULT != 0) " default" else ""
                    val forced = if (format.selectionFlags and C.SELECTION_FLAG_FORCED != 0) " forced" else ""
                    val mark = if (group.isTrackSelected(i)) "*" else ""
                    "$mark${format.language ?: "und"}${format.label?.let { " \"$it\"" } ?: ""}$default$forced"
                }
            }
            Log.d("rvah", "$name: ${line.joinToString(", ").ifEmpty { "none" }}")
        }
    }

    override fun onVideoSizeChanged(videoSize: VideoSize) {
        val ratio = if (videoSize.width > 0 && videoSize.height > 0) {
            videoSize.width.toFloat() * videoSize.pixelWidthHeightRatio / videoSize.height.toFloat()
        } else {
            null
        }
        ui = ui.copy(videoAspectRatio = ratio?.takeIf { it.isFinite() && it > 0f })
    }

    override fun onCues(cueGroup: CueGroup) {
        ui = ui.copy(subtitleCues = cueGroup.cues.mapNotNull { it.text?.toString() })
    }

    private fun options(tracks: Tracks, type: Int): List<TrackOption> {
        val playable = tracks.groups.filter { it.type == type }.flatMap { group ->
            (0 until group.length).filter { group.isTrackSupported(it) }.map { i ->
                val format = group.getTrackFormat(i)
                val name = trackName(
                    format.language,
                    format.label,
                    if (type == C.TRACK_TYPE_AUDIO) format.channelCount else 0,
                    forced = format.selectionFlags and C.SELECTION_FLAG_FORCED != 0,
                )
                TrackOption(name, group.isTrackSelected(i), group.mediaTrackGroup, i)
            }
        }
        return playable.zip(distinctNames(playable.map { it.name })) { option, name -> option.copy(name = name) }
    }

    private fun durationMs(): ULong? = player.duration
        .takeIf { it != C.TIME_UNSET && it >= 0 }
        ?.toULong()

    private fun reportPlaying() = report(
        NativePlaybackEvent.Playing(player.currentPosition.toULong(), durationMs()),
    )

    private fun reportPaused() = report(
        NativePlaybackEvent.Paused(player.currentPosition.toULong(), durationMs()),
    )

    private fun report(event: NativePlaybackEvent) {
        val session = active ?: return
        val core = core ?: return
        scope.launch(Dispatchers.IO) {
            // Losing one progress report is harmless; the next one carries the position.
            runCatching { core.reportPlaybackEvent(session.sessionId, event) }
        }
    }

    fun release() {
        progressJob?.cancel()
        detailsJob?.cancel()
        leaveCompanionStream(active, null)
        active = null
        mediaSession.release()
        player.release()
    }
}
