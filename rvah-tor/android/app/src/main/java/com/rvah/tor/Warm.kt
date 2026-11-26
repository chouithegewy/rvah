package com.rvah.tor

/**
 * A host's request to keep Tor running although no stream is active. Starting Tor takes
 * seconds that a start has not got, so a host that is in front of the person asks for it
 * ahead of time and repeats the request; each one lasts ten minutes. The clock is passed
 * in: the same monotonic clock by every caller.
 */
object Warm {
    const val HOLD_MS = 600_000L
    private var until = 0L
    @Synchronized fun hold(nowMs: Long) { until = maxOf(until, nowMs + HOLD_MS) }
    @Synchronized fun held(nowMs: Long): Boolean = nowMs < until
    @Synchronized fun release() { until = 0L }
}
