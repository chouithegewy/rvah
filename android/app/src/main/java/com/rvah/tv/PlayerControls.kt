package com.rvah.tv

/** How long the player's controls stay up after the last key press. */
const val CONTROLS_HIDE_AFTER_MS = 3_500L

/**
 * Whether the controls hide by themselves: only while the video plays.
 * Paused, buffering, still resolving or failed, they stay up, since the
 * status line and buttons are what the viewer needs then.
 */
fun controlsAutoHide(started: Boolean, isPlaying: Boolean, failed: Boolean): Boolean =
    started && isPlaying && !failed

/**
 * Whether the player keeps the screen on: while a video starts, to its
 * first picture ([pictured]), and while it plays. Without it a device that
 * dreams on a timer puts its screensaver over a film minutes after the last
 * key. Paused or failed, the device may dim and dream as on any other
 * screen.
 */
fun keepsScreenOn(pictured: Boolean, isPlaying: Boolean, failed: Boolean): Boolean =
    !failed && (!pictured || isPlaying)

/** How far one press of Left or Right moves the film while the controls are hidden. */
const val NUDGE_STEP_MS = 10_000L

/** A held Left or Right steps at most this often: about a minute of film for each second held. */
const val NUDGE_REPEAT_EVERY_MS = 150L

/** The seek is made this long after the last step, so that steps in a row are one seek. */
const val NUDGE_SETTLE_MS = 600L

/** A position as on a clock: "0:05", "12:34", "1:02:03"; "–:––" when it is not known. */
fun formatPosition(ms: Long): String {
    if (ms < 0) return "–:––"
    val seconds = ms / 1000
    val (h, m, s) = Triple(seconds / 3600, seconds / 60 % 60, seconds % 60)
    return if (h > 0) "%d:%02d:%02d".format(h, m, s) else "%d:%02d".format(m, s)
}

/** Which way Left or Right moves the film: only while the controls are hidden (with them up, they move between buttons). */
fun nudgeDirection(left: Boolean, right: Boolean, controlsShown: Boolean): Int? = when {
    controlsShown -> null
    left -> -1
    right -> +1
    else -> null
}

/**
 * Seeking by Left and Right while the controls are hidden. Each press moves
 * a target ten seconds from the one before (from the film's position at the
 * first), within the film; a held key steps at most every
 * [NUDGE_REPEAT_EVERY_MS]. The seek itself is made once, when the presses
 * have stopped for [NUDGE_SETTLE_MS]: through the companion each seek is a
 * new read of the stream, and a held key would otherwise ask for dozens.
 */
class SeekNudge {
    /** Where the film will be sent; null when nothing is pending. */
    var targetMs: Long? = null
        private set
    private var lastStepAtMs: Long? = null

    /**
     * A press toward [direction] (-1 back, +1 ahead) at [nowMs], or a repeat
     * of a held key, from [positionMs] in a film of [durationMs] (null: not
     * known). Whether it stepped.
     */
    fun press(direction: Int, repeat: Boolean, nowMs: Long, positionMs: Long, durationMs: Long?): Boolean {
        val last = lastStepAtMs
        if (repeat && last != null && nowMs - last < NUDGE_REPEAT_EVERY_MS) return false
        val from = targetMs ?: positionMs
        targetMs = (from + direction * NUDGE_STEP_MS).coerceIn(0L, durationMs ?: Long.MAX_VALUE)
        lastStepAtMs = nowMs
        return true
    }

    /** How far the target is from [positionMs]: what the steps add up to. */
    fun stepsFrom(positionMs: Long): Long? = targetMs?.minus(positionMs)

    /** The position to seek to at [nowMs], once the steps have stopped long enough; it is then no longer pending. */
    fun due(nowMs: Long): Long? {
        val target = targetMs ?: return null
        val last = lastStepAtMs ?: return null
        if (nowMs - last < NUDGE_SETTLE_MS) return null
        targetMs = null
        lastStepAtMs = null
        return target
    }
}

/** How long the position the film was sent to stays on screen after the seek. */
const val NUDGE_SHOWN_AFTER_MS = 1_500L

/** What the steps add up to: "−20 s", "+10 s", "−1:30". */
fun nudgeSum(deltaMs: Long): String {
    val sign = if (deltaMs < 0) "−" else "+"
    val seconds = kotlin.math.abs(deltaMs) / 1000
    return if (seconds < 60) "$sign$seconds s" else sign + formatPosition(seconds * 1000)
}

/** The debug log's line for a seek: where from, where to, how far, and whether the player moved the target ([adjusted]). */
fun seekLine(fromMs: Long, toMs: Long, adjusted: Boolean): String =
    "seek from ${formatPosition(fromMs)} to ${formatPosition(toMs)} (${nudgeSum(toMs - fromMs)})" +
        if (adjusted) ", moved by the player" else ""
