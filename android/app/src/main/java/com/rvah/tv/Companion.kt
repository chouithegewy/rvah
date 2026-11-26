package com.rvah.tv

import android.content.Context
import android.content.pm.PackageManager
import java.util.concurrent.CancellationException
import java.util.concurrent.atomic.AtomicReference
import org.json.JSONObject
import uniffi.rvah_android.AndroidCompanion
import uniffi.rvah_android.AndroidCoreInterface
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePreparedPlayback

/** The way to the companion app's control calls: its own method and argument, its JSON back. */
fun interface CompanionChannel {
    fun call(method: String, arg: String): CompanionAnswer

    /**
     * Why the companion would not take the last stream an add-on asked it to
     * prepare, when the reason was its own and not the release's (see
     * [prepareTrouble]); told once. Null when it took it, and from a channel
     * that does not watch.
     */
    fun takeTrouble(): String? = null
}

/**
 * The channel add-ons reach the companion through, which remembers when a
 * `prepare` could not be taken for the companion's own reasons. The app
 * carried the call, so it knows what the add-on can only pass on: whatever
 * the add-on then answers, no other release would have done better.
 */
class WatchedCompanion(private val inner: CompanionChannel) : CompanionChannel, AndroidCompanion {
    private val trouble = AtomicReference<String?>()

    override fun call(method: String, arg: String): CompanionAnswer {
        val answer = inner.call(method, arg)
        if (method == "prepare") trouble.set(prepareTrouble(answer))
        return answer
    }

    override fun takeTrouble(): String? = trouble.getAndSet(null)
}

internal const val COMPANION_NOT_INSTALLED = "The RVAH Tor app is not installed"
internal const val COMPANION_SILENT = "The RVAH Tor app does not answer"

/**
 * The sentence for a `prepare` the companion would not take for its own
 * reasons: it is missing, it did not answer, Tor is not connected, storage
 * is low, it is busy or stopped. Null when it took the stream, and when it
 * turned down what was asked (`bad_request`): that is for the add-on to
 * judge.
 */
internal fun prepareTrouble(answer: CompanionAnswer): String? = when (answer) {
    is CompanionAnswer.Missing -> COMPANION_NOT_INSTALLED
    is CompanionAnswer.Failed -> COMPANION_SILENT
    is CompanionAnswer.Json -> {
        val read = runCatching { JSONObject(answer.json) }.getOrNull()
        val error = read?.optJSONObject("error")
        when {
            read == null -> "The RVAH Tor app gave an answer RVAH cannot read"
            error == null || error.optString("code") == "bad_request" -> null
            else -> error.optString("message").ifEmpty { "The RVAH Tor app cannot take a stream now" }
        }
    }
}

/** No companion to call: no such provider, or one that is not RVAH Tor signed like this app. */
internal class NoCompanion : Exception()

/**
 * One call to the companion's provider, read as an answer. [ask] returns
 * the provider's JSON, null when it sent none, and throws what the platform
 * throws. Only the kind of a failure is passed on: its text can name the
 * provider.
 */
internal fun companionAnswer(ask: () -> String?): CompanionAnswer = try {
    ask()?.let { CompanionAnswer.Json(it) } ?: CompanionAnswer.Failed("no answer")
} catch (_: NoCompanion) {
    CompanionAnswer.Missing
} catch (_: SecurityException) {
    // Installed, and it will not have this app: signed with another key.
    CompanionAnswer.Missing
} catch (e: Exception) {
    // The provider died meanwhile, or is from before this method: a call
    // that failed, which may work when asked again.
    CompanionAnswer.Failed(e.javaClass.simpleName)
}

/**
 * The companion app (RVAH Tor), reached through its content provider. A
 * signature permission keeps other apps out of the companion; the check
 * here keeps another app from standing in for it, since what is asked of
 * it names what the person watches.
 *
 * The provider is held by an unstable reference: Android kills the clients
 * of a provider whose process dies, unless their hold on it is unstable,
 * and a companion that crashes must not take RVAH with it.
 */
class CompanionClient(context: Context) : CompanionChannel {
    private val app = context.applicationContext

    override fun call(method: String, arg: String): CompanionAnswer = companionAnswer {
        requireCompanion(app)
        val client = app.contentResolver.acquireUnstableContentProviderClient(COMPANION_AUTHORITY) ?: throw NoCompanion()
        try {
            client.call(method, arg, null)?.getString("json")
        } finally {
            @Suppress("DEPRECATION")
            client.release()
        }
    }
}

internal const val COMPANION_AUTHORITY = "com.rvah.tor.stream"
private const val COMPANION_PACKAGE = "com.rvah.tor"

/**
 * Throws [NoCompanion] unless the provider under the companion's authority
 * belongs to the companion's package and that package is signed like this
 * app.
 */
internal fun requireCompanion(context: Context) {
    val packages = context.packageManager
    @Suppress("DEPRECATION")
    val owner = packages.resolveContentProvider(COMPANION_AUTHORITY, 0)?.packageName
    if (owner != COMPANION_PACKAGE ||
        packages.checkSignatures(context.packageName, COMPANION_PACKAGE) != PackageManager.SIGNATURE_MATCH
    ) {
        throw NoCompanion()
    }
}

/** A stream's status, as the companion gives it: what a start waits on, and nothing else of it. */
internal data class CompanionStatus(
    /** `starting`, `ready` or `dead`. */
    val state: String,
    /** While starting: `tor`, `peers`, `metadata` or `buffering`. */
    val stage: String?,
    val torProgress: Int,
    val peersFound: Int,
    val bufferedS: Double,
    val neededS: Double,
    val fileName: String?,
    /** Known once the companion has the file list and has picked the file: from then on the stream can be opened. */
    val fileBytes: Long?,
    val deadReason: String?,
) {
    companion object {
        /** Null for the companion's error answer, and for anything that is not a status. */
        fun parse(json: String): CompanionStatus? {
            val o = runCatching { JSONObject(json) }.getOrNull() ?: return null
            if (o.isNull("state")) return null
            fun text(key: String) = if (o.isNull(key)) null else o.optString(key)
            return CompanionStatus(
                state = o.optString("state"),
                stage = text("stage"),
                torProgress = o.optInt("tor_progress"),
                peersFound = o.optInt("peers_found"),
                bufferedS = o.optDouble("buffered_s", 0.0),
                neededS = o.optDouble("needed_s", 10.0),
                fileName = text("file_name"),
                fileBytes = if (o.isNull("file_bytes")) null else o.optLong("file_bytes"),
                deadReason = text("dead_reason"),
            )
        }
    }
}

/** The waiting screen's line for [status]. */
internal fun companionProgress(status: CompanionStatus): String = when {
    status.stage == "tor" -> "Starting Tor… ${status.torProgress} %"
    status.stage == "peers" -> "Finding peers · ${status.peersFound} found"
    status.stage == "metadata" -> "Reading the file list…"
    status.stage == "buffering" || status.state == "ready" ->
        "Buffering ${status.bufferedS.toInt()} s of ${status.neededS.toInt()} s"
    else -> "Starting through Tor…"
}

/** A companion stream that will not play, with the sentence to show for it. */
internal class CompanionFailed(val reason: String) : Exception(reason)

/**
 * The companion cannot stream anything now, with the sentence to show for
 * it: it is missing, does not answer, or has no Tor. Unlike
 * [CompanionFailed] it is no verdict on a release, and no other release is
 * tried.
 */
internal class CompanionDown(val reason: String) : Exception(reason)

/** A stream with no file after this long is a failed release: the next one is tried. */
internal const val COMPANION_START_LIMIT_MS = 60_000L

/** How often the status is read while a start is awaited. */
internal const val COMPANION_POLL_MS = 250L

/**
 * Wait until the stream the companion called [streamId] can be opened: until
 * its status names the file. The player opens it then and decides for itself
 * when it has enough to play; it does not wait for the companion's `ready`.
 * [progress] hears a line for every status read.
 *
 * A stream that is dead, unknown to the companion, or without a file after
 * [limitMs] fails with [CompanionFailed] and is stopped first; so is one
 * nobody is waiting for any more ([wanted] turned false), which ends with a
 * [CancellationException]. One call that fails is asked again.
 *
 * When the wait ends for the companion's own reasons it fails with
 * [CompanionDown]: the companion is gone, it has not answered at the limit,
 * or Tor is still connecting then. Call off the main thread.
 */
internal fun awaitCompanionStream(
    channel: CompanionChannel,
    streamId: String,
    progress: (String) -> Unit,
    wanted: () -> Boolean,
    pacing: Pacing = RealPacing,
    limitMs: Long = COMPANION_START_LIMIT_MS,
    everyMs: Long = COMPANION_POLL_MS,
): CompanionStatus {
    val began = pacing.now()
    fun stop() {
        channel.call("stop", streamId)
    }
    // Of the last look: whether the companion answered, and how far the start was.
    var silent = false
    var stage: String? = null
    while (true) {
        if (!wanted()) {
            stop()
            throw CancellationException("the player was left")
        }
        silent = false
        when (val answer = channel.call("status", streamId)) {
            is CompanionAnswer.Missing -> throw CompanionDown(COMPANION_NOT_INSTALLED)
            is CompanionAnswer.Failed -> silent = true
            is CompanionAnswer.Json -> {
                val status = CompanionStatus.parse(answer.json)
                if (status == null) {
                    stop()
                    throw CompanionFailed("The stream stopped")
                }
                stage = status.stage
                progress(companionProgress(status))
                if (status.state == "dead") {
                    stop()
                    throw CompanionFailed(deadSentence(status.deadReason))
                }
                if (status.fileBytes != null) return status
            }
        }
        if (pacing.now() - began >= limitMs) {
            stop()
            when {
                silent -> throw CompanionDown(COMPANION_SILENT)
                // The next release would wait for the same Tor.
                stage == "tor" -> throw CompanionDown("Tor did not connect within a minute")
                else -> throw CompanionFailed("This release did not start within a minute")
            }
        }
        pacing.pause(everyMs)
    }
}

/** The sentence for a stream that died for [reason]. */
internal fun deadSentence(reason: String?): String = when (reason) {
    "no_peers" -> "No peers for this release"
    "no_metadata" -> "The release's file list could not be fetched"
    "no_video" -> "This release has no video file"
    else -> "The stream stopped"
}

/** What one look at a start says, between the player opening the stream and its first picture. */
internal sealed interface StartVerdict {
    /** The first picture is there. */
    data object Playing : StartVerdict

    /** Not yet; [line] is the companion's, null when it did not answer this once. */
    data class Waiting(val line: String?) : StartVerdict

    /** This release will not start: it is marked, and the next one tried. */
    data class Failed(val reason: String) : StartVerdict

    /** The companion cannot stream now: no other release would do better. */
    data class Down(val reason: String) : StartVerdict
}

/**
 * Judge a start from the companion's [answer] to `status`, whether the
 * player shows a picture ([playing]) or gave up ([playerFailed]), and the
 * time since the try began. The wait [awaitCompanionStream] began goes on
 * here: it ended when the file was known, and most of a start comes after
 * that.
 */
internal fun startVerdict(
    answer: CompanionAnswer,
    playing: Boolean,
    playerFailed: Boolean,
    elapsedMs: Long,
    limitMs: Long = COMPANION_START_LIMIT_MS,
): StartVerdict {
    if (playing) return StartVerdict.Playing
    val late = elapsedMs >= limitMs
    return when (answer) {
        is CompanionAnswer.Missing -> StartVerdict.Down(COMPANION_NOT_INSTALLED)
        is CompanionAnswer.Failed -> when {
            playerFailed -> StartVerdict.Failed("The stream could not be read")
            late -> StartVerdict.Down(COMPANION_SILENT)
            else -> StartVerdict.Waiting(null)
        }
        is CompanionAnswer.Json -> {
            val status = CompanionStatus.parse(answer.json)
            when {
                status == null -> StartVerdict.Failed("The stream stopped")
                status.state == "dead" -> StartVerdict.Failed(deadSentence(status.deadReason))
                playerFailed -> StartVerdict.Failed("The stream could not be read")
                late && status.stage == "tor" -> StartVerdict.Down("Tor did not connect within a minute")
                late -> StartVerdict.Failed("This release did not start within a minute")
                else -> StartVerdict.Waiting(companionProgress(status))
            }
        }
    }
}

/** A stream lost again this soon after it was prepared again is not prepared a third time. */
internal const val PREPARE_AGAIN_SPACING_MS = 60_000L

/**
 * Whether a stream the companion gave up during playback (it stops what
 * nobody read for ten minutes: a long pause) may be prepared again now, to
 * go on from where the film was. Not when it was only just prepared again:
 * then something else is wrong, and the player's error is shown.
 */
internal fun mayPrepareAgain(lastAgainAtMs: Long?, nowMs: Long): Boolean =
    lastAgainAtMs == null || nowMs - lastAgainAtMs >= PREPARE_AGAIN_SPACING_MS

/**
 * Stop every stream the companion runs, except those in [keep] that are
 * alive. RVAH is the companion's only host, and the companion runs one
 * stream at a time: anything else running there has nobody watching it and
 * would have the next `prepare` refused. Such a stream is left by an app
 * that was killed, by a start that was abandoned, or by an add-on whose call
 * failed after the companion had begun. A dead stream is stopped even when
 * kept: asked for again, it would only be found dead.
 *
 * Does nothing when the companion cannot list its streams. Call off the
 * main thread.
 */
internal fun stopOtherStreams(channel: CompanionChannel, keep: Set<String>) {
    val answer = channel.call("list", "") as? CompanionAnswer.Json ?: return
    val streams = runCatching { JSONObject(answer.json).optJSONArray("streams") }.getOrNull() ?: return
    for (index in 0 until streams.length()) {
        val stream = streams.optJSONObject(index) ?: continue
        val id = stream.optString("stream_id")
        if (id.isEmpty()) continue
        if (id !in keep || stream.optString("state") == "dead") channel.call("stop", id)
    }
}

/**
 * A playback that was prepared and that nobody will play: its stream is
 * stopped at the companion, and its session ended at the core. Call off the
 * main thread.
 */
internal fun abandonPrepared(prepared: NativePreparedPlayback, core: AndroidCoreInterface, companion: CompanionChannel) {
    prepared.companionStream?.let { runCatching { companion.call("stop", it) } }
    runCatching { core.stopPlayback(prepared.sessionId) }
}

/** Whether the companion still runs the stream it called [streamId]: it knows it, and it is not dead. */
internal fun companionStreamLives(channel: CompanionChannel, streamId: String): Boolean =
    (channel.call("status", streamId) as? CompanionAnswer.Json)
        ?.let { CompanionStatus.parse(it.json) }
        ?.let { it.state != "dead" }
        ?: false

/**
 * The companion stream to stop when playback moves from [previous] to
 * [next] (null: the player is left): the one [previous] played, unless
 * [next] plays it too.
 */
internal fun streamToStop(previous: PlaybackSpec?, next: PlaybackSpec?): String? =
    previous?.companionStream?.takeIf { it != next?.companionStream }

/** While RVAH is in front, the companion is asked this often to keep Tor running; it holds for twice as long. */
internal const val WARM_EVERY_MS = 300_000L

/**
 * Ask the companion to keep Tor running, when some enabled add-on may use
 * it ([wanted]): starting Tor is seconds a start has not got. Says whether
 * it asked.
 */
internal fun keepWarm(channel: CompanionChannel, wanted: () -> Boolean): Boolean {
    if (!wanted()) return false
    channel.call("warm", "")
    return true
}
