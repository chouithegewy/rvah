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
        // A start, to its first picture, which through Tor takes seconds, and the film itself: no screensaver over either.
        assertTrue(keepsScreenOn(pictured = false, isPlaying = false, failed = false))
        assertTrue(keepsScreenOn(pictured = true, isPlaying = true, failed = false))
        // Paused after it showed itself, or failed: the device may dim and dream as it would on any screen.
        assertFalse(keepsScreenOn(pictured = true, isPlaying = false, failed = false))
        assertFalse(keepsScreenOn(pictured = false, isPlaying = false, failed = true))
        assertFalse(keepsScreenOn(pictured = true, isPlaying = true, failed = true))
    }
}
