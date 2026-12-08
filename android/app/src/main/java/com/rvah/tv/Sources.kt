package com.rvah.tv

import android.os.Handler
import android.os.Looper
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.tv.material3.Button
import androidx.tv.material3.Text
import java.util.concurrent.CancellationException
import java.util.concurrent.Executors
import uniffi.rvah_android.AddonRecord
import uniffi.rvah_android.AndroidCore
import uniffi.rvah_android.AndroidCoreException
import uniffi.rvah_android.AndroidCoreInterface
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePreparedPlayback
import uniffi.rvah_android.ReleaseRecord
import uniffi.rvah_android.ReleasesListener
import uniffi.rvah_android.ScrobbleTarget
import kotlin.concurrent.thread
import uniffi.rvah_android.SourceQuery

/** What a Sources screen finds releases of: a film or an episode. */
internal data class SourcesTarget(
    /** The add-on and item the releases are of; progress is kept under them. */
    val titleAddonId: String,
    val titleItemId: String,
    /** "Acme Corp · S01E02" */
    val heading: String,
    val query: SourceQuery,
    /** How scrobbling add-ons name it, when it has a TMDB id. */
    val scrobble: ScrobbleTarget? = null,
    /** Its running time in seconds, when the details say: a debrid add-on hears it with a release. */
    val runtimeSecs: UInt? = null,
)

private val mainThread by lazy { Handler(Looper.getMainLooper()) }

/** Run [change] on the main thread, where Compose state is written. */
internal fun postToMain(change: () -> Unit) {
    mainThread.post(change)
}

/** A release chosen to play, through a debrid add-on. */
internal data class ReleasePick(val debridId: String, val release: ReleaseRecord, val target: SourcesTarget)

/** A release that was prepared and played, and then did not start, with the sentence for it. */
internal class StartFailure(val release: ReleaseRecord, val reason: String)

/**
 * At most this many releases are tried for one choice: the one chosen and
 * up to 40 more. Debrid services refuse many releases outright, so a short
 * run often ends before reaching one that plays.
 */
internal const val RELEASES_PER_CHOICE = 41

/** The least time from the start of one try to the start of the next. */
internal const val TRY_SPACING_MS = 1_000L

/** How long to wait out a busy service before asking again, in turn. */
internal val BUSY_WAITS_MS = listOf(2_000L, 4_000L, 8_000L)

/** Time, for the tries: a clock and a way to wait. */
internal interface Pacing {
    fun now(): Long
    fun pause(millis: Long)
}

internal object RealPacing : Pacing {
    override fun now() = System.nanoTime() / 1_000_000
    override fun pause(millis: Long) = Thread.sleep(millis)
}

/**
 * Work on streams begun before Play, one piece at a time and in the order
 * it was asked. The companion app runs one stream at a time, and the core
 * one playback session: a stream begun ahead is stopped before another is
 * begun, and all of it is over before the player prepares anything.
 */
internal interface AheadQueue {
    fun run(work: () -> Unit)

    /** Returns once everything asked so far has run. Call off the main thread. */
    fun settle()
}

internal object RealAheadQueue : AheadQueue {
    private val worker = Executors.newSingleThreadExecutor { Thread(it, "rvah-prepare-ahead").apply { isDaemon = true } }

    override fun run(work: () -> Unit) {
        worker.execute { runCatching(work) }
    }

    override fun settle() {
        worker.submit {}.get()
    }
}

/** One search, kept while its player is in use, so Back finds the list as it was. */
internal class SourcesState(val target: SourcesTarget) {
    /** As listed: releases the debrid service refused lately come last. */
    var releases by mutableStateOf<List<ReleaseRecord>?>(null)
    var failure by mutableStateOf<Throwable?>(null)
    /** Why a release did not play, by info hash ("not cached on Real-Debrid"). */
    val tried = mutableStateMapOf<String, String>()
    /** Releases the debrid service refused before this search, by info hash, with its reason. */
    var refused by mutableStateOf<Map<String, String>>(emptyMap())
    /** The row to focus: the one last chosen, or the last tried after it. */
    var focusIndex by mutableStateOf(0)
    /** The release playing, which may be a later one than the one chosen. */
    @Volatile var playing: ReleaseRecord? = null
    /** True while the search runs; [releases] then holds what it found so far. */
    var searching by mutableStateOf(false)
        private set
    /** The release the remote is on, so a longer list keeps it in focus. */
    var focused: String? = null
    /** Why the last try ended, when it was no release's fault: said above the list, and no release is marked. */
    var notice by mutableStateOf<String?>(null)
    private var started = false

    /** List [found], the ones in [refusedBefore] last, keeping focus on the same release. */
    fun show(found: List<ReleaseRecord>, refusedBefore: Map<String, String>) {
        val keep = focused ?: releases?.getOrNull(focusIndex)?.infoHash
        refused = refusedBefore
        releases = found.sortedBy { it.infoHash in refusedBefore }
        releases?.indexOfFirst { it.infoHash == keep }?.takeIf { it >= 0 }?.let { focusIndex = it }
    }

    /**
     * Search [sourceId] once for this state, listing releases as the add-on
     * finds them. The search runs on a thread of its own and outlives the
     * screen, so a release picked early plays while it finishes and Back
     * finds the whole list. [post] runs a change on the main thread; [start]
     * runs the search.
     */
    fun search(
        core: AndroidCoreInterface,
        sourceId: String,
        debridId: String,
        post: (() -> Unit) -> Unit = ::postToMain,
        start: (() -> Unit) -> Unit = { thread(name = "rvah-sources") { it() } },
    ) {
        if (started) return
        started = true
        searching = true
        start {
            // Only ordering: a list without it is still a list.
            val refusedBefore = runCatching { core.refusedReleases(debridId) }.getOrDefault(emptyMap())
            val listener = object : ReleasesListener {
                override fun found(releases: List<ReleaseRecord>) = post { if (searching) show(releases, refusedBefore) }
            }
            val result = runCatching { core.sourcesAsFound(sourceId, target.query, listener) }
            post {
                result.onSuccess { show(it, refusedBefore) }.onFailure { failure = it }
                searching = false
            }
        }
    }

    /**
     * What choosing [pick] tries, in order: it, then the releases listed
     * after it, then those above it, skipping any that failed or were
     * refused, up to [RELEASES_PER_CHOICE] in all.
     */
    fun candidates(pick: ReleaseRecord): List<ReleaseRecord> {
        val listed = releases.orEmpty()
        val at = listed.indexOfFirst { it.infoHash == pick.infoHash }
        val others = (listed.drop(at + 1) + listed.take(maxOf(at, 0)))
            .filter { it.infoHash !in tried && it.infoHash !in refused && it.infoHash != pick.infoHash }
        return (listOf(pick) + others).take(RELEASES_PER_CHOICE)
    }

    /** Note why [release] did not play, and keep the list's focus on it. */
    fun failed(release: ReleaseRecord, reason: String) = Snapshot.withMutableSnapshot {
        tried[release.infoHash] = reason
        focusAt(release)
    }

    fun focusAt(release: ReleaseRecord) {
        releases?.indexOfFirst { it.infoHash == release.infoHash }?.takeIf { it >= 0 }?.let { focusIndex = it }
    }

    /** The first release, asked of the add-on before Play was pressed. */
    private class Ahead(val release: ReleaseRecord) {
        /** False once the list was left, or another release played: the add-on is not asked any more. */
        @Volatile var wanted = true

        /** The companion's stream for it, once the add-on has begun one. */
        @Volatile var stream: String? = null
    }

    private val aheadLock = Any()
    private var ahead: Ahead? = null

    /** One stream is begun ahead for a list, and none once a release of it has been played. */
    private var aheadDecided = false

    /**
     * Have the add-on begin the first release listed before Play is pressed,
     * when the person has switched that on ([enabled]) and the add-on may use
     * the companion app. The companion then fetches the start of the film
     * while the list is read, and Play, which asks the add-on again, finds
     * the stream running. Only the stream is begun: the core's session for
     * it is ended at once, and Play begins its own.
     *
     * At most once for a list, and not for a release that failed or was
     * refused before. Call when the list has releases; the work is done on
     * [queue].
     */
    fun prepareAhead(
        core: AndroidCoreInterface,
        debridId: String,
        companion: CompanionChannel,
        enabled: Boolean,
        queue: AheadQueue = RealAheadQueue,
    ) {
        val begun = synchronized(aheadLock) {
            if (aheadDecided) return
            val first = releases.orEmpty().firstOrNull() ?: return
            aheadDecided = true
            if (!enabled || first.infoHash in tried || first.infoHash in refused) return
            Ahead(first).also { ahead = it }
        }
        queue.run {
            if (!begun.wanted) return@run
            try {
                if (!core.addonDeclaresCompanion(debridId)) return@run
                val prepared = core.prepareRelease(
                    debridId,
                    begun.release,
                    target.query.season,
                    target.query.episode,
                    target.runtimeSecs,
                    target.titleAddonId,
                    target.titleItemId,
                    target.heading,
                )
                runCatching { core.stopPlayback(prepared.sessionId) }
                // Null for a source the companion does not stream: nothing is held for it.
                begun.stream = prepared.companionStream
            } catch (e: AndroidCoreException.Unavailable) {
                // The add-on's verdict on the release, as a try would have heard it,
                // unless the companion would not take the job for its own reasons;
                // the remote stays where the person has it.
                if (companion.takeTrouble() == null) {
                    Snapshot.withMutableSnapshot { tried[begun.release.infoHash] = e.reason }
                }
            } catch (_: Exception) {
                // A busy service, or a fault: nothing is known about the release, and Play asks again.
            }
        }
        // Stopped by whoever leaves: [dropAhead] or [playedFrom], which run after this on the queue.
    }

    /**
     * The list was left, or the app: the stream begun ahead is stopped, once
     * the add-on is done beginning it. Does not wait; safe on the main thread.
     */
    fun dropAhead(companion: CompanionChannel, queue: AheadQueue = RealAheadQueue) {
        val left = synchronized(aheadLock) { ahead.also { ahead = null } } ?: return
        left.wanted = false
        queue.run { left.stream?.let { companion.call("stop", it) } }
    }

    /**
     * [release] is about to be prepared for the player. A stream begun ahead
     * for it is left running, for the add-on's own call to find, and its id
     * is returned: it is the caller's from here on, to stop unless a
     * playback takes it. One begun for another release is stopped first, and
     * so is one the companion has given up meanwhile, which would be found
     * dead. Returns when whatever was asked ahead, by this list or one left
     * before it, is over. Call off the main thread.
     */
    fun playedFrom(release: ReleaseRecord, companion: CompanionChannel, queue: AheadQueue = RealAheadQueue): String? {
        val begun = synchronized(aheadLock) {
            aheadDecided = true
            ahead.also { ahead = null }
        }
        val same = begun?.release?.infoHash == release.infoHash
        if (!same) begun?.wanted = false
        queue.settle()
        val stream = begun?.stream ?: return null
        if (same && companionStreamLives(companion, stream)) return stream
        companion.call("stop", stream)
        return null
    }
}

/**
 * Play [pick], or when it cannot play (not cached, refused), each next
 * release from [SourcesState.candidates] in turn; [progress] hears which
 * try is under way. Every release that fails is marked in [state]; when
 * none plays, the last failure is thrown.
 *
 * Tries start [TRY_SPACING_MS] apart, so a run of quick refusals does not
 * flood the service; when it is busy anyway, the same release is asked
 * again after each of [BUSY_WAITS_MS]. Once the player is not [wanted]
 * any more, no further release is tried. Call off the main thread.
 *
 * A release the companion app streams is only begun when the add-on has
 * answered: it is waited for here, through [companion], until its file is
 * known. One that dies or does not start is a failed release like any
 * other, except that nothing remembers it as refused.
 *
 * What the companion cannot do for its own reasons ends the tries with
 * [CompanionDown], whatever the add-on answered: it is missing, has no Tor,
 * is out of storage or busy. No release is marked for it.
 *
 * RVAH is the companion's only host, and this keeps its streams accounted
 * for. Before the first try, whatever was begun before Play was pressed is
 * settled on [ahead] (see [SourcesState.playedFrom]); a stream kept from
 * that is stopped unless the first try ends with a playback of it. Before
 * each try through an add-on that may use the companion, every other stream
 * running there is stopped, except the one the player holds ([held]); and
 * when no playback comes of the tries, nothing is left running.
 *
 * With [failedAtStart], an earlier call's release was played and did not
 * start (see [startVerdict]): it is marked like any that failed, and the
 * tries go on with what is left behind it. When nothing is, its reason is
 * thrown. [tryBegan] hears the start of every try, the last of which is
 * the one that comes back.
 */
internal fun prepareFirstPlayable(
    core: AndroidCoreInterface,
    pick: ReleasePick,
    state: SourcesState?,
    title: String,
    progress: (String) -> Unit,
    wanted: () -> Boolean = { true },
    pacing: Pacing = RealPacing,
    companion: CompanionChannel = CompanionChannel { _, _ -> CompanionAnswer.Missing },
    ahead: AheadQueue = RealAheadQueue,
    held: () -> String? = { null },
    failedAtStart: StartFailure? = null,
    tryBegan: () -> Unit = {},
): NativePreparedPlayback {
    // The stream begun before Play for this release, until a playback has it.
    var owed = if (state != null) state.playedFrom(pick.release, companion, ahead) else ahead.settle().let { null }
    val usesCompanion = core.addonDeclaresCompanion(pick.debridId)
    try {
        var last: AndroidCoreException.Unavailable? = null
        if (failedAtStart != null) {
            state?.failed(failedAtStart.release, failedAtStart.reason)
            last = AndroidCoreException.Unavailable(failedAtStart.reason, false)
        }
        val all = state?.candidates(pick.release) ?: listOf(pick.release)
        // Behind a release that did not start, only what has not failed is left.
        val candidates = if (failedAtStart == null) {
            all
        } else {
            all.filter { it.infoHash != failedAtStart.release.infoHash && state?.tried?.containsKey(it.infoHash) != true }
        }
        var lastStart: Long? = null
        for ((index, release) in candidates.withIndex()) {
            if (index > 0) {
                progress("That release can't play; trying another (${index + 1} of ${candidates.size})…")
                // The companion runs one stream: the one begun for the release chosen is over.
                owed?.let { companion.call("stop", it) }
                owed = null
            }
            val busyWaits = BUSY_WAITS_MS.iterator()
            while (true) {
                if (!wanted()) throw CancellationException("the player was left")
                lastStart?.let { start ->
                    val since = pacing.now() - start
                    if (since < TRY_SPACING_MS) pacing.pause(TRY_SPACING_MS - since)
                }
                lastStart = pacing.now()
                // The minute a start has is this try's own: see [superviseStart].
                tryBegan()
                try {
                    if (usesCompanion) stopOtherStreams(companion, setOfNotNull(owed, held()))
                    val prepared = askedOfTheCompanion(companion) {
                        core.prepareRelease(
                            pick.debridId,
                            release,
                            pick.target.query.season,
                            pick.target.query.episode,
                            pick.target.runtimeSecs,
                            pick.target.titleAddonId,
                            pick.target.titleItemId,
                            title,
                        )
                    }
                    val stream = prepared.companionStream
                    // The playback has the stream begun ahead now; or the add-on answered with something else.
                    owed?.takeIf { it != stream }?.let { companion.call("stop", it) }
                    owed = null
                    if (stream != null) {
                        try {
                            awaitCompanionStream(companion, stream, progress, wanted, pacing)
                        } catch (e: CompanionFailed) {
                            runCatching { core.stopPlayback(prepared.sessionId) }
                            state?.failed(release, e.reason)
                            last = AndroidCoreException.Unavailable(e.reason, false)
                            break
                        } catch (e: Exception) {
                            // Left, or the companion is down: the try is over, and so is its session.
                            runCatching { core.stopPlayback(prepared.sessionId) }
                            throw e
                        }
                    }
                    state?.playing = release
                    state?.let { Snapshot.withMutableSnapshot { it.focusAt(release) } }
                    return prepared
                } catch (e: AndroidCoreException.Busy) {
                    // Not a verdict on the release: ask again, a little later.
                    if (!busyWaits.hasNext()) throw e
                    val wait = busyWaits.next()
                    progress("The service is busy; trying again in ${wait / 1_000} s…")
                    pacing.pause(wait)
                } catch (e: AndroidCoreException.Unavailable) {
                    state?.failed(release, e.reason)
                    last = e
                    break
                }
            }
        }
        throw last ?: IllegalStateException("no release to try")
    } catch (e: Throwable) {
        // No playback came of it: what still runs at the companion has nobody to watch it.
        owed?.let { runCatching { companion.call("stop", it) } }
        if (usesCompanion) runCatching { stopOtherStreams(companion, setOfNotNull(held())) }
        throw e
    }
}

/**
 * Run [ask], an add-on's call that may have the companion prepare a stream.
 * When it brings no playback and the companion would not take the job for
 * its own reasons, that reason is thrown as [CompanionDown] in place of
 * whatever the add-on made of it.
 */
private fun <T> askedOfTheCompanion(companion: CompanionChannel, ask: () -> T): T {
    companion.takeTrouble()
    try {
        return ask().also { companion.takeTrouble() }
    } catch (e: AndroidCoreException) {
        throw companion.takeTrouble()?.let { CompanionDown(it) } ?: e
    }
}

/**
 * Prepare a title its add-on resolves by itself, with the same care for the
 * companion as [prepareFirstPlayable] takes for a release: whatever was
 * begun before Play elsewhere is settled, other streams are stopped, and a
 * playback the companion streams is waited for until its file is known. A
 * stream that fails ends the playback's session and is thrown as
 * [CompanionFailed] or [CompanionDown]. Call off the main thread.
 */
internal fun prepareTitle(
    core: AndroidCoreInterface,
    addonId: String,
    itemId: String,
    title: String,
    progress: (String) -> Unit,
    wanted: () -> Boolean = { true },
    pacing: Pacing = RealPacing,
    companion: CompanionChannel = CompanionChannel { _, _ -> CompanionAnswer.Missing },
    ahead: AheadQueue = RealAheadQueue,
    held: () -> String? = { null },
    tryBegan: () -> Unit = {},
): NativePreparedPlayback {
    ahead.settle()
    val usesCompanion = core.addonDeclaresCompanion(addonId)
    tryBegan()
    try {
        if (usesCompanion) stopOtherStreams(companion, setOfNotNull(held()))
        val prepared = askedOfTheCompanion(companion) { core.preparePlayback(addonId, itemId, title) }
        val stream = prepared.companionStream ?: return prepared
        try {
            awaitCompanionStream(companion, stream, progress, wanted, pacing)
        } catch (e: Exception) {
            runCatching { core.stopPlayback(prepared.sessionId) }
            throw e
        }
        return prepared
    } catch (e: Throwable) {
        if (usesCompanion) runCatching { stopOtherStreams(companion, setOfNotNull(held())) }
        throw e
    }
}

/**
 * A player screen could prepare nothing and goes back to the list: say why.
 * A release's own failure marks the release that was picked, unless the
 * tries marked it already; what was nobody's fault there ([ofRelease] is
 * false: the companion's own trouble) is said above the list instead.
 */
internal fun prepareFailed(state: SourcesState?, picked: ReleaseRecord, message: String, ofRelease: Boolean) {
    state ?: return
    if (!ofRelease) {
        state.notice = message
    } else if (picked.infoHash !in state.tried) {
        state.failed(picked, message)
    }
}

/**
 * Prepare what a player screen asked for, off the main thread: a title its
 * add-on resolves by itself ([pick] is null), or a release and, when it
 * cannot play, those behind it.
 *
 * [request] says why it is asked. After a start that failed, the release
 * that was playing is marked and what is left behind it is tried; a title
 * has nothing behind it and ends with the reason. For a stream that was
 * lost during the film, the release that was playing is asked for first,
 * which is not the one chosen when the tries had moved on from it.
 */
internal fun prepareForPlayer(
    core: AndroidCoreInterface,
    addonId: String,
    itemId: String,
    title: String,
    pick: ReleasePick?,
    state: SourcesState?,
    request: StartRequest,
    progress: (String) -> Unit,
    wanted: () -> Boolean,
    companion: CompanionChannel,
    held: () -> String?,
    tryBegan: () -> Unit,
    pacing: Pacing = RealPacing,
    ahead: AheadQueue = RealAheadQueue,
): NativePreparedPlayback {
    if (pick == null) {
        request.failedAtStart?.let { throw CompanionFailed(it) }
        return prepareTitle(core, addonId, itemId, title, progress, wanted, pacing, companion, ahead, held, tryBegan)
    }
    val playing = state?.playing ?: pick.release
    return prepareFirstPlayable(
        core,
        if (request.again) pick.copy(release = playing) else pick,
        state,
        title,
        progress,
        wanted,
        pacing,
        companion,
        ahead,
        held,
        failedAtStart = request.failedAtStart?.let { StartFailure(playing, it) },
        tryBegan = tryBegan,
    )
}

/** Releases of a film or episode from a sources add-on; choosing one plays it. */
@Composable
internal fun SourcesScreen(
    core: AndroidCore,
    state: SourcesState,
    source: AddonRecord,
    debrid: AddonRecord,
    onPlay: (ReleaseRecord) -> Unit,
    onExit: () -> Unit,
    /** The way to the companion app, and whether the first source is begun there before Play. */
    companion: CompanionChannel,
    prepareAhead: Boolean,
) {
    BackHandler(onBack = onExit)
    LaunchedEffect(state) { state.search(core, source.id, debrid.id) }
    // As soon as the list has a first release; once for the list.
    val listed = !state.releases.isNullOrEmpty()
    LaunchedEffect(state, listed) { if (listed) state.prepareAhead(core, debrid.id, companion, prepareAhead) }
    // The app is left with the list on screen: nobody is about to press Play.
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { state.dropAhead(companion) }
    Page(state.target.heading) {
        val releases = state.releases.orEmpty()
        val failure = state.failure
        state.notice?.let { Body(it, ErrorText) }
        when {
            releases.isEmpty() && state.searching -> Body("Searching ${source.name}… this can take a while.", Secondary)
            releases.isEmpty() && failure != null -> Body(failure.userMessage(), ErrorText)
            releases.isEmpty() -> Body(
                "${source.name} found no releases. It searches the indexers you added to it.",
                Secondary,
            )
            else -> {
                if (state.searching) Body("Still searching ${source.name}…", Secondary)
                // Found early, then the search failed: what it found still plays.
                failure?.let { Body(it.userMessage(), ErrorText) }
                // Not keyed by the list's length: a longer list, as the search
                // goes on, leaves focus where the remote has it.
                val focus = rememberInitialFocus(state.focusIndex)
                LazyColumn(
                    state = rememberLazyListState(initialFirstVisibleItemIndex = state.focusIndex),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                    contentPadding = PaddingValues(bottom = 48.dp),
                ) {
                    // Keyed by release, so a row keeps its focus as the list re-sorts.
                    itemsIndexed(releases, key = { _, release -> release.infoHash }) { index, release ->
                        Button(
                            onClick = {
                                state.focusIndex = index
                                state.notice = null
                                onPlay(release)
                            },
                            modifier = (if (index == state.focusIndex) Modifier.focusRequester(focus) else Modifier)
                                .onFocusChanged { if (it.isFocused) state.focused = release.infoHash },
                        ) {
                            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text(release.name, maxLines = 2, overflow = TextOverflow.Ellipsis)
                                val line = releaseLine(release.name, release.sizeBytes, release.seeders, release.origin)
                                if (line.isNotEmpty()) Text(line, fontSize = 14.sp)
                                val failed = state.tried[release.infoHash]
                                    ?: state.refused[release.infoHash]?.let { "Refused before: $it" }
                                failed?.let { Text(it, fontSize = 14.sp, color = ErrorText) }
                            }
                        }
                    }
                }
            }
        }
    }
}
