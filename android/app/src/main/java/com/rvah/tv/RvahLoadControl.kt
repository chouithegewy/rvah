package com.rvah.tv

import androidx.media3.common.C
import androidx.media3.common.Timeline
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.LoadControl
import androidx.media3.exoplayer.analytics.PlayerId
import androidx.media3.exoplayer.source.TrackGroupArray
import androidx.media3.exoplayer.trackselection.ExoTrackSelection
import androidx.media3.exoplayer.upstream.DefaultAllocator

/**
 * Media3's load control with this device's [BufferPlan], whose byte budget
 * goes by the stream that plays: see [BufferPlan.bytesFor]. [playing] is the
 * address of that stream; it is asked on the playback thread, when a video
 * is prepared and each time its tracks are chosen.
 *
 * The byte budget counts for more than the buffered time, for every kind of
 * stream. Media3 keeps a second set of values for "local playback", which
 * is any `content://` address and so a companion stream, and its own
 * default there is the other way round: load until the time is reached or
 * the Java heap is all but full. Its builder copies the streaming values
 * over the local ones when only the general setters are called; this
 * constructor copies nothing, so each value is given twice.
 */
internal class RvahLoadControl(
    private val plan: BufferPlan,
    private val playing: () -> String?,
) : DefaultLoadControl(
    DefaultAllocator(/* trimOnReset= */ true, C.DEFAULT_BUFFER_SEGMENT_SIZE),
    // Each duration twice: for streaming, and the same for local playback.
    plan.minBufferMs,
    plan.minBufferMs,
    plan.maxBufferMs,
    plan.maxBufferMs,
    plan.startMs,
    plan.startMs,
    plan.restartMs,
    plan.restartMs,
    // No fixed byte budget: calculateTargetBufferBytes is asked for each video.
    C.LENGTH_UNSET,
    /* prioritizeTimeOverSizeThresholds= */ false,
    /* prioritizeTimeOverSizeThresholdsForLocalPlayback= */ false,
    DEFAULT_BACK_BUFFER_DURATION_MS,
    DEFAULT_RETAIN_BACK_BUFFER_FROM_KEYFRAME,
) {
    override fun calculateTargetBufferBytes(
        parameters: LoadControl.Parameters,
        trackSelectionArray: Array<out ExoTrackSelection?>,
    ): Int = plan.bytesFor(playing())

    /**
     * The budget holds from here on. Left alone, Media3 gives a player that
     * has chosen no tracks yet 12.5 MiB, and a file whose tracks show late
     * would stop loading there.
     */
    override fun onPrepared(playerId: PlayerId) {
        super.onPrepared(playerId)
        val nothingYet = LoadControl.Parameters(
            playerId, Timeline.EMPTY, LoadControl.EMPTY_MEDIA_PERIOD_ID,
            0, 0, 1f, false, false, C.TIME_UNSET, C.TIME_UNSET,
        )
        onTracksSelected(nothingYet, TrackGroupArray.EMPTY, emptyArray())
    }
}
