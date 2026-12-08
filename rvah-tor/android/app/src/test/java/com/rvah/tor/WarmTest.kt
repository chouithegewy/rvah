package com.rvah.tor
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test
class WarmTest {
    @Before fun reset() { Warm.release() }
    @Test fun nothingIsHeldUntilAHostAsks() {
        assertFalse(Warm.held(0))
        assertFalse(Warm.held(1_000_000))
    }
    @Test fun aRequestHoldsTorForTenMinutes() {
        Warm.hold(1_000)
        assertTrue(Warm.held(1_000))
        assertTrue(Warm.held(1_000 + Warm.HOLD_MS - 1))
        assertFalse(Warm.held(1_000 + Warm.HOLD_MS))
    }
    @Test fun aLaterRequestExtendsTheHoldAndAnEarlierOneNeverShortensIt() {
        Warm.hold(1_000)
        Warm.hold(300_000)
        assertTrue(Warm.held(300_000 + Warm.HOLD_MS - 1))
        assertFalse(Warm.held(300_000 + Warm.HOLD_MS))
        // A call that carries an older clock reading changes nothing.
        Warm.hold(2_000)
        assertTrue(Warm.held(300_000 + Warm.HOLD_MS - 1))
    }
    @Test fun aReleaseEndsIt() {
        Warm.hold(1_000)
        Warm.release()
        assertFalse(Warm.held(2_000))
    }
}
