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
