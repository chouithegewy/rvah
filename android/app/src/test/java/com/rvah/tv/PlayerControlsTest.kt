package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PlayerControlsTest {
    @Test fun controlsHideOnlyWhilePlaying() {
        assertTrue(controlsAutoHide(started = true, isPlaying = true, failed = false))
        assertFalse(controlsAutoHide(started = true, isPlaying = false, failed = false))
        assertFalse(controlsAutoHide(started = false, isPlaying = false, failed = false))
        assertFalse(controlsAutoHide(started = true, isPlaying = true, failed = true))
    }

    @Test fun aPositionReadsAsOnAClock() {
        assertEquals("0:00", formatPosition(0))
        assertEquals("0:05", formatPosition(5_400))
        assertEquals("12:34", formatPosition(754_000))
        assertEquals("1:02:03", formatPosition(3_723_000))
        // Unknown, or not yet a number.
        assertEquals("–:––", formatPosition(-1))
    }

    @Test fun leftAndRightStepTenSecondsFromWhereTheFilmIs() {
        val nudge = SeekNudge()
        assertTrue(nudge.press(-1, repeat = false, nowMs = 0, positionMs = 600_000, durationMs = 7_200_000))
        assertEquals(590_000L, nudge.targetMs)
        // The next press steps on from the target, not from the position, which has not moved yet.
        nudge.press(-1, repeat = false, nowMs = 300, positionMs = 600_300, durationMs = 7_200_000)
        assertEquals(580_000L, nudge.targetMs)
        nudge.press(+1, repeat = false, nowMs = 500, positionMs = 600_500, durationMs = 7_200_000)
        assertEquals(590_000L, nudge.targetMs)
        assertEquals(-10_000L, nudge.stepsFrom(600_000))
    }

    @Test fun aStepStopsAtTheStartAndAtTheEnd() {
        val back = SeekNudge()
        back.press(-1, repeat = false, nowMs = 0, positionMs = 4_000, durationMs = 7_200_000)
        assertEquals(0L, back.targetMs)
        val ahead = SeekNudge()
        ahead.press(+1, repeat = false, nowMs = 0, positionMs = 7_195_000, durationMs = 7_200_000)
        assertEquals(7_200_000L, ahead.targetMs)
        // Of a stream whose length is not known, only the start bounds it.
        val unknown = SeekNudge()
        unknown.press(+1, repeat = false, nowMs = 0, positionMs = 50_000, durationMs = null)
        assertEquals(60_000L, unknown.targetMs)
    }

    @Test fun aHeldKeyStepsAtMostEveryFewHundredthsOfASecond() {
        val nudge = SeekNudge()
        nudge.press(-1, repeat = false, nowMs = 0, positionMs = 600_000, durationMs = 7_200_000)
        // Repeats come every 50 ms or so: most are let pass.
        assertFalse(nudge.press(-1, repeat = true, nowMs = 50, positionMs = 600_000, durationMs = 7_200_000))
        assertFalse(nudge.press(-1, repeat = true, nowMs = 100, positionMs = 600_000, durationMs = 7_200_000))
        assertTrue(nudge.press(-1, repeat = true, nowMs = NUDGE_REPEAT_EVERY_MS, positionMs = 600_000, durationMs = 7_200_000))
        assertEquals(580_000L, nudge.targetMs)
        // A fresh press is never let pass.
        assertTrue(nudge.press(-1, repeat = false, nowMs = NUDGE_REPEAT_EVERY_MS + 10, positionMs = 600_000, durationMs = 7_200_000))
    }

    @Test fun theSeekIsMadeOnceTheStepsHaveStopped() {
        val nudge = SeekNudge()
        nudge.press(-1, repeat = false, nowMs = 1_000, positionMs = 600_000, durationMs = 7_200_000)
        assertNull(nudge.due(nowMs = 1_000 + NUDGE_SETTLE_MS - 1))
        assertEquals(590_000L, nudge.due(nowMs = 1_000 + NUDGE_SETTLE_MS))
        // Made once: nothing is pending after it.
        assertNull(nudge.targetMs)
        assertNull(nudge.due(nowMs = 9_000))
    }

    @Test fun onlyLeftAndRightSeekWhileTheControlsAreHidden() {
        assertEquals(-1, nudgeDirection(left = true, right = false, controlsShown = false))
        assertEquals(+1, nudgeDirection(left = false, right = true, controlsShown = false))
        // With the controls up, they move between the buttons.
        assertNull(nudgeDirection(left = true, right = false, controlsShown = true))
        assertNull(nudgeDirection(left = false, right = false, controlsShown = false))
    }

    @Test fun whatTheStepsAddUpToIsSaidShortly() {
        assertEquals("−20 s", nudgeSum(-20_000))
        assertEquals("+10 s", nudgeSum(10_000))
        assertEquals("−1:30", nudgeSum(-90_000))
    }

    @Test fun aSeekIsOneLineOfTheLog() {
        assertEquals("seek from 1:37 to 1:17 (−20 s)", seekLine(97_000, 77_000, adjusted = false))
        assertEquals("seek from 0:05 to 0:00 (−5 s), moved by the player", seekLine(5_000, 0, adjusted = true))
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
