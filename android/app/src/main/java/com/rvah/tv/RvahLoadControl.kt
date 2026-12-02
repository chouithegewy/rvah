package com.rvah.tv

import androidx.media3.common.C
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.LoadControl
import androidx.media3.exoplayer.trackselection.ExoTrackSelection
import androidx.media3.exoplayer.upstream.DefaultAllocator

/**
 * Media3's load control with this device's [BufferPlan], whose byte budget
 * goes by the stream that plays: see [BufferPlan.bytesFor]. [playing] is the
 * address of that stream; it is asked on the playback thread, each time a
 * video's tracks are chosen.
 *
 * The byte budget always counts for more than the buffered time. Media3
 * turns that round for "local playback", which is any `content://` address
 * and so a companion stream: it then loads until the time is reached or the
 * Java heap is all but full, whatever the budget says. With two minutes
 * asked for, a 4K film from the companion took the whole heap.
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
}
