package com.rvah.tv

import android.content.Context
import android.net.Uri
import java.util.concurrent.CancellationException
import org.json.JSONObject
import uniffi.rvah_android.AndroidCompanion
import uniffi.rvah_android.CompanionAnswer

/** The way to the companion app's control calls: its own method and argument, its JSON back. */
fun interface CompanionChannel {
    fun call(method: String, arg: String): CompanionAnswer
}

/**
 * The companion app (RVAH Tor), reached through its content provider. It
 * accepts only apps signed with the key it was signed with; anything else,
 * and a device without it, answers [CompanionAnswer.Missing].
 */
class CompanionClient(context: Context) : CompanionChannel, AndroidCompanion {
    private val resolver = context.applicationContext.contentResolver

    override fun call(method: String, arg: String): CompanionAnswer = try {
        val json = resolver.call(PROVIDER, method, arg, null)?.getString("json")
        if (json == null) CompanionAnswer.Missing else CompanionAnswer.Json(json)
    } catch (_: SecurityException) {
        // Installed, and signed with another key.
        CompanionAnswer.Missing
    } catch (_: IllegalArgumentException) {
        // No such provider on this device.
        CompanionAnswer.Missing
    } catch (e: Exception) {
        CompanionAnswer.Failed(e.javaClass.simpleName)
    }

    private companion object {
        val PROVIDER: Uri = Uri.parse("content://com.rvah.tor.stream")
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
 * [CancellationException]. One call that fails is asked again. Call off the
 * main thread.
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
    while (true) {
        if (!wanted()) {
            stop()
            throw CancellationException("the player was left")
        }
        when (val answer = channel.call("status", streamId)) {
            is CompanionAnswer.Missing -> throw CompanionFailed("The RVAH Tor app is not installed")
            is CompanionAnswer.Failed -> Unit
            is CompanionAnswer.Json -> {
                val status = CompanionStatus.parse(answer.json)
                if (status == null) {
                    stop()
                    throw CompanionFailed("The stream stopped")
                }
                progress(companionProgress(status))
                if (status.state == "dead") {
                    stop()
                    throw CompanionFailed(
                        when (status.deadReason) {
                            "no_peers" -> "No peers for this release"
                            "no_metadata" -> "The release's file list could not be fetched"
                            "no_video" -> "This release has no video file"
                            else -> "The stream stopped"
                        },
                    )
                }
                if (status.fileBytes != null) return status
            }
        }
        if (pacing.now() - began >= limitMs) {
            stop()
            throw CompanionFailed("This release did not start within a minute")
        }
        pacing.pause(everyMs)
    }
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
