package com.rvah.tv

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PlayerControlsTest {
    @Test fun controlsHideOnlyWhilePlaying() {
        assertTrue(controlsAutoHide(started = true, isPlaying = true, failed = false))
        assertFalse(controlsAutoHide(started = true, isPlaying = false, failed = false))
        assertFalse(controlsAutoHide(started = false, isPlaying = false, failed = false))
        assertFalse(controlsAutoHide(started = true, isPlaying = true, failed = true))
    }

    @Test fun theScreenStaysOnWhileAFilmStartsOrPlays() {
        // A start, which through Tor takes seconds, and the film itself: no screensaver over either.
        assertTrue(keepsScreenOn(started = false, isPlaying = false, failed = false))
        assertTrue(keepsScreenOn(started = true, isPlaying = true, failed = false))
        // Paused, or failed: the device may dim and dream as it would on any screen.
        assertFalse(keepsScreenOn(started = true, isPlaying = false, failed = false))
        assertFalse(keepsScreenOn(started = false, isPlaying = false, failed = true))
        assertFalse(keepsScreenOn(started = true, isPlaying = true, failed = true))
    }
}
