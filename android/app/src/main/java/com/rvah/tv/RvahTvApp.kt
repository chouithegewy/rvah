package com.rvah.tv

import android.util.Log
import android.os.SystemClock
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.foundation.focusable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text as FieldLabel
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.snapshots.SnapshotStateMap
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onKeyEvent
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.media3.ui.compose.PlayerSurface
import androidx.tv.material3.Button
import androidx.tv.material3.MaterialTheme
import androidx.tv.material3.Text
import androidx.tv.material3.darkColorScheme
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import androidx.media3.common.C
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.rvah_android.AccountState
import uniffi.rvah_android.AddonRecord
import uniffi.rvah_android.AndroidCore
import uniffi.rvah_android.AndroidCoreException
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePreparedPlayback
import uniffi.rvah_android.ScrobbleTarget
import uniffi.rvah_android.SourceQuery
import uniffi.rvah_android.CatalogEntry
import uniffi.rvah_android.DiagnosticRecord
import uniffi.rvah_android.InstallPreview
import uniffi.rvah_android.ReleaseRecord
import uniffi.rvah_android.SecretStatus
import uniffi.rvah_android.SettingRecord
import uniffi.rvah_android.SignInPrompt
import uniffi.rvah_android.SignInState

internal val Background = Color(0xFF0B0F14)

/**
 * Whether the app's root paints nothing, so that a video some WebViews put
 * on a surface behind the window shows through (see `WebPlayerScreen`).
 */
internal val LocalClearRoot = staticCompositionLocalOf { mutableStateOf(false) }
internal val Primary = Color.White
internal val Secondary = Color.LightGray
internal val ErrorText = Color(0xFFFF8A80)

/** Navigation state. Browse keeps its directory stack so Back from the player returns to it. */
private sealed interface Screen {
    data object Home : Screen
    /** [returnTo]: where Back from the first level goes (Home when null). */
    data class Browse(
        val addonId: String,
        val addonName: String,
        val stack: List<String?> = listOf(null),
        val returnTo: Screen? = null,
        /** Open on a list of the first level's folders, never a board of them. */
        val listFirst: Boolean = false,
    ) : Screen
    data object Search : Screen
    /** A catalog item, or with [release] a release of it through a debrid add-on. */
    data class Player(
        val addonId: String,
        val itemId: String,
        val title: String,
        val returnTo: Screen,
        val release: ReleasePick? = null,
        /** When it was asked for, on the elapsed-time clock: debug builds time a start from it. */
        val requestedAtMs: Long = SystemClock.elapsedRealtime(),
        /** Whether a title started before is asked about: go on, or from the beginning? */
        val ask: Boolean = true,
    ) : Screen
    data class Details(val addonId: String, val itemId: String, val title: String, val returnTo: Screen) : Screen
    data class Trailer(val url: String, val title: String, val returnTo: Screen) : Screen
    data class Sources(val returnTo: Screen) : Screen
    /** A folder of folders (a series' seasons, say) as a board of columns. */
    data class Board(val addonId: String, val path: String, val title: String, val returnTo: Screen) : Screen
    data class AddonSettings(val addon: AddonRecord) : Screen
    data class LinkAccount(val addon: AddonRecord, val returnTo: Screen = AddonSettings(addon)) : Screen
    data object Install : Screen
    data object Diagnostics : Screen
    data object PortableProfile : Screen
}

/** The screen Back eventually leads to: the player, details and Link account return to where they were opened. */
private val Screen.base: Screen get() = when (this) {
    is Screen.Player -> returnTo.base
    is Screen.Details -> returnTo.base
    is Screen.Trailer -> returnTo.base
    is Screen.Sources -> returnTo.base
    is Screen.LinkAccount -> returnTo.base
    else -> this
}

internal data class BrowseKey(val addonId: String, val path: String?)

/** The answer to "go on, or from the beginning?", and when it was given (null: nothing was asked). */
private data class StartAnswer(val fromStart: Boolean, val atMs: Long?)

/** Submitted search: Load more repeats this query, not whatever is typed now. */
private data class SearchResults(
    val generation: Int,
    val addonId: String,
    val query: String,
    val listing: Listing<CatalogEntry.Media>,
)

/** A failed submission, kept with its add-on and query so signing in can retry it. */
private class SearchFailure(val addon: AddonRecord, val query: String, val error: Throwable)

/** Search outlives a trip to the player or Link account; leaving it for another screen starts over. */
private class SearchModel {
    var addonId by mutableStateOf<String?>(null)
    var query by mutableStateOf("")
    var results by mutableStateOf<SearchResults?>(null)
    var searching by mutableStateOf(false)
    var failure by mutableStateOf<SearchFailure?>(null)
    /** Submitted again when Search is next shown: the query that needed a sign-in. */
    var retryQuery: String? = null
    /** Bumped per submission so a slow earlier search cannot overwrite a newer one. */
    var generation = 0

    /** Apply [change] only while submission [generation]'s results are the ones shown. */
    fun updateResults(generation: Int, change: (Listing<CatalogEntry.Media>) -> Listing<CatalogEntry.Media>) {
        results?.takeIf { it.generation == generation }?.let { results = it.copy(listing = change(it.listing)) }
    }
}

@Composable
fun RvahTvApp(
    openCore: () -> AndroidCore,
    owner: RvahPlayerOwner,
    packagesDir: File?,
    trustedKeys: List<String>,
    /** Debug builds: a second folder add-on packages are installed from. */
    debugPackagesDir: File? = null,
    /** The way to the companion app, for releases an add-on has it stream. */
    companion: CompanionChannel = CompanionChannel { _, _ -> CompanionAnswer.Missing },
    /** Debug builds: a release to play at once, and what to call when it was taken. */
    debugPlay: DebugPlay? = null,
    onDebugPlayTaken: () -> Unit = {},
) {
    ArtworkLoader()
    val preview = remember { TrailerPreview() }
    val clearRoot = remember { mutableStateOf(false) }
    RvahTheme {
        Box(
            Modifier
                .fillMaxSize()
                .background(if (clearRoot.value) Color.Transparent else Background)
                // A trailer playing over the screen takes the next key press.
                .onPreviewKeyEvent { preview.onKey(it) },
        ) {
            var core by remember { mutableStateOf<AndroidCore?>(null) }
            var startupError by remember { mutableStateOf<String?>(null) }
            LaunchedEffect(Unit) {
                onIo { openCore() }
                    .onSuccess {
                        owner.core = it
                        core = it
                    }
                    .onFailure { startupError = it.userMessage() }
            }
            val ready = core
            val failed = startupError
            CompositionLocalProvider(LocalTrailerPreview provides preview, LocalClearRoot provides clearRoot) {
                when {
                    ready != null -> AppNavigation(
                        ready, owner, packagesDir, debugPackagesDir, trustedKeys, companion, debugPlay, onDebugPlayTaken,
                    )
                    failed != null -> Page("RVAH could not start") { Body(failed, ErrorText) }
                    else -> Page("RVAH") { Body("Starting…") }
                }
            }
            TrailerPreviewLayer(preview)
        }
    }
}

/**
 * Buttons and labels follow tv.material3's theme, the text fields
 * compose.material3's. Both are dark, so focus brightens a button.
 */
@Composable
private fun RvahTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = darkColorScheme()) {
        androidx.compose.material3.MaterialTheme(
            colorScheme = androidx.compose.material3.darkColorScheme(),
            content = content,
        )
    }
}

@Composable
private fun AppNavigation(
    core: AndroidCore,
    owner: RvahPlayerOwner,
    packagesDir: File?,
    debugPackagesDir: File?,
    trustedKeys: List<String>,
    companion: CompanionChannel,
    debugPlay: DebugPlay?,
    onDebugPlayTaken: () -> Unit,
) {
    var screen by remember { mutableStateOf<Screen>(Screen.Home) }
    var addons by remember { mutableStateOf<List<AddonRecord>>(emptyList()) }
    var addonsError by remember { mutableStateOf<String?>(null) }
    var refresh by remember { mutableStateOf(0) }
    // The app's own settings, and whether an enabled add-on may use the
    // companion app: only then is there anything of theirs to show.
    val context = LocalContext.current
    val settings = remember { AppSettings(PreferenceFlags(context)) }
    owner.streamDetails = { settings.streamDetails }
    var companionWanted by remember { mutableStateOf(false) }
    var addonsListed by remember { mutableStateOf(false) }
    // Loaded pages live here rather than in their screens, so Back from the
    // player or a subdirectory shows them again with the opened row focused.
    val browsed = remember { mutableStateMapOf<BrowseKey, Listing<CatalogEntry>>() }
    var search by remember { mutableStateOf(SearchModel()) }
    // Load-more requests outlive their screen so none is left stuck "Loading…".
    val scope = rememberCoroutineScope()
    LaunchedEffect(screen) {
        // Keep only what Back can still reach from here.
        val base = screen.base
        val levels = if (base is Screen.Browse) base.stack.map { BrowseKey(base.addonId, it) } else emptyList()
        browsed.keys.filterNot { it in levels }.forEach { browsed.remove(it) }
        if (base != Screen.Search) search = SearchModel()
    }
    LaunchedEffect(refresh) {
        onIo {
            seedDevSecrets(core)
            val listed = core.addons()
            // RVAH Discover folds in the add-ons it nests.
            (if (absorbComponents(core, listed)) core.addons() else listed) to core.wantsCompanion()
        }
            .onSuccess { (listed, wanted) ->
                addons = listed
                addonsListed = true
                companionWanted = wanted
                owner.companionWanted = wanted
                addonsError = null
            }
            .onFailure { addonsError = it.userMessage() }
    }
    // Where Back leaves Search for, when a details page opened it.
    var searchBack by remember { mutableStateOf<Screen?>(null) }
    // The last source search, kept while its releases play.
    var sources by remember { mutableStateOf<SourcesState?>(null) }
    // What was answered to "go on, or from the beginning?", for the releases listed now.
    val startAnswers = remember { StartAnswers() }
    // The home screen's tabs and boards, kept while titles are open; the
    // add-ons' top levels are listed again when the add-ons change.
    val home = remember(addons.map { it.id to it.status }) { HomeState() }
    // Boards behind a folder of folders, by add-on and path.
    val boards = remember { mutableMapOf<String, BoardState>() }
    val goHome = {
        refresh++
        searchBack = null
        sources?.dropAhead(companion)
        sources = null
        screen = Screen.Home
    }
    val enabledWith: (String) -> AddonRecord? = { capability ->
        addons.firstOrNull { it.status == "enabled" && capability in it.capabilities }
    }
    val hasDetails: (String) -> Boolean = { id -> addons.any { it.id == id && "details" in it.capabilities } }
    // A debug build told to play a release: through the first enabled debrid
    // add-on, with no list behind it. Each request is a title of its own, so
    // that none resumes where another stopped, unless it names its title.
    LaunchedEffect(debugPlay, addonsListed, addons) {
        val request = debugPlay ?: return@LaunchedEffect
        if (!addonsListed) return@LaunchedEffect
        onDebugPlayTaken()
        val debrid = enabledWith("debrid")
        if (debrid == null) {
            Log.i("rvah", "play: failed: no debrid add-on is enabled")
            return@LaunchedEffect
        }
        owner.stop()
        sources?.dropAhead(companion)
        val target = SourcesTarget(
            titleAddonId = debrid.id,
            titleItemId = request.titleItemId,
            heading = request.name,
            query = SourceQuery(null, request.name, null, request.season, request.episode),
            runtimeSecs = request.runtimeSecs,
        )
        val releases = request.infoHashes.mapIndexed { index, hash ->
            ReleaseRecord(if (index == 0) request.name else "${request.name}.${index + 1}", hash, null, null, null, emptyList())
        }
        // Several hashes are a list behind the player, as a sources list is.
        sources = if (releases.size > 1) SourcesState(target).apply { show(releases, emptyMap()) } else null
        screen = Screen.Player(
            addonId = target.titleAddonId,
            itemId = target.titleItemId,
            title = request.name,
            returnTo = Screen.Home,
            release = ReleasePick(debrid.id, releases.first(), target),
            requestedAtMs = request.requestedAtMs,
            // A start timed from adb has no question in its way, unless it
            // names a title to go on with.
            ask = request.title != null,
        )
    }
    // A title opens its details page when its add-on has them; else it plays.
    val open: (String, String, String, Screen) -> Unit = { addonId, itemId, title, from ->
        screen = if (hasDetails(addonId)) {
            Screen.Details(addonId, itemId, title, from)
        } else {
            Screen.Player(addonId, itemId, title, from)
        }
    }
    // An item of an add-on without details pages (Trakt, say) opens on the
    // TMDB add-on's, when it names a TMDB id; else it opens as below.
    val openEntry: (String, CatalogEntry.Media, Screen) -> Unit = { addonId, entry, from ->
        val tmdb = entry.tmdbId
        val described = !hasDetails(addonId) && tmdb != null && hasDetails(TMDB_ADDON) &&
            (entry.kind == "movie" || entry.kind == "series")
        if (described) {
            val id = if (entry.kind == "movie") "movie:$tmdb" else "tv:$tmdb"
            screen = Screen.Details(TMDB_ADDON, id, entry.title, from)
        } else {
            open(addonId, entry.id, entry.title, from)
        }
    }
    // A board's title opens like any; a folder opens as a list, or as a
    // board when it holds folders.
    val openFromBoard: (ColumnSpec, CatalogEntry, Screen) -> Unit = { spec, entry, from ->
        when (entry) {
            is CatalogEntry.Media -> openEntry(spec.addonId, entry, from)
            is CatalogEntry.Directory -> screen = if (entry.ofDirectories) {
                Screen.Board(spec.addonId, entry.path, entry.title, from)
            } else {
                Screen.Browse(spec.addonId, entry.title, listOf(entry.path), returnTo = from)
            }
        }
    }
    val searchable = addons.filter { it.status == "enabled" && "search" in it.capabilities }
    // Where an add-on's sign-in error leads: device sign-in when it has one.
    val signInFor: (AddonRecord, Screen) -> Pair<String, () -> Unit> = { addon, back ->
        if ("auth" in addon.capabilities) {
            "Link account" to { screen = Screen.LinkAccount(addon, returnTo = back) }
        } else {
            "Add-on settings" to { screen = Screen.AddonSettings(addon) }
        }
    }

    when (val current = screen) {
        Screen.Home -> HomeScreen(
            core = core,
            home = home,
            addons = addons,
            error = addonsError,
            scope = scope,
            onOpen = { spec, entry -> openFromBoard(spec, entry, Screen.Home) },
            onInstall = { screen = Screen.Install },
            onDiagnostics = { screen = Screen.Diagnostics },
            onPortableProfile = { screen = Screen.PortableProfile },
            onAddonSettings = { screen = Screen.AddonSettings(it) },
            onBrowse = { screen = Screen.Browse(it.addonId, it.addonName, listFirst = true) },
            settings = settings.takeIf { companionWanted },
        )
        is Screen.Board -> FolderBoard(
            core = core,
            target = current,
            state = boards.getOrPut(current.addonId + "\u0000" + current.path) { BoardState() },
            scope = scope,
            onOpen = { spec, entry -> openFromBoard(spec, entry, current) },
            onExit = { screen = current.returnTo },
        )
        is Screen.Browse -> BrowseScreen(
            core = core,
            browse = current,
            listings = browsed,
            scope = scope,
            signIn = addons.firstOrNull { it.id == current.addonId }?.let { signInFor(it, current) },
            onNavigate = { screen = it },
            onPlay = { entry -> openEntry(current.addonId, entry, current) },
            onExit = { current.returnTo?.let { screen = it } ?: goHome() },
        )
        is Screen.Details -> DetailsScreen(
            core = core,
            addonId = current.addonId,
            itemId = current.itemId,
            fallbackTitle = current.title,
            // Add-ons that can find and play the title.
            players = addons.filter {
                it.id != current.addonId && it.status == "enabled" &&
                    "search" in it.capabilities && "resolve" in it.capabilities
            },
            onFind = { finder ->
                search = SearchModel().apply {
                    addonId = finder.addon.id
                    query = finder.query
                    retryQuery = finder.query
                }
                searchBack = current
                screen = Screen.Search
            },
            // A film or episode: find releases, when an add-on can find them
            // and another can play them.
            onFindSources = if (enabledWith("sources") != null && enabledWith("debrid") != null) {
                { details ->
                    val query = SourceQuery(
                        imdbId = details.imdbId,
                        title = details.seriesTitle ?: details.title,
                        year = details.year.takeIf { details.kind == "movie" },
                        season = details.season,
                        episode = details.episode,
                    )
                    val heading = sourcesTitle(details.title, details.seriesTitle, details.season, details.episode)
                    val scrobble = details.tmdbId?.let {
                        ScrobbleTarget(tmdbId = it, imdbId = details.imdbId, season = details.season, episode = details.episode)
                    }
                    // Another list: what the last one had begun before Play is stopped.
                    sources?.dropAhead(companion)
                    sources = SourcesState(
                        SourcesTarget(current.addonId, details.id, heading, query, scrobble, details.runtimeSecs),
                    )
                    screen = Screen.Sources(returnTo = current)
                }
            } else {
                null
            },
            // A series: its seasons as columns of episodes.
            onEpisodes = { details ->
                screen = Screen.Board(current.addonId, details.id, details.title, returnTo = current)
            },
            onTrailer = { url, title -> screen = Screen.Trailer(url, title, current) },
            onExit = { screen = current.returnTo },
        )
        is Screen.Trailer -> TrailerScreen(current.url) { screen = current.returnTo }
        is Screen.Sources -> {
            val state = sources
            val source = enabledWith("sources")
            val debrid = enabledWith("debrid")
            if (state == null || source == null || debrid == null) {
                LaunchedEffect(Unit) { screen = current.returnTo }
            } else {
                SourcesScreen(
                    core = core,
                    state = state,
                    source = source,
                    debrid = debrid,
                    onPlay = { release ->
                        screen = Screen.Player(
                            addonId = state.target.titleAddonId,
                            itemId = state.target.titleItemId,
                            title = state.target.heading,
                            returnTo = current,
                            release = ReleasePick(debrid.id, release, state.target),
                        )
                    },
                    onExit = {
                        state.dropAhead(companion)
                        screen = current.returnTo
                    },
                    companion = companion,
                    prepareAhead = settings.prepareAhead,
                )
            }
        }
        Screen.Search -> SearchScreen(
            core = core,
            addons = searchable,
            model = search,
            scope = scope,
            signIn = { addon -> signInFor(addon, Screen.Search) },
            onPlay = { addonId, itemId, title -> open(addonId, itemId, title, Screen.Search) },
            onExit = {
                val back = searchBack
                searchBack = null
                if (back != null) screen = back else goHome()
            },
        )
        is Screen.Player -> {
            // A title started before: go on, or from the beginning? Asked at
            // once, before anything is prepared; and when the release chosen
            // does not play, not again for another from the same list.
            var answer by remember(current) {
                mutableStateOf(
                    if (current.ask) {
                        startAnswers.of(current.addonId, current.itemId, sources)?.let { StartAnswer(it, null) }
                    } else {
                        StartAnswer(fromStart = false, atMs = null)
                    },
                )
            }
            var offer by remember(current) { mutableStateOf<String?>(null) }
            LaunchedEffect(current) {
                if (answer == null) {
                    val saved = onIo { core.resumePositionMs(current.addonId, current.itemId).toLong() }.getOrDefault(0L)
                    offer = resumeOffer(saved)
                    if (offer == null) answer = StartAnswer(fromStart = false, atMs = null)
                }
            }
            val chosen = answer
            if (chosen == null) {
                offer?.let { goOn ->
                    ResumeQuestion(
                        title = current.title,
                        goOn = goOn,
                        onAnswer = { fromStart ->
                            startAnswers.give(current.addonId, current.itemId, sources, fromStart)
                            answer = StartAnswer(fromStart, SystemClock.elapsedRealtime())
                        },
                        onBack = { screen = current.returnTo },
                    )
                }
            } else {
                PlayerScreen(
                    owner = owner,
                    // A start is timed from the answer, not from the question.
                    target = remember(current, chosen) { chosen.atMs?.let { current.copy(requestedAtMs = it) } ?: current },
                    fromStart = chosen.fromStart,
                    onPlays = { startAnswers.played(current.addonId, current.itemId) },
                    prepare = { request, progress, wanted, tryBegan ->
                        // A release that cannot play hands over to the next one listed.
                        prepareForPlayer(
                            core, current.addonId, current.itemId, current.title, current.release, sources, request,
                            progress, wanted, companion, { owner.companionStream }, tryBegan,
                        )
                    },
                    companion = companion,
                    // On the queue the next Play waits for: its stream is stopped before another is begun.
                    abandon = { prepared -> RealAheadQueue.run { abandonPrepared(prepared, core, companion) } },
                    // When no release plays, back to the list, each one tried marked.
                    onPrepareFailed = current.release?.let { pick ->
                        { message: String, ofRelease: Boolean ->
                            prepareFailed(sources, pick.release, message, ofRelease)
                            screen = current.returnTo
                        }
                    },
                    // A release names its title, so subtitles add-ons can look for it.
                    online = current.release
                        ?.takeIf { addons.any { it.status == "enabled" && "subtitles" in it.capabilities } }
                        ?.let { pick ->
                            OnlineSubtitles {
                                // Named after the release that plays, which may not be the one chosen.
                                val name = (sources?.playing ?: pick.release).name
                                core.subtitles(pick.target.query, name, listOf(PREFERRED_LANGUAGE))
                                    .map { it.toSubtitleSpec() }
                            }
                        },
                    onExit = {
                        owner.stop()
                        screen = current.returnTo
                    },
                )
            }
        }
        is Screen.AddonSettings -> AddonSettingsScreen(
            core = core,
            addon = current.addon,
            includedIn = if (shownOnItsOwn(current.addon, addons)) null else "RVAH Discover",
            onRemoved = {
                home.forget(current.addon.id)
                refresh++
                screen = Screen.Home
            },
            onChanged = {
                home.forget(current.addon.id)
                refresh++
            },
            onLinkAccount = { screen = Screen.LinkAccount(current.addon) },
            onExit = { screen = Screen.Home },
        )
        is Screen.LinkAccount -> LinkAccountScreen(
            core = core,
            addon = current.addon,
            scope = scope,
            onExit = {
                // Linked: the add-on's own columns may show now.
                home.forget(current.addon.id)
                refresh++
                screen = current.returnTo
            },
        )
        Screen.Install -> InstallScreen(
            core = core,
            packagesDir = packagesDir,
            debugPackagesDir = debugPackagesDir,
            trustedKeys = trustedKeys,
            onInstalled = { refresh++ },
            onExit = goHome,
        )
        Screen.Diagnostics -> DiagnosticsScreen(core, onExit = goHome)
        Screen.PortableProfile -> PortableProfileScreen(
            core = core,
            onImported = { refresh++ },
            onExit = goHome,
        )
    }
}

@Composable
private fun BrowseScreen(
    core: AndroidCore,
    browse: Screen.Browse,
    listings: SnapshotStateMap<BrowseKey, Listing<CatalogEntry>>,
    scope: CoroutineScope,
    /** Label and action offered when the add-on needs an account. */
    signIn: Pair<String, () -> Unit>?,
    onNavigate: (Screen) -> Unit,
    onPlay: (CatalogEntry.Media) -> Unit,
    onExit: () -> Unit,
) {
    val level = BrowseKey(browse.addonId, browse.stack.last())
    var failure by remember(level) { mutableStateOf<Throwable?>(null) }
    LaunchedEffect(level) {
        if (level in listings) return@LaunchedEffect
        onIo { core.browse(level.addonId, level.path, null) }
            .onSuccess { listings[level] = Listing(it.entries, it.nextCursor) }
            .onFailure { failure = it }
    }
    BackHandler {
        if (browse.stack.size > 1) onNavigate(browse.copy(stack = browse.stack.dropLast(1))) else onExit()
    }
    // Only while the level is still loaded: a late page for a level Back
    // already dropped must not bring it back.
    val update: ((Listing<CatalogEntry>) -> Listing<CatalogEntry>) -> Unit = { change ->
        listings[level]?.let { listings[level] = change(it) }
    }
    Page(browse.addonName) {
        val loaded = listings[level]
        val failed = failure
        when {
            failed != null -> {
                Body(failed.userMessage(), ErrorText)
                if (failed is AndroidCoreException.SignInRequired && signIn != null) {
                    val action = rememberInitialFocus(Unit)
                    Button(onClick = signIn.second, modifier = Modifier.focusRequester(action)) { Text(signIn.first) }
                }
            }
            loaded == null -> Body("Loading…")
            loaded.entries.isEmpty() && !loaded.hasMore -> Body("Nothing here.")
            // A first level of only folders: a board of them.
            firstLevelBoard(browse.stack.size, loaded.entries, browse.listFirst) -> {
                val board = remember(level) { BoardState() }
                val columns = loaded.entries.filterIsInstance<CatalogEntry.Directory>()
                    .map { ColumnSpec(browse.addonId, it.title, null, it.path) }
                Board(core, columns, board, scope, onOpen = { _, entry ->
                    when (entry) {
                        is CatalogEntry.Directory -> onNavigate(browse.copy(stack = browse.stack + entry.path))
                        is CatalogEntry.Media -> onPlay(entry)
                    }
                })
            }
            // Each level gets its own scroll and focus state.
            else -> key(level) {
                ListingView(
                    listing = loaded,
                    onOpen = { index, entry ->
                        update { it.opened(index) }
                        when (entry) {
                            is CatalogEntry.Directory -> onNavigate(browse.copy(stack = browse.stack + entry.path))
                            is CatalogEntry.Media -> onPlay(entry)
                        }
                    },
                    onLoadMore = {
                        scope.loadMore(update) { cursor ->
                            core.browse(level.addonId, level.path, cursor).let { it.entries to it.nextCursor }
                        }
                    },
                )
            }
        }
    }
}

/**
 * The rows loaded so far, then a "Load more" row while the add-on has more
 * pages (FR-024). Focus goes to [Listing.focusIndex] when shown and whenever
 * a page lands, so the D-pad continues into the new rows.
 */
@Composable
private fun <T : CatalogEntry> ListingView(
    listing: Listing<T>,
    onOpen: (index: Int, entry: T) -> Unit,
    onLoadMore: () -> Unit,
) {
    val focus = rememberInitialFocus(listing.focusIndex to listing.entries.size)
    fun focusAt(index: Int) = if (index == listing.focusIndex) Modifier.focusRequester(focus) else Modifier
    LazyColumn(
        state = rememberLazyListState(initialFirstVisibleItemIndex = listing.focusIndex),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        items(listing.entries.size) { index ->
            val entry = listing.entries[index]
            Button(onClick = { onOpen(index, entry) }, modifier = focusAt(index)) { Text(entryLabel(entry)) }
        }
        if (listing.hasMore) {
            item {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    listing.moreError?.let { Body(it, ErrorText) }
                    Button(onClick = onLoadMore, modifier = focusAt(listing.entries.size)) {
                        Text(
                            when {
                                listing.loadingMore -> "Loading…"
                                listing.moreError != null -> "Try again"
                                else -> "Load more"
                            },
                        )
                    }
                }
            }
        }
    }
}

/** A list row's text: a folder's title and subtitle ("LIVE · 2nd"), a title's year. */
internal fun entryLabel(entry: CatalogEntry): String = when (entry) {
    is CatalogEntry.Directory ->
        listOfNotNull("▸ ${entry.title}", entry.subtitle?.trim()?.takeIf { it.isNotEmpty() }).joinToString("  ·  ")
    is CatalogEntry.Media -> listOfNotNull(entry.title, entry.year?.toString()).joinToString("  ·  ")
}

/**
 * Fetch the page after the listing [update] reaches, in this app-wide scope so
 * leaving the screen mid-request cannot strand it "Loading…". Each transition
 * applies to whatever the listing is by then; [update] skips a listing that
 * is gone, and [Listing.appended] skips one reloaded meanwhile.
 */
internal fun <T> CoroutineScope.loadMore(
    update: ((Listing<T>) -> Listing<T>) -> Unit,
    fetch: (cursor: String) -> Pair<List<T>, String?>,
) {
    var cursor: String? = null
    update { current -> current.cursorToLoad()?.let { cursor = it; current.startLoadingMore() } ?: current }
    val requested = cursor ?: return
    launch {
        onIo { fetch(requested) }
            .onSuccess { (page, next) -> update { it.appended(requested, page, next) } }
            .onFailure { error -> update { it.failedMore(requested, error.userMessage()) } }
    }
}

@Composable
private fun SearchScreen(
    core: AndroidCore,
    addons: List<AddonRecord>,
    model: SearchModel,
    scope: CoroutineScope,
    /** Label and action offered when [AddonRecord] needs an account. */
    signIn: (AddonRecord) -> Pair<String, () -> Unit>,
    onPlay: (addonId: String, itemId: String, title: String) -> Unit,
    onExit: () -> Unit,
) {
    BackHandler(onBack = onExit)
    Page("Search") {
        val addon = addons.firstOrNull { it.id == model.addonId } ?: addons.firstOrNull()
        if (addon == null) {
            Body("No installed add-on supports search.")
            return@Page
        }
        if (addons.size > 1) {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                addons.forEach { candidate ->
                    Button(onClick = { model.addonId = candidate.id }) {
                        Text(if (candidate == addon) "• ${candidate.name}" else candidate.name)
                    }
                }
            }
        }
        val results = model.results
        // Returning from the player focuses the opened result instead.
        val field = rememberInitialFocus(Unit, enabled = results == null)
        OutlinedTextField(
            value = model.query,
            onValueChange = { model.query = it },
            label = { FieldLabel("Search ${addon.name}") },
            singleLine = true,
            modifier = Modifier.focusRequester(field),
        )
        fun submit(query: String) {
            val generation = ++model.generation
            model.searching = true
            model.failure = null
            scope.launch {
                val outcome = onIo { core.search(addon.id, query, null) }
                if (generation != model.generation) return@launch
                model.searching = false
                outcome
                    .onSuccess { page ->
                        val media = page.entries.filterIsInstance<CatalogEntry.Media>()
                        model.results = SearchResults(generation, addon.id, query, Listing(media, page.nextCursor))
                    }
                    .onFailure { model.failure = SearchFailure(addon, query, it) }
            }
        }
        // Back from Link account: run the search that needed it.
        LaunchedEffect(Unit) {
            model.retryQuery?.let {
                model.retryQuery = null
                submit(it)
            }
        }
        Button(onClick = {
            val query = model.query.trim()
            if (query.isNotEmpty()) submit(query)
        }) { Text("Search") }
        val failure = model.failure
        when {
            model.searching -> Body("Searching…")
            failure != null -> {
                Body(failure.error.userMessage(), ErrorText)
                if (failure.error is AndroidCoreException.SignInRequired) {
                    val (label, go) = signIn(failure.addon)
                    val action = rememberInitialFocus(failure)
                    Button(onClick = {
                        model.addonId = failure.addon.id
                        model.retryQuery = failure.query
                        go()
                    }, modifier = Modifier.focusRequester(action)) { Text(label) }
                }
            }
            results != null && results.listing.entries.isEmpty() && !results.listing.hasMore -> Body("No results.")
        }
        // Each submission starts at the top with its first result focused.
        if (results != null) key(results.generation) {
            ListingView(
                listing = results.listing,
                onOpen = { index, entry ->
                    model.updateResults(results.generation) { it.opened(index) }
                    onPlay(results.addonId, entry.id, entry.title)
                },
                onLoadMore = {
                    // Bound to this submission: a newer search drops its late pages.
                    scope.loadMore({ change -> model.updateResults(results.generation, change) }) { cursor ->
                        core.search(results.addonId, results.query, cursor)
                            .let { page -> page.entries.filterIsInstance<CatalogEntry.Media>() to page.nextCursor }
                    }
                },
            )
        }
    }
}

@Composable
private fun PlayerScreen(
    owner: RvahPlayerOwner,
    target: Screen.Player,
    /** The person chose to start from the beginning, not where the title was left. */
    fromStart: Boolean,
    /** Hears each time something prepared is handed to the player. */
    onPlays: () -> Unit,
    /**
     * Resolve what to play (on an IO thread), saying what it is doing
     * meanwhile; `wanted` turns false once the player is left, and
     * `tryBegan` hears the start of every release's try. The request says
     * why it is asked: at first, after a start that failed, or for a stream
     * that was lost.
     */
    prepare: (
        request: StartRequest,
        progress: (String) -> Unit,
        wanted: () -> Boolean,
        tryBegan: () -> Unit,
    ) -> NativePreparedPlayback,
    /**
     * When set, a failure to prepare goes here instead of the player's
     * status, with whether it is a verdict on the release chosen.
     */
    onPrepareFailed: ((message: String, ofRelease: Boolean) -> Unit)?,
    /** Finds subtitles online for what plays, when an add-on can. */
    online: OnlineSubtitles?,
    onExit: () -> Unit,
    /** Asked where a companion stream's start stands, until its first picture. */
    companion: CompanionChannel,
    /** Ends what was prepared when this screen was left before it could play it. */
    abandon: (NativePreparedPlayback) -> Unit,
) {
    var started by remember(target) { mutableStateOf(false) }
    var resolving by remember(target) { mutableStateOf("Resolving video…") }
    // Whether what plays has shown itself yet: until then the screen is kept on.
    var pictured by remember(target) { mutableStateOf(false) }
    // Debug builds time a start: each step with the milliseconds since Play.
    val log = { what: String ->
        if (BuildConfig.DEBUG) Log.i("rvah", "play: $what after ${SystemClock.elapsedRealtime() - target.requestedAtMs} ms")
    }
    // A companion stream is opened as soon as its file is known, and the
    // player then waits for its first seconds: the companion says how far
    // that is, until the first picture.
    var starting by remember(target) { mutableStateOf<String?>(null) }
    // A web source plays in the web player, not Media3.
    var web by remember(target) { mutableStateOf<NativePreparedPlayback?>(null) }
    LaunchedEffect(target) {
        val job = coroutineContext.job
        // The rules are superviseStart's; this is the player and the screen it works on.
        superviseStart(
            object : StartHost {
                override fun nowMs() = SystemClock.elapsedRealtime()

                override suspend fun prepare(request: StartRequest, tryBegan: () -> Unit): NativePreparedPlayback =
                    onIoOwned(abandon) {
                        prepare(
                            request,
                            { if (it != resolving) log("waiting \"$it\""); resolving = it },
                            { job.isActive },
                            {
                                owner.tryBeganAtMs = SystemClock.elapsedRealtime()
                                tryBegan()
                            },
                        )
                    }.getOrThrow()

                override fun play(prepared: NativePreparedPlayback, resumeAtMs: Long?) {
                    val spec = prepared.toSpec().let {
                        it.copy(resumePositionMs = startPositionMs(it.resumePositionMs, fromStart, resumeAtMs))
                    }
                    onPlays()
                    owner.play(
                        spec,
                        scrobble = target.release?.target?.scrobble,
                        online = online,
                        requestedAtMs = target.requestedAtMs,
                    )
                }

                override fun stop() = owner.stop()

                override suspend fun status(stream: String): CompanionAnswer =
                    onIo { companion.call("status", stream) }.getOrElse { CompanionAnswer.Failed(it.javaClass.simpleName) }

                override val hasPicture get() = owner.ui.isPlaying || owner.ui.ready
                override val failed get() = owner.ui.failure != null
                override val positionMs get() = owner.player.currentPosition

                override suspend fun failureOrResume() {
                    var wasPlaying = owner.ui.isPlaying
                    snapshotFlow { (owner.ui.failure != null) to owner.ui.isPlaying }.first { (failed, playing) ->
                        val resumed = playing && !wasPlaying
                        wasPlaying = playing
                        failed || resumed
                    }
                }

                override fun preparing(line: String?) {
                    started = false
                    pictured = false
                    line?.let { resolving = it }
                }

                override fun handedOver() {
                    started = true
                }

                override fun waiting(line: String?) {
                    starting = line
                }

                override fun web(prepared: NativePreparedPlayback) {
                    web = prepared
                }

                override fun ended(message: String, ofRelease: Boolean) {
                    if (onPrepareFailed != null) onPrepareFailed(message, ofRelease) else owner.fail(message)
                }

                override fun said(what: String) = log(what)
            },
            target.requestedAtMs,
        )
    }
    web?.let { page ->
        // However the web player is left, its session ends with it.
        DisposableEffect(page.sessionId) { onDispose { owner.endWebSession(page.sessionId) } }
        val cookies = cookiePairs(page.headers.firstOrNull { it.name.equals("Cookie", ignoreCase = true) }?.value)
        WebPlayerScreen(page.url, page.neverBlock, cookies, onExit)
        return
    }
    val ui = owner.ui
    // The controls hide after a quiet spell while playing, or on Back; any
    // key brings them back. `touched` restarts the countdown. An open track
    // menu keeps them up.
    var controls by remember(target) { mutableStateOf(true) }
    var touched by remember(target) { mutableStateOf(0) }
    var menu by remember(target) { mutableStateOf<TrackMenu?>(null) }
    val autoHide = controlsAutoHide(started, ui.isPlaying, ui.failure != null) && menu == null
    // A failure is said even when the controls had gone: not a black screen.
    LaunchedEffect(ui.failure) { if (ui.failure != null) controls = true }
    // No screensaver over a start or a film.
    LaunchedEffect(ui.isPlaying, ui.ready) { if (ui.isPlaying || ui.ready) pictured = true }
    val view = LocalView.current
    val awake = keepsScreenOn(pictured, ui.isPlaying, ui.failure != null)
    DisposableEffect(view, awake) {
        view.keepScreenOn = awake
        onDispose { view.keepScreenOn = false }
    }
    LaunchedEffect(controls, touched, autoHide) {
        if (controls && autoHide) {
            delay(CONTROLS_HIDE_AFTER_MS)
            controls = false
        }
    }
    // A closed menu hands focus back to the button that opened it.
    val menuButtons = remember { TrackMenu.entries.associateWith { FocusRequester() } }
    var refocus by remember { mutableStateOf<TrackMenu?>(null) }
    LaunchedEffect(refocus) {
        val button = menuButtons[refocus ?: return@LaunchedEffect] ?: return@LaunchedEffect
        withFrameNanos { }
        runCatching { button.requestFocus() }
        refocus = null
    }
    val closeMenu = {
        // The online menu opens from Subtitles: its button takes focus back.
        refocus = if (menu == TrackMenu.Online) TrackMenu.Subtitles else menu
        menu = null
    }
    BackHandler {
        when {
            menu != null -> closeMenu()
            controls -> controls = false
            else -> onExit()
        }
    }
    val primary = rememberInitialFocus(controls, enabled = controls)
    // With the controls gone, the screen itself holds focus for key events.
    val screen = rememberInitialFocus(controls, enabled = !controls)
    // Left and Right with the controls hidden: ten seconds a press, one seek
    // once the presses stop. `nudged` is where the film is being sent, and
    // `landed` where it was sent, shown for a moment after.
    val nudge = remember(target) { SeekNudge() }
    var nudged by remember(target) { mutableStateOf<Long?>(null) }
    var nudgedFrom by remember(target) { mutableStateOf(0L) }
    var landed by remember(target) { mutableStateOf<Long?>(null) }
    // Counts the steps: each one starts the wait for the seek again, also a
    // step that leaves the target where it was (at the start or the end).
    var steps by remember(target) { mutableStateOf(0) }
    LaunchedEffect(steps) {
        if (steps == 0) return@LaunchedEffect
        while (nudge.targetMs != null) {
            delay(NUDGE_SETTLE_MS)
            nudge.due(SystemClock.elapsedRealtime())?.let { to ->
                owner.player.seekTo(to)
                nudged = null
                landed = to
            }
        }
    }
    LaunchedEffect(landed) {
        if (landed == null) return@LaunchedEffect
        delay(NUDGE_SHOWN_AFTER_MS)
        landed = null
    }
    Box(
        Modifier
            .fillMaxSize()
            .background(Color.Black)
            .focusRequester(screen)
            .focusable()
            .onPreviewKeyEvent { event ->
                if (event.type != KeyEventType.KeyDown) return@onPreviewKeyEvent false
                touched++
                val direction = nudgeDirection(event.key == Key.DirectionLeft, event.key == Key.DirectionRight, controls)
                if (direction != null && started && ui.failure == null) {
                    val now = SystemClock.elapsedRealtime()
                    val duration = owner.player.duration.takeIf { it != C.TIME_UNSET }
                    val position = owner.player.currentPosition
                    if (nudge.targetMs == null) nudgedFrom = position
                    if (nudge.press(direction, event.nativeKeyEvent.repeatCount > 0, now, position, duration)) {
                        nudged = nudge.targetMs
                        landed = null
                        steps++
                    }
                    return@onPreviewKeyEvent true
                }
                if (controls || event.key == Key.Back) return@onPreviewKeyEvent false
                controls = true
                // The first D-pad or Select press only reveals the controls;
                // media keys also act (below).
                event.key !in MediaKeys
            }
            // Bubbling (not preview) handler: D-pad and Select reach the
            // focused button first; only media keys are handled here.
            .onKeyEvent { event ->
                if (event.type != KeyEventType.KeyDown) return@onKeyEvent false
                when (event.key) {
                    Key.MediaPlayPause -> { owner.togglePlayPause(); true }
                    Key.MediaPlay -> { owner.player.play(); true }
                    Key.MediaPause -> { owner.player.pause(); true }
                    Key.MediaFastForward -> { owner.seekBy(30_000); true }
                    Key.MediaRewind -> { owner.seekBy(-10_000); true }
                    else -> false
                }
            },
    ) {
        FittedPlayerSurface(owner)
        if (ui.subtitleCues.isNotEmpty()) {
            Column(
                Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = if (controls) 190.dp else 48.dp)
                    .widthIn(max = 1000.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                ui.subtitleCues.forEach { cue ->
                    Text(
                        cue,
                        color = Color.White,
                        fontSize = 24.sp,
                        lineHeight = 30.sp,
                        textAlign = TextAlign.Center,
                        modifier = Modifier
                            .background(Color.Black.copy(alpha = 0.72f), RoundedCornerShape(4.dp))
                            .padding(horizontal = 10.dp, vertical = 4.dp),
                    )
                }
            }
        }
        // What a companion stream is doing, when the person has it shown: on
        // whatever the controls do, and under them.
        if (ui.debug.isNotEmpty()) Column(
            Modifier
                .align(Alignment.TopStart)
                .padding(24.dp)
                .background(Color.Black.copy(alpha = 0.6f), RoundedCornerShape(4.dp))
                .padding(horizontal = 10.dp, vertical = 6.dp),
        ) {
            ui.debug.forEach { line ->
                Text(line, color = Secondary, fontSize = 12.sp, lineHeight = 15.sp, fontFamily = FontFamily.Monospace)
            }
        }
        // Where Left and Right are sending the film, and where it went.
        val shownAt = nudged ?: landed
        if (!controls && shownAt != null) {
            val steps = if (nudged != null) nudgeSum(shownAt - nudgedFrom) + "   " else ""
            Text(
                steps + "${formatPosition(shownAt)} / ${formatPosition(ui.durationMs)}",
                color = Primary,
                fontSize = 22.sp,
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 48.dp)
                    .background(Color.Black.copy(alpha = 0.72f), RoundedCornerShape(4.dp))
                    .padding(horizontal = 14.dp, vertical = 6.dp),
            )
        }
        if (controls) Column(
            Modifier.align(Alignment.BottomCenter).fillMaxWidth().padding(40.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text(target.title, color = Primary, fontSize = 22.sp)
            val failure = ui.failure
            val status = when {
                failure != null -> failure
                !started -> resolving
                else -> starting ?: ui.status
            }
            if (status.isNotEmpty()) Text(status, color = if (failure != null) ErrorText else Secondary)
            if (started && failure == null) Text("${formatPosition(ui.positionMs)} / ${formatPosition(ui.durationMs)}", color = Secondary)
            if (BuildConfig.DEBUG && started) Text(bufferLine(ui.bufferedAheadMs, owner.bufferBytes, ui.stalls, ui.stalledMs), color = Secondary)
            Spacer(Modifier.height(12.dp))
            menu?.let { open ->
                TrackMenuList(open, trackMenuRows(open, ui, owner, open = { menu = it }, close = closeMenu))
                Spacer(Modifier.height(12.dp))
            }
            Row(horizontalArrangement = Arrangement.spacedBy(18.dp)) {
                Button(onClick = { owner.seekBy(-10_000) }) { Text("−10s") }
                Button(onClick = { owner.togglePlayPause() }, modifier = Modifier.focusRequester(primary)) {
                    Text(if (ui.isPlaying) "Pause" else "Play")
                }
                Button(onClick = { owner.seekBy(30_000) }) { Text("+30s") }
                // Audio only when there is a choice; subtitles when the file
                // has any, or they can be found online.
                val shown = mapOf(
                    TrackMenu.Audio to (ui.audio.size > 1),
                    TrackMenu.Subtitles to (ui.subtitles.isNotEmpty() || ui.online != OnlineFind.Unavailable),
                )
                for ((kind, options) in listOf(TrackMenu.Audio to ui.audio, TrackMenu.Subtitles to ui.subtitles)) {
                    if (shown.getValue(kind)) {
                        Button(
                            onClick = { menu = if (menu == kind) null else kind },
                            modifier = Modifier.focusRequester(menuButtons.getValue(kind)),
                        ) { Text(trackButtonLabel(kind, options)) }
                    }
                }
                Button(onClick = onExit) { Text("Back") }
            }
        }
    }
}

/** Keep decoded video at its native display ratio instead of stretching it to the TV. */
@Composable
private fun FittedPlayerSurface(owner: RvahPlayerOwner) {
    BoxWithConstraints(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        val videoRatio = owner.ui.videoAspectRatio
        if (videoRatio == null) {
            PlayerSurface(player = owner.player, modifier = Modifier.fillMaxSize())
        } else {
            val availableRatio = maxWidth.value / maxHeight.value
            val fitted = if (videoRatio >= availableRatio) {
                Modifier.fillMaxWidth().aspectRatio(videoRatio)
            } else {
                Modifier.fillMaxHeight().aspectRatio(videoRatio)
            }
            PlayerSurface(player = owner.player, modifier = fitted)
        }
    }
}

private val MediaKeys = setOf(Key.MediaPlayPause, Key.MediaPlay, Key.MediaPause, Key.MediaFastForward, Key.MediaRewind)

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AddonSettingsScreen(
    core: AndroidCore,
    addon: AddonRecord,
    /** The add-on that already includes this one, if any. */
    includedIn: String?,
    onChanged: () -> Unit,
    onLinkAccount: () -> Unit,
    onRemoved: () -> Unit,
    onExit: () -> Unit,
) {
    BackHandler(onBack = onExit)
    val canLink = "auth" in addon.capabilities
    var status by remember { mutableStateOf(addon.status) }
    var account by remember { mutableStateOf<String?>(null) }
    var settings by remember { mutableStateOf<List<SettingRecord>>(emptyList()) }
    var secrets by remember { mutableStateOf<List<SecretStatus>>(emptyList()) }
    var message by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    var reload by remember { mutableStateOf(0) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(reload) {
        onIo { core.settings(addon.id) to core.secretStatus(addon.id) }.onSuccess { (loadedSettings, loadedSecrets) ->
            settings = loadedSettings
            secrets = loadedSecrets
        }.onFailure { error = it.userMessage() }
        if ("account_status" in addon.capabilities && status == "enabled") {
            account = onIo { core.accountStatus(addon.id) }
                .fold(::accountLine) { "Account status unavailable: ${it.userMessage()}" }
        }
    }
    fun act(done: String, afterSuccess: () -> Unit = {}, call: () -> Unit) {
        message = null
        error = null
        scope.launch {
            onIo { call() }
                .onSuccess {
                    message = done
                    afterSuccess()
                    reload++
                    onChanged()
                }
                .onFailure { error = it.userMessage() }
        }
    }

    Page(addon.name) {
        val first = rememberInitialFocus(Unit)
        if (status != "enabled") {
            Body("This add-on is $status. Fix its credentials or settings below, then enable it.", ErrorText)
            Button(
                onClick = { act("Enabled.", afterSuccess = { status = "enabled" }) { core.enableAddon(addon.id) } },
                modifier = Modifier.focusRequester(first),
            ) { Text("Enable add-on") }
        }
        includedIn?.let { Body("$it includes this add-on, so you can uninstall this one.", Secondary) }
        account?.let { Body(it, Secondary) }
        var confirmRemove by remember { mutableStateOf(false) }
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            if (canLink && status == "enabled") {
                Button(onClick = onLinkAccount, modifier = Modifier.focusRequester(first)) { Text("Link account") }
            }
            if (status == "enabled") {
                Button(onClick = {
                    act("Disabled.", afterSuccess = { status = "disabled" }) { core.disableAddon(addon.id) }
                }) { Text("Disable") }
            }
            Button(onClick = {
                if (!confirmRemove) {
                    confirmRemove = true
                } else {
                    scope.launch {
                        onIo { core.uninstallAddon(addon.id) }
                            .onSuccess { onRemoved() }
                            .onFailure { error = it.userMessage() }
                    }
                }
            }) { Text(if (confirmRemove) "Press again to uninstall" else "Uninstall") }
        }
        if (confirmRemove) Body("Uninstalling removes ${addon.name} with its sign-in, settings and history.", ErrorText)
        message?.let { Body(it) }
        error?.let { Body(it, ErrorText) }
        if (secrets.isEmpty() && settings.isEmpty()) Body("This add-on has no settings.")
        if (canLink && secrets.isNotEmpty()) Body("Or enter credentials by hand:", Secondary)
        LazyColumn(verticalArrangement = Arrangement.spacedBy(14.dp)) {
            items(secrets, key = { "secret:" + it.name }) { secret ->
                var value by remember { mutableStateOf("") }
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Body("${secret.name}: ${if (secret.isSet) "set" else "not set"}", Secondary)
                    Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                        OutlinedTextField(
                            value = value,
                            onValueChange = { value = it },
                            label = { FieldLabel(if (secret.isSet) "Replace ${secret.name}" else "Enter ${secret.name}") },
                            singleLine = true,
                            visualTransformation = PasswordVisualTransformation(),
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                        )
                        Button(onClick = {
                            val entered = value
                            value = ""
                            act("Saved ${secret.name}.") { core.setSecret(addon.id, secret.name, entered) }
                        }) { Text("Save") }
                    }
                }
            }
            items(settings, key = { "setting:" + it.key }) { setting ->
                when {
                    // Several of the options, in order: a toggle each; on puts it last.
                    setting.valueType == "list" && setting.options.isNotEmpty() -> Column(
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        val chosen = setting.value.split(',').filter { it.isNotBlank() }
                        Body("${setting.key}: ${chosen.joinToString(", ").ifEmpty { "none" }}", Secondary)
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            setting.options.forEach { option ->
                                Button(onClick = {
                                    act("Saved ${setting.key}.") {
                                        core.saveSetting(addon.id, setting.key, toggled(setting.value, option))
                                    }
                                }) { Text(if (option in chosen) "✓ $option" else option) }
                            }
                        }
                    }
                    setting.options.isNotEmpty() -> Button(onClick = {
                        val next = setting.options[(setting.options.indexOf(setting.value) + 1) % setting.options.size]
                        act("Saved ${setting.key}.") { core.saveSetting(addon.id, setting.key, next) }
                    }) { Text("${setting.key}: ${setting.value}") }
                    setting.valueType == "bool" -> Button(onClick = {
                        val next = if (setting.value == "true") "false" else "true"
                        act("Saved ${setting.key}.") { core.saveSetting(addon.id, setting.key, next) }
                    }) { Text("${setting.key}: ${if (setting.value == "true") "on" else "off"}") }
                    else -> {
                        var value by remember(setting.value) { mutableStateOf(setting.value) }
                        Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                            OutlinedTextField(
                                value = value,
                                onValueChange = { value = it },
                                label = { FieldLabel(setting.key) },
                                singleLine = true,
                            )
                            Button(onClick = {
                                act("Saved ${setting.key}.") { core.saveSetting(addon.id, setting.key, value) }
                            }) { Text("Save") }
                        }
                    }
                }
            }
        }
    }
}

private fun accountLine(state: AccountState): String = when (state) {
    is AccountState.SignedIn -> state.displayName?.let { "Signed in as $it." } ?: "Signed in."
    AccountState.SignedOut -> "Not signed in."
    AccountState.Expired -> "Sign-in expired. Link the account again."
}

private sealed interface LinkStep {
    data object Starting : LinkStep
    data class Waiting(val prompt: SignInPrompt) : LinkStep
    data class Linked(val account: String) : LinkStep
    data object Expired : LinkStep
    data object Denied : LinkStep
    data class Failed(val message: String) : LinkStep
}

/**
 * Device-code sign-in (UC-04): show the code and where to enter it, then
 * poll until the provider approves or the code expires. The credentials go
 * straight into the vault in Rust; this screen never sees them. Back or
 * Cancel abandons the code; starting again replaces it in any case.
 */
@Composable
private fun LinkAccountScreen(
    core: AndroidCore,
    addon: AddonRecord,
    scope: CoroutineScope,
    onExit: () -> Unit,
) {
    val leave = {
        // On IO: the core lock may be held by an add-on call for a while.
        scope.launch { onIo { core.cancelSignIn(addon.id) } }
        onExit()
    }
    BackHandler(onBack = leave)
    var attempt by remember { mutableStateOf(0) }
    var step by remember { mutableStateOf<LinkStep>(LinkStep.Starting) }
    LaunchedEffect(attempt) {
        step = LinkStep.Starting
        val prompt = onIo { core.beginSignIn(addon.id) }.getOrElse {
            step = LinkStep.Failed(it.userMessage())
            return@LaunchedEffect
        }
        step = LinkStep.Waiting(prompt)
        val interval = prompt.intervalSecs.toLong().coerceAtLeast(1) * 1000
        while (true) {
            delay(interval)
            val state = onIo { core.pollSignIn(addon.id) }.getOrElse {
                step = LinkStep.Failed(it.userMessage())
                return@LaunchedEffect
            }
            step = when (state) {
                SignInState.WAITING -> continue
                SignInState.LINKED -> LinkStep.Linked(
                    if ("account_status" in addon.capabilities) {
                        onIo { core.accountStatus(addon.id) }.fold(::accountLine) { "Account linked." }
                    } else {
                        "Account linked."
                    },
                )
                SignInState.EXPIRED -> LinkStep.Expired
                SignInState.DENIED -> LinkStep.Denied
            }
            return@LaunchedEffect
        }
    }
    Page("Link ${addon.name}") {
        val action = rememberInitialFocus(step::class)
        when (val current = step) {
            LinkStep.Starting -> Body("Getting a sign-in code…")
            is LinkStep.Waiting -> {
                val prompt = current.prompt
                var now by remember(prompt) { mutableStateOf(System.currentTimeMillis() / 1000) }
                LaunchedEffect(prompt) {
                    while (true) {
                        delay(1_000)
                        now = System.currentTimeMillis() / 1000
                    }
                }
                Body("On your phone or computer, open", Secondary)
                Text(displayUrl(prompt.verificationUrl), fontSize = 40.sp, color = Primary)
                Body("and enter this code:", Secondary)
                Text(prompt.userCode, fontSize = 64.sp, letterSpacing = 6.sp, color = Primary)
                val left = prompt.expiresAtUnix.toLong() - now
                Body("Waiting for approval… the code expires in ${formatRemaining(left)}.", Secondary)
                Button(onClick = leave, modifier = Modifier.focusRequester(action)) { Text("Cancel") }
            }
            is LinkStep.Linked -> {
                Body(current.account)
                Button(onClick = onExit, modifier = Modifier.focusRequester(action)) { Text("Done") }
            }
            LinkStep.Expired -> Retry("The code expired before it was entered.", action) { attempt++ }
            LinkStep.Denied -> Retry("The sign-in was declined.", action) { attempt++ }
            is LinkStep.Failed -> Retry(current.message, action) { attempt++ }
        }
    }
}

@Composable
private fun Retry(problem: String, focus: FocusRequester, onRetry: () -> Unit) {
    Body(problem, ErrorText)
    Button(onClick = onRetry, modifier = Modifier.focusRequester(focus)) { Text("Get a new code") }
}

@Composable
private fun InstallScreen(
    core: AndroidCore,
    packagesDir: File?,
    debugPackagesDir: File?,
    trustedKeys: List<String>,
    onInstalled: () -> Unit,
    onExit: () -> Unit,
) {
    var rescan by remember { mutableStateOf(0) }
    var packages by remember { mutableStateOf<List<File>>(emptyList()) }
    var preview by remember { mutableStateOf<Pair<File, InstallPreview>?>(null) }
    var busy by remember { mutableStateOf(false) }
    var message by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(rescan) {
        packages = withContext(Dispatchers.IO) { findPackages(packagesDir, debugPackagesDir) }
    }
    BackHandler { if (preview != null) preview = null else onExit() }

    Page("Install add-on") {
        message?.let { Body(it) }
        error?.let { Body(it, ErrorText) }
        val pending = preview
        if (pending != null) {
            ConsentPanel(
                preview = pending.second,
                busy = busy,
                onApprove = {
                    busy = true
                    error = null
                    scope.launch {
                        onIo {
                            core.installSigned(pending.first.absolutePath, trustedKeys, pending.second.permissionHash)
                        }.onSuccess {
                            message = "Installed ${it.name} ${it.version}."
                            preview = null
                            onInstalled()
                        }.onFailure { error = it.userMessage() }
                        busy = false
                    }
                },
                onCancel = { preview = null },
            )
        } else {
            if (trustedKeys.isEmpty()) {
                Body(
                    "This build trusts no signing keys, so nothing can be installed. " +
                        "Rebuild with -Prvah.trustedKeys=<hex public key>.",
                    ErrorText,
                )
            }
            Body("Copy a signed package and its .sig file to:", Secondary)
            Body(packagesDir?.absolutePath ?: "(app storage unavailable)")
            Body("for example: adb push real-debrid.rvah real-debrid.rvah.sig <that folder>", Secondary)
            debugPackagesDir?.let { Body("A debug build also looks in ${it.absolutePath}", Secondary) }
            val first = rememberInitialFocus(packages.size)
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Button(onClick = { rescan++ }, modifier = if (packages.isEmpty()) Modifier.focusRequester(first) else Modifier) {
                    Text("Rescan")
                }
            }
            LazyColumn(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                items(packages.size) { index ->
                    val file = packages[index]
                    Button(
                        onClick = {
                            error = null
                            message = null
                            scope.launch {
                                onIo { core.previewInstall(file.absolutePath, trustedKeys) }
                                    .onSuccess { preview = file to it }
                                    .onFailure { error = it.userMessage() }
                            }
                        },
                        modifier = if (index == 0) Modifier.focusRequester(first) else Modifier,
                    ) { Text(file.name) }
                }
            }
        }
    }
}

@Composable
private fun ConsentPanel(
    preview: InstallPreview,
    busy: Boolean,
    onApprove: () -> Unit,
    onCancel: () -> Unit,
) {
    val verb = if (preview.isUpdate) "Update" else "Install"
    Body("$verb ${preview.name} ${preview.version}?", Primary)
    Body("Signed by trusted key ${keyFingerprint(preview.signerKeyHex)}", Secondary)
    Body("It will be allowed to:", Secondary)
    Body("• provide: ${preview.capabilities.joinToString().ifEmpty { "nothing" }}")
    Body(
        "• reach the network: " +
            (if (preview.network.isEmpty()) "no hosts" else preview.network.joinToString()),
    )
    Body("• store up to ${formatBytes(preview.storageBytes.toLong())}")
    Body("• read secrets: ${preview.secrets.joinToString().ifEmpty { "none" }}")
    if (preview.web) Body("• open web pages full screen")
    if (preview.companion) Body("• start streams through the RVAH Tor app")
    val approve = rememberInitialFocus(preview.permissionHash)
    Row(horizontalArrangement = Arrangement.spacedBy(18.dp)) {
        Button(onClick = { if (!busy) onApprove() }, modifier = Modifier.focusRequester(approve)) {
            Text(if (busy) "Installing…" else if (preview.isUpdate) "Approve and update" else "Approve and install")
        }
        Button(onClick = onCancel) { Text("Cancel") }
    }
}

@Composable
private fun DiagnosticsScreen(core: AndroidCore, onExit: () -> Unit) {
    BackHandler(onBack = onExit)
    var reload by remember { mutableStateOf(0) }
    var events by remember { mutableStateOf<List<DiagnosticRecord>?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(reload) {
        onIo { core.diagnostics(200u) }
            .onSuccess { events = it }
            .onFailure { error = it.userMessage() }
    }
    Page("Diagnostics") {
        val first = rememberInitialFocus(Unit)
        Button(onClick = { reload++ }, modifier = Modifier.focusRequester(first)) { Text("Refresh") }
        error?.let { Body(it, ErrorText) }
        val loaded = events
        when {
            loaded == null -> Body("Loading…")
            loaded.isEmpty() -> Body("No diagnostic events.")
            // Each event takes focus: on a TV a list scrolls by moving the
            // focus through it, and plain text gave the D-pad nothing to
            // move to below Refresh.
            else -> LazyColumn(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                items(loaded) { event ->
                    val source = event.addonId?.let { " · $it" }.orEmpty()
                    var focused by remember { mutableStateOf(false) }
                    Box(
                        Modifier
                            .fillMaxWidth()
                            .onFocusChanged { focused = it.isFocused }
                            .focusable()
                            .background(
                                if (focused) Color.White.copy(alpha = 0.12f) else Color.Transparent,
                                RoundedCornerShape(6.dp),
                            )
                            .padding(horizontal = 8.dp, vertical = 4.dp),
                    ) {
                        Body(
                            "${event.level}$source · ${event.code}: ${event.message}",
                            if (event.level == "error") ErrorText else Secondary,
                        )
                    }
                }
            }
        }
    }
}

/**
 * Run a blocking Rust call on the IO dispatcher. Unlike `runCatching`, this
 * rethrows cancellation, so leaving a screen never reports "cancelled" as a
 * failure into shared state such as the player.
 */
internal suspend fun <T> onIo(block: () -> T): Result<T> = try {
    Result.success(withContext(Dispatchers.IO) { block() })
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (error: Throwable) {
    Result.failure(error)
}

/**
 * [onIo] for a block that makes something somebody must end. When the
 * caller is cancelled in the moment the block finishes, its result is
 * discarded and the caller never sees it: [abandon] gets it then.
 */
internal suspend fun <T : Any> onIoOwned(abandon: (T) -> Unit, block: () -> T): Result<T> {
    val made = java.util.concurrent.atomic.AtomicReference<T?>()
    try {
        return onIo { block().also(made::set) }.also { made.set(null) }
    } finally {
        made.getAndSet(null)?.let(abandon)
    }
}

@Composable
internal fun Page(title: String, content: @Composable () -> Unit) {
    // A small title: the screen is for what it lists.
    Column(
        Modifier.fillMaxSize().padding(horizontal = 32.dp, vertical = 16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Text(title, fontSize = 20.sp, color = Secondary)
        content()
    }
}

@Composable
internal fun Body(text: String, color: Color = Primary) {
    Text(text, color = color, fontSize = 18.sp)
}

/**
 * A requester that takes D-pad focus once its target is composed, and again
 * whenever [key] changes, so every screen starts with a focused control.
 */
@Composable
internal fun rememberInitialFocus(key: Any?, enabled: Boolean = true): FocusRequester {
    val requester = remember { FocusRequester() }
    LaunchedEffect(key, enabled) {
        if (!enabled) return@LaunchedEffect
        // Wait a frame first: a control composed with this effect starts
        // watching its focus in an effect of its own, and a focus change it
        // misses leaves it focused but drawn unfocused. A lazy row is
        // composed during layout, possibly a frame later; a screen with
        // nothing focusable never attaches the requester. Both are harmless.
        repeat(3) {
            withFrameNanos { }
            if (runCatching { requester.requestFocus() }.isSuccess) return@LaunchedEffect
        }
    }
    return requester
}

/** A folder of folders (a series' seasons, say): its folders as columns. */
@Composable
private fun FolderBoard(
    core: AndroidCore,
    target: Screen.Board,
    state: BoardState,
    scope: CoroutineScope,
    onOpen: (ColumnSpec, CatalogEntry) -> Unit,
    onExit: () -> Unit,
) {
    BackHandler(onBack = onExit)
    var columns by remember(target) { mutableStateOf<List<ColumnSpec>?>(null) }
    var failure by remember(target) { mutableStateOf<String?>(null) }
    LaunchedEffect(target) {
        onIo { core.browse(target.addonId, target.path, null) }
            .onSuccess { page ->
                columns = page.entries.filterIsInstance<CatalogEntry.Directory>()
                    .map { ColumnSpec(target.addonId, it.title, it.subtitle, it.path) }
            }
            .onFailure { failure = it.userMessage() }
    }
    Column(Modifier.fillMaxSize().padding(top = 16.dp)) {
        Text(target.title, fontSize = 20.sp, color = Secondary, modifier = Modifier.padding(start = 32.dp, bottom = 8.dp))
        val shown = columns
        when {
            shown != null -> Board(core, shown, state, scope, onOpen)
            failure != null -> Text(failure.orEmpty(), color = ErrorText, modifier = Modifier.padding(horizontal = 32.dp))
            else -> Text("Loading…", color = Secondary, modifier = Modifier.padding(horizontal = 32.dp))
        }
    }
}
