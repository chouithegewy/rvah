package com.rvah.tv

/**
 * How much of a stream ExoPlayer reads ahead, in memory. Nothing is cached
 * to disk: Real-Debrid files are large, usually watched once, and quick to
 * fetch again, while TV flash is small and wears out.
 *
 * The byte budget is what matters for high-bitrate files: ExoPlayer stops
 * loading at whichever comes first, [maxBufferMs] or [targetBytes]. The
 * buffer lives on the Java heap, so the budget is a share of the heap
 * (raised by `largeHeap` in the manifest) and of physical RAM.
 *
 * There is no back buffer: ExoPlayer counts it against the same byte budget,
 * so for a 4K remux ten seconds behind the playhead would take about half of
 * the read-ahead. Rewinding re-fetches instead, which costs about a second.
 *
 * A stream of the companion app's is the exception. The companion keeps a
 * read-ahead itself, on disk (up to 256 MiB of it), and it runs on the same
 * device: its memory and the video decoder's come on top of this app's.
 * Such a stream gets [companionBytes], a quarter of the budget. On a 2 GB
 * TV a 4K film read through the companion, with the full budget in this
 * app's heap, ran the device out of memory, and reading from the companion
 * slowed to a crawl.
 */
data class BufferPlan(
    val targetBytes: Int,
    /** The byte budget for a stream read from the companion app. */
    val companionBytes: Int,
    val minBufferMs: Int,
    val maxBufferMs: Int,
    /** Buffered media needed to start playing. */
    val startMs: Int,
    /** Buffered media needed to resume after a stall. */
    val restartMs: Int,
)

private const val MIB = 1024L * 1024

fun bufferPlan(maxHeapBytes: Long, totalRamBytes: Long, lowRamDevice: Boolean): BufferPlan {
    val budget = if (lowRamDevice) {
        minOf(maxHeapBytes / 4, totalRamBytes / 16).coerceIn(16 * MIB, 64 * MIB)
    } else {
        minOf(maxHeapBytes / 2, totalRamBytes / 8).coerceIn(16 * MIB, 256 * MIB)
    }
    return BufferPlan(
        targetBytes = budget.toInt(),
        companionBytes = (budget / 4).coerceAtLeast(16 * MIB).toInt(),
        // Equal min and max: top up continuously rather than in bursts.
        minBufferMs = 120_000,
        maxBufferMs = 120_000,
        startMs = 1_000,
        // Longer than ExoPlayer's 2 s, so a connection just below the file's
        // bitrate stalls less often, for a little longer each time.
        restartMs = 5_000,
    )
}

/** The byte budget for the stream at [url]; null when nothing plays. */
fun BufferPlan.bytesFor(url: String?): Int =
    if (url != null && isCompanionStream(url)) companionBytes else targetBytes

/** Debug builds show this on the player screen: the buffer, and the video's stalls once there was one (see [StallWatch]). */
fun bufferLine(bufferedAheadMs: Long, budgetBytes: Int, stalls: Int = 0, stalledMs: Long = 0): String {
    val buffer = "Buffered ${bufferedAheadMs / 1000} s ahead · budget ${formatBytes(budgetBytes.toLong())}"
    if (stalls == 0) return buffer
    val seconds = String.format(java.util.Locale.ROOT, "%.1f", stalledMs / 1000.0)
    return "$buffer · $stalls ${if (stalls == 1) "stall" else "stalls"}, $seconds s"
}
