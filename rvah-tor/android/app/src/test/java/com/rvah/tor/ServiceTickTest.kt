package com.rvah.tor
import org.junit.Assert.*
import org.junit.Test
class ServiceTickTest {
    private val calls = mutableListOf<String>()
    private var streams = """{"streams":[]}"""
    private var tor = """{"ready":true}"""
    private var warm = false
    private var shutDown = false
    private var stopFails = false
    private val tick = ServiceTick(
        streamsJson = { streams },
        // Like the native core: once it is shut down, a status call fails.
        torStatusJson = { check(!shutDown) { "shut down" }; tor },
        warmHeld = { warm },
        holdLocks = { calls += if (it) "locks" else "no locks" },
        post = { calls += it },
        stop = { check(!stopFails) { "busy" }; shutDown = true; calls += "stop" },
    )

    @Test fun anIdleCompanionShowsTorsProgressAndHoldsNoLocks() {
        tor = """{"ready":false,"progress":40}"""
        tick.run(1_000)
        tor = """{"ready":true}"""
        tick.run(2_000)
        assertEquals(listOf("no locks", "Connecting 40%", "no locks", "Ready"), calls)
    }
    @Test fun aLiveStreamShowsStreamingAndHoldsTheLocks() {
        streams = """{"streams":[{"state":"dead"},{"state":"ready"}]}"""
        tick.run(1_000)
        assertEquals(listOf("locks", "Streaming"), calls)
    }
    @Test fun aStatusThatCannotBeReadShowsUnavailable() {
        tor = "not json"
        tick.run(1_000)
        assertEquals(listOf("no locks", "Unavailable"), calls)
    }
    @Test fun aWarmHoldRestartsTheIdleClock() {
        tick.run(1_000)
        warm = true
        tick.run(200_000)
        warm = false
        tick.run(300_000)
        tick.run(300_000 + ServiceTick.IDLE_STOP_MS - 1)
        assertFalse("stop" in calls)
        tick.run(300_000 + ServiceTick.IDLE_STOP_MS)
        assertTrue("stop" in calls)
    }
    @Test fun afterFiveIdleMinutesItStopsAndPostsNothingMore() {
        tick.run(1_000)
        tick.run(1_000 + ServiceTick.IDLE_STOP_MS - 1)
        calls.clear()
        tick.run(1_000 + ServiceTick.IDLE_STOP_MS)
        // A turn the executor runs before the service is destroyed.
        tick.run(2_000 + ServiceTick.IDLE_STOP_MS)
        assertEquals(listOf("no locks", "stop"), calls)
    }
    @Test fun aStopThatFailsIsTriedAgainOnTheNextTurn() {
        stopFails = true
        tick.run(1_000)
        tick.run(1_000 + ServiceTick.IDLE_STOP_MS)
        stopFails = false
        tick.run(2_000 + ServiceTick.IDLE_STOP_MS)
        assertEquals(listOf("no locks", "Ready", "no locks", "Unavailable", "no locks", "stop"), calls)
    }
    @Test fun onceClosedATurnDoesNothing() {
        tick.close()
        tick.run(1_000)
        assertEquals(emptyList<String>(), calls)
    }
}
