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
import androidx.tv.material3.Button
import androidx.tv.material3.Text
import java.util.concurrent.CancellationException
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
)

private val mainThread by lazy { Handler(Looper.getMainLooper()) }

/** Run [change] on the main thread, where Compose state is written. */
internal fun postToMain(change: () -> Unit) {
    mainThread.post(change)
}

/** A release chosen to play, through a debrid add-on. */
internal data class ReleasePick(val debridId: String, val release: ReleaseRecord, val target: SourcesTarget)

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
): NativePreparedPlayback {
    val candidates = state?.candidates(pick.release) ?: listOf(pick.release)
    var last: AndroidCoreException.Unavailable? = null
    var lastStart: Long? = null
    for ((index, release) in candidates.withIndex()) {
        if (index > 0) progress("That release can't play; trying another (${index + 1} of ${candidates.size})…")
        val busyWaits = BUSY_WAITS_MS.iterator()
        while (true) {
            if (!wanted()) throw CancellationException("the player was left")
            lastStart?.let { start ->
                val since = pacing.now() - start
                if (since < TRY_SPACING_MS) pacing.pause(TRY_SPACING_MS - since)
            }
            lastStart = pacing.now()
            try {
                val prepared = core.prepareRelease(
                    pick.debridId,
                    release,
                    pick.target.query.season,
                    pick.target.query.episode,
                    pick.target.titleAddonId,
                    pick.target.titleItemId,
                    title,
                )
                val stream = prepared.companionStream
                if (stream != null) {
                    try {
                        awaitCompanionStream(companion, stream, progress, wanted, pacing)
                    } catch (e: CompanionFailed) {
                        runCatching { core.stopPlayback(prepared.sessionId) }
                        state?.failed(release, e.reason)
                        last = AndroidCoreException.Unavailable(e.reason, false)
                        break
                    } catch (e: CancellationException) {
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
) {
    BackHandler(onBack = onExit)
    LaunchedEffect(state) { state.search(core, source.id, debrid.id) }
    Page(state.target.heading) {
        val releases = state.releases.orEmpty()
        val failure = state.failure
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
