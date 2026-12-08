package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rvah_android.CompanionAnswer

/** A start is watched until its first picture, and judged at every look. */
class StartSupervisionTest {
    private fun status(state: String = "starting", stage: String? = "buffering", buffered: Double = 3.0, dead: String? = null) =
        CompanionAnswer.Json(
            """{"stream_id":"0123456789abcdef","state":"$state","stage":${if (stage == null) "null" else "\"$stage\""},""" +
                """"tor_progress":100,"peers_found":9,"buffered_s":$buffered,"needed_s":5.0,"file_name":"film.mkv",""" +
                """"file_bytes":700000000,"dead_reason":${if (dead == null) "null" else "\"$dead\""}}""",
        )

    private val unknown = CompanionAnswer.Json("""{"error":{"code":"unknown_stream","message":"no such stream"}}""")

    private fun verdict(
        answer: CompanionAnswer = status(),
        playing: Boolean = false,
        playerFailed: Boolean = false,
        elapsedMs: Long = 4_000,
    ) = startVerdict(answer, playing, playerFailed, elapsedMs)

    @Test fun aPictureEndsTheWaitWhateverElseIsTrue() {
        assertEquals(StartVerdict.Playing, verdict(playing = true))
        assertEquals(StartVerdict.Playing, verdict(playing = true, elapsedMs = 120_000))
        assertEquals(StartVerdict.Playing, verdict(unknown, playing = true))
        assertEquals(StartVerdict.Playing, verdict(CompanionAnswer.Missing, playing = true))
    }

    @Test fun untilThenItWaitsWithTheCompanionsLine() {
        assertEquals(StartVerdict.Waiting("Buffering 3 s of 5 s"), verdict())
        assertEquals(StartVerdict.Waiting("Buffering 12 s of 5 s"), verdict(status("ready", null, buffered = 12.0)))
        // One call that failed says nothing yet.
        assertEquals(StartVerdict.Waiting(null), verdict(CompanionAnswer.Failed("DeadObjectException")))
        assertEquals(StartVerdict.Waiting("Buffering 3 s of 5 s"), verdict(elapsedMs = 59_999))
    }

    @Test fun aStreamThatDiedOrIsGoneFailsTheRelease() {
        assertEquals(StartVerdict.Failed("No peers for this release"), verdict(status("dead", null, dead = "no_peers")))
        assertEquals(StartVerdict.Failed("The stream stopped"), verdict(status("dead", null, dead = "stalled")))
        assertEquals(StartVerdict.Failed("This release has no video file"), verdict(status("dead", null, dead = "no_video")))
        assertEquals(StartVerdict.Failed("The stream stopped"), verdict(unknown))
    }

    @Test fun aPlayerThatFailsBeforeItsFirstPictureFailsTheRelease() {
        assertEquals(StartVerdict.Failed("The stream could not be read"), verdict(playerFailed = true))
        // The stream's own end says more than the player's error about it.
        assertEquals(
            StartVerdict.Failed("No peers for this release"),
            verdict(status("dead", null, dead = "no_peers"), playerFailed = true),
        )
    }

    @Test fun pastTheLimitTheReleaseFailsUnlessTheCompanionIsToBlame() {
        assertEquals(StartVerdict.Failed("This release did not start within a minute"), verdict(elapsedMs = 60_000))
        assertEquals(
            StartVerdict.Down("The RVAH Tor app does not answer"),
            verdict(CompanionAnswer.Failed("DeadObjectException"), elapsedMs = 60_000),
        )
        assertEquals(
            StartVerdict.Down("Tor did not connect within a minute"),
            verdict(status(stage = "tor"), elapsedMs = 61_000),
        )
    }

    @Test fun aMissingCompanionEndsTheTries() {
        assertEquals(StartVerdict.Down("The RVAH Tor app is not installed"), verdict(CompanionAnswer.Missing))
        assertEquals(StartVerdict.Down("The RVAH Tor app is not installed"), verdict(CompanionAnswer.Missing, playerFailed = true))
    }

    @Test fun aStreamGivenUpIsPreparedAgainUnlessItJustWas() {
        // A long pause: the companion stopped the stream, and Play goes on from where it was.
        assertTrue(mayPrepareAgain(lastAgainAtMs = null, nowMs = 5_000))
        // Lost again within a minute of being prepared again: something else is wrong.
        assertFalse(mayPrepareAgain(lastAgainAtMs = 100_000, nowMs = 159_999))
        assertTrue(mayPrepareAgain(lastAgainAtMs = 100_000, nowMs = 160_000))
    }
}
