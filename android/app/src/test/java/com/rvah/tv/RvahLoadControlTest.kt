package com.rvah.tv

import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.LoadControl
import androidx.media3.exoplayer.analytics.PlayerId
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.SinglePeriodTimeline
import androidx.media3.exoplayer.source.TrackGroupArray
import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * The load control as Media3 drives it: prepared, tracks chosen, then asked
 * before every load whether to go on. A new Media3 that moves the
 * constructor's arguments or the hooks used here fails these.
 */
class RvahLoadControlTest {
    private val mib = 1024 * 1024
    private val companion = "content://com.rvah.tor.stream/stream/0123456789abcdef"
    private val https = "https://cdn.example/film.mkv"

    // The smallest plan: 24 MiB, and 16 MiB for a companion stream. Media3's own start is 12.5 MiB.
    private val plan = bufferPlan(maxHeapBytes = 48L * mib, totalRamBytes = 1024L * mib, lowRamDevice = false)
    private val id = PlayerId("")
    private val timeline = SinglePeriodTimeline(7_200_000_000L, true, false, false, null, MediaItem.EMPTY)
    private val period = MediaSource.MediaPeriodId(timeline.getUidOfPeriod(0))

    /** Ten seconds are buffered: far from the two minutes asked for, so only the bytes can stop the loading. */
    private fun asked() = LoadControl.Parameters(id, timeline, period, 0, 10_000_000, 1f, true, false, C.TIME_UNSET, C.TIME_UNSET)

    /** Loads until the control says stop, and returns what is held then. */
    private fun heldWhenLoadingStops(control: RvahLoadControl): Int {
        val allocator = control.getAllocator(id)
        while (control.shouldContinueLoading(asked())) {
            allocator.allocate()
            check(allocator.totalBytesAllocated <= 64 * mib) { "loading never stops" }
        }
        return allocator.totalBytesAllocated
    }

    @Test fun thePlanIsWhatTheTestExpects() {
        assertEquals(24 * mib, plan.targetBytes)
        assertEquals(16 * mib, plan.companionBytes)
    }

    @Test fun aCompanionStreamStopsLoadingAtItsOwnBudget() {
        var url: String? = companion
        val control = RvahLoadControl(plan) { url }
        control.onPrepared(id)
        control.onTracksSelected(asked(), TrackGroupArray.EMPTY, emptyArray())
        assertEquals(16 * mib, heldWhenLoadingStops(control))
        // The next video is another kind of stream: its budget follows.
        url = https
        control.onTracksSelected(asked(), TrackGroupArray.EMPTY, emptyArray())
        assertEquals(24 * mib, heldWhenLoadingStops(control))
    }

    @Test fun theBudgetHoldsFromPrepareOnAndNotOnlyOnceTracksAreChosen() {
        // A file whose tracks show late loads against the budget meanwhile,
        // not against Media3's 12.5 MiB for a player that has chosen nothing.
        val control = RvahLoadControl(plan) { https }
        control.onPrepared(id)
        assertEquals(24 * mib, heldWhenLoadingStops(control))
    }

    @Test fun playbackStartsOnAFullBudgetWithLittleTimeBuffered() {
        val control = RvahLoadControl(plan) { companion }
        control.onPrepared(id)
        heldWhenLoadingStops(control)
        // 16 MiB of an 80 Mbit/s film is 1.6 s: less than the five seconds a
        // restart asks for, and all there will ever be.
        val restart = LoadControl.Parameters(id, timeline, period, 0, 1_600_000, 1f, true, true, C.TIME_UNSET, C.TIME_UNSET)
        assertEquals(true, control.shouldStartPlayback(restart))
    }

    @Test fun mediaIsGivenThePlanForStreamingAndForLocalPlaybackAlike() {
        // Media3 keeps a second set of values for "local playback", which a
        // content:// address is; a companion stream must not get Media3's
        // defaults there, where the buffered time beats the byte budget.
        val control = RvahLoadControl(plan) { companion }
        fun field(name: String): Any? =
            DefaultLoadControl::class.java.getDeclaredField(name).apply { isAccessible = true }.get(control)
        assertEquals(false, field("prioritizeTimeOverSizeThresholds"))
        assertEquals(false, field("prioritizeTimeOverSizeThresholdsForLocalPlayback"))
        for (kind in listOf("", "ForLocalPlayback")) {
            assertEquals(plan.minBufferMs * 1000L, field("minBuffer${kind}Us"))
            assertEquals(plan.maxBufferMs * 1000L, field("maxBuffer${kind}Us"))
            assertEquals(plan.startMs * 1000L, field("bufferForPlayback${kind}Us"))
            assertEquals(plan.restartMs * 1000L, field("bufferForPlaybackAfterRebuffer${kind}Us"))
        }
    }
}
