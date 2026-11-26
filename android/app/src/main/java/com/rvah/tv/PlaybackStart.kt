package com.rvah.tv

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePreparedPlayback

/** Why the player screen asks for something to be prepared. */
internal data class StartRequest(
    /** The sentence for the last try, when what it prepared was played and did not start. */
    val failedAtStart: String? = null,
    /** True when what was playing lost its stream, and the same is to be prepared again. */
    val again: Boolean = false,
)

/** What a start needs of the player and of its screen, from Play to the first picture and after. */
internal interface StartHost {
    /** The clock the minute of a start is counted on. */
    fun nowMs(): Long

    /**
     * Prepare what to play, off the main thread, and say when the try of each
     * release begins ([tryBegan]): what comes back is the last of them.
     * Throws when nothing can be prepared.
     */
    suspend fun prepare(request: StartRequest, tryBegan: () -> Unit): NativePreparedPlayback

    /** Play it, from [resumeAtMs] when a film goes on after its stream was lost. */
    fun play(prepared: NativePreparedPlayback, resumeAtMs: Long?)

    /** Stop the player, and with it its stream and its session. */
    fun stop()

    /** The companion's answer to `status` for [stream]. */
    suspend fun status(stream: String): CompanionAnswer

    /** What plays has shown itself: it plays, or it is ready and the person paused it. */
    val hasPicture: Boolean

    /** The player gave up. */
    val failed: Boolean

    val positionMs: Long

    /** Suspends until the player gave up, or plays again after it did not. */
    suspend fun failureOrResume()

    /** A try is under way with nothing to play yet; [line] says why there is another. */
    fun preparing(line: String?)

    /** Something was prepared and is the player's now. */
    fun handedOver()

    /** The companion's line while the first picture is awaited; null when the wait is over. */
    fun waiting(line: String?)

    /** A web page, which another player shows. */
    fun web(prepared: NativePreparedPlayback)

    /** The end, with the sentence to show; [ofRelease] when it is a verdict on the release chosen. */
    fun ended(message: String, ofRelease: Boolean)

    /** A line for the debug log. */
    fun said(what: String)
}

/** Whether [answer] to `status` says the stream is no more: unknown to the companion, dead, or the companion gone. */
internal fun companionGone(answer: CompanionAnswer): Boolean = when (answer) {
    is CompanionAnswer.Missing -> true
    // One call that failed says nothing.
    is CompanionAnswer.Failed -> false
    is CompanionAnswer.Json -> CompanionStatus.parse(answer.json).let { it == null || it.state == "dead" }
}

/**
 * Play what [host] prepares, and see it through.
 *
 * To the first picture, a companion stream is watched four times a second
 * ([startVerdict]): the wait for it is part of the try that prepared it, and
 * its minute counts from when that try began, not from Play, so that a
 * release reached behind others has its own. One that does not start is
 * stopped and what is next is asked for; the companion's own trouble ends
 * the start.
 *
 * After that, the stream can be lost: the companion stops what nobody has
 * read for ten minutes, which a long pause is, and it can die. When the
 * player gives up, or plays again after a pause, and the stream is gone,
 * the same is prepared again and the film goes on from where it was. A
 * pause's wait so comes when Play is pressed, not when the buffer runs dry.
 * Lost again within a minute, it ends. Any other failure is the player's
 * own to show.
 *
 * Returns when there is nothing more to watch; cancel it when the screen is
 * left, which stops the player itself.
 */
internal suspend fun superviseStart(host: StartHost, requestedAtMs: Long) {
    var request = StartRequest()
    var resumeAtMs: Long? = null
    var lastAgainAtMs: Long? = null
    var began = requestedAtMs
    while (true) {
        val prepared = try {
            host.prepare(request) { began = host.nowMs() }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Throwable) {
            val message = e.userMessage()
            host.said("failed \"$message\"")
            host.ended(message, ofRelease = e !is CompanionDown)
            return
        }
        request = StartRequest()
        host.handedOver()
        host.said("prepared")
        if (prepared.isWeb) {
            host.web(prepared)
            return
        }
        host.play(prepared, resumeAtMs)
        // Anything but a companion stream is the player's from here on.
        val stream = prepared.companionStream ?: return

        var line: String? = null
        var verdict: StartVerdict
        while (true) {
            verdict = startVerdict(host.status(stream), host.hasPicture, host.failed, host.nowMs() - began)
            val waiting = verdict as? StartVerdict.Waiting ?: break
            waiting.line?.let {
                if (it != line) host.said("stream \"$it\"")
                line = it
                host.waiting(it)
            }
            delay(COMPANION_POLL_MS)
        }
        host.waiting(null)
        when (val end = verdict) {
            is StartVerdict.Failed -> {
                host.said("start failed \"${end.reason}\"")
                host.stop()
                host.preparing("That release did not start; trying another…")
                request = StartRequest(failedAtStart = end.reason)
                continue
            }
            is StartVerdict.Down -> {
                host.said("failed \"${end.reason}\"")
                host.stop()
                host.ended(end.reason, ofRelease = false)
                return
            }
            else -> Unit
        }

        // Playing, until its stream is lost.
        while (true) {
            host.failureOrResume()
            if (!companionGone(host.status(stream))) {
                if (host.failed) return
                continue
            }
            val now = host.nowMs()
            if (mayPrepareAgain(lastAgainAtMs, now)) {
                lastAgainAtMs = now
                break
            }
            if (host.failed) {
                host.said("failed: the stream was lost again")
                host.stop()
                host.ended("The stream stopped again, right after it was started again", ofRelease = false)
                return
            }
        }
        resumeAtMs = host.positionMs
        host.said("stream gone; preparing it again at $resumeAtMs ms")
        host.stop()
        host.preparing("The stream was stopped; starting it again…")
        request = StartRequest(again = true)
    }
}
