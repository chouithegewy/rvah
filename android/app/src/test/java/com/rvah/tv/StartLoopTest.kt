package com.rvah.tv

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rvah_android.AndroidCoreException
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePreparedPlayback
import uniffi.rvah_android.NativeProtocol

/**
 * The player screen's start, from Play to the first picture and on to a
 * stream that is lost: every release its own minute, the next one tried when
 * one does not start, and the film going on when its stream was given up.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class StartLoopTest {
    private val stream = "0123456789abcdef"

    private fun companionPlayback(session: ULong) = NativePreparedPlayback(
        session, "content://com.rvah.tor.stream/stream/$stream", NativeProtocol.COMPANION, emptyList(), 0u, emptyList(), "Film", null,
        emptyList(), stream,
    )

    private fun plainPlayback(protocol: NativeProtocol = NativeProtocol.PROGRESSIVE) = NativePreparedPlayback(
        9u, "https://cdn.example/film.mp4", protocol, emptyList(), 0u, emptyList(), "Film", null, emptyList(), null,
    )

    private fun status(state: String = "starting", stage: String? = "buffering", dead: String? = null) = CompanionAnswer.Json(
        """{"stream_id":"$stream","state":"$state","stage":${if (stage == null) "null" else "\"$stage\""},"tor_progress":100,""" +
            """"peers_found":9,"buffered_s":3.0,"needed_s":5.0,"file_name":"film.mkv","file_bytes":700000000,""" +
            """"dead_reason":${if (dead == null) "null" else "\"$dead\""}}""",
    )

    private val gone = CompanionAnswer.Json("""{"error":{"code":"unknown_stream","message":"no such stream"}}""")

    /** A player and its screen, scripted; everything the loop does to them is in [log]. */
    private inner class Host(private val scope: TestScope) : StartHost {
        val log = mutableListOf<String>()
        val prepares = ArrayDeque<suspend (tryBegan: () -> Unit) -> NativePreparedPlayback>()
        var answer: CompanionAnswer = status()
        override var hasPicture = false
        override var failed = false
        override var positionMs = 0L
        private val changes = Channel<Unit>(Channel.UNLIMITED)

        /** The player gave up, or plays again after a pause. */
        fun change() = changes.trySend(Unit)

        override fun nowMs() = scope.testScheduler.currentTime
        override suspend fun prepare(request: StartRequest, tryBegan: () -> Unit): NativePreparedPlayback {
            log += "prepare" + (request.failedAtStart?.let { " after \"$it\"" } ?: "") + (if (request.again) " again" else "")
            return prepares.removeFirst()(tryBegan)
        }
        override fun play(prepared: NativePreparedPlayback, resumeAtMs: Long?) {
            log += "play ${prepared.sessionId}" + (resumeAtMs?.let { " from $it" } ?: "")
            hasPicture = false
            failed = false
        }
        override fun stop() {
            log += "stop"
        }
        override suspend fun status(stream: String) = answer
        override suspend fun failureOrResume() = changes.receive()
        override fun preparing(line: String?) {
            log += "says \"$line\""
        }
        override fun handedOver() = Unit
        override fun waiting(line: String?) = Unit
        override fun web(prepared: NativePreparedPlayback) {
            log += "web"
        }
        override fun ended(message: String, ofRelease: Boolean) {
            log += "ended \"$message\"" + (if (ofRelease) "" else ", no release's fault")
        }
        override fun said(what: String) = Unit
    }

    /** A try that begins now and has its stream's file known after [ms]. */
    private fun after(ms: Long, session: ULong): suspend (() -> Unit) -> NativePreparedPlayback = { tryBegan ->
        tryBegan()
        delay(ms)
        companionPlayback(session)
    }

    /** The same, for a stream prepared again: the companion knows it once more. */
    private fun again(host: Host, ms: Long, session: ULong): suspend (() -> Unit) -> NativePreparedPlayback = { tryBegan ->
        tryBegan()
        delay(ms)
        host.answer = status()
        companionPlayback(session)
    }

    @Test fun aReleaseReachedAfterADeadOneHasItsOwnMinute() = runTest {
        val host = Host(this)
        // The release chosen has no peers and takes its whole minute; the next has its file in four seconds.
        host.prepares += { tryBegan ->
            tryBegan()
            delay(60_000)
            tryBegan()
            delay(4_000)
            companionPlayback(5u)
        }
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        // It buffers for five seconds, and then the picture is there.
        advanceTimeBy(64_000 + 5_000)
        assertEquals(listOf("prepare", "play 5"), host.log)
        host.hasPicture = true
        advanceTimeBy(1_000)
        assertEquals(listOf("prepare", "play 5"), host.log)
        job.cancel()
    }

    @Test fun aReleaseThatShowsNoPictureWithinItsMinuteGivesWayToTheNext() = runTest {
        val host = Host(this)
        host.prepares += after(4_000, 5u)
        host.prepares += after(3_000, 6u)
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        // Just short of a minute after its try began, it still waits.
        advanceTimeBy(59_500)
        assertEquals(listOf("prepare", "play 5"), host.log)
        advanceTimeBy(1_000)
        assertEquals(
            listOf(
                "prepare", "play 5", "stop", "says \"That release did not start; trying another…\"",
                "prepare after \"This release did not start within a minute\"",
            ),
            host.log,
        )
        // The next one's minute is its own.
        advanceTimeBy(3_000 + 30_000)
        assertEquals("play 6", host.log.last())
        job.cancel()
    }

    @Test fun twoReleasesThatDieWhileStartingAreEachMarkedAndTheThirdPlays() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        host.prepares += after(1_000, 6u)
        host.prepares += after(1_000, 7u)
        host.answer = status("dead", null, dead = "no_peers")
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        advanceTimeBy(1_100)
        advanceTimeBy(1_100)
        host.answer = status()
        advanceTimeBy(1_100)
        host.hasPicture = true
        advanceTimeBy(500)
        assertEquals(
            listOf(
                "prepare", "play 5", "stop", "says \"That release did not start; trying another…\"",
                "prepare after \"No peers for this release\"", "play 6", "stop",
                "says \"That release did not start; trying another…\"",
                "prepare after \"No peers for this release\"", "play 7",
            ),
            host.log,
        )
        job.cancel()
    }

    @Test fun whenNothingIsLeftTheLastReasonEndsTheStart() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        host.prepares += { throw AndroidCoreException.Unavailable("No peers for this release", false) }
        host.answer = status("dead", null, dead = "no_peers")
        superviseStart(host, requestedAtMs = 0)
        assertEquals("ended \"No peers for this release\"", host.log.last())
    }

    @Test fun theCompanionsOwnTroubleEndsTheStartAndIsNoReleasesFault() = runTest {
        // While preparing.
        val missing = Host(this)
        missing.prepares += { throw CompanionDown("The RVAH Tor app is not installed") }
        superviseStart(missing, requestedAtMs = 0)
        assertEquals(listOf("prepare", "ended \"The RVAH Tor app is not installed\", no release's fault"), missing.log)

        // While the player waits for its first picture.
        val gone = Host(this)
        gone.prepares += after(1_000, 5u)
        gone.answer = CompanionAnswer.Missing
        superviseStart(gone, requestedAtMs = currentTime)
        assertEquals(
            listOf("prepare", "play 5", "stop", "ended \"The RVAH Tor app is not installed\", no release's fault"),
            gone.log,
        )
    }

    @Test fun aStartThePersonPausedIsNotFailed() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        advanceTimeBy(5_000)
        // Ready, the picture up, and paused with the remote: it started.
        host.hasPicture = true
        advanceTimeBy(120_000)
        assertEquals(listOf("prepare", "play 5"), host.log)
        job.cancel()
    }

    @Test fun whatTheCompanionDoesNotStreamIsPlayedAndLeftToThePlayer() = runTest {
        val plain = Host(this)
        plain.prepares += { plainPlayback() }
        superviseStart(plain, requestedAtMs = 0)
        assertEquals(listOf("prepare", "play 9"), plain.log)

        val page = Host(this)
        page.prepares += { plainPlayback(NativeProtocol.WEB) }
        superviseStart(page, requestedAtMs = 0)
        assertEquals(listOf("prepare", "web"), page.log)
    }

    private suspend fun TestScope.playing(host: Host) {
        advanceTimeBy(2_000)
        host.hasPicture = true
        advanceTimeBy(500)
    }

    @Test fun aStreamGivenUpDuringTheFilmIsPreparedAgainAndTheFilmGoesOnFromWhereItWas() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        host.prepares += again(host, 3_000, 6u)
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        playing(host)
        // Twelve minutes paused: the companion stopped the stream nobody read. Then the player runs dry.
        advanceTimeBy(720_000)
        host.answer = gone
        host.positionMs = 134_580
        host.failed = true
        host.change()
        advanceTimeBy(3_500)
        assertEquals(
            listOf(
                "prepare", "play 5", "stop", "says \"The stream was stopped; starting it again…\"",
                "prepare again", "play 6 from 134580",
            ),
            host.log,
        )
        job.cancel()
    }

    @Test fun pressingPlayAfterALongPauseFindsTheStreamGoneAtOnce() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        host.prepares += again(host, 3_000, 6u)
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        playing(host)
        advanceTimeBy(720_000)
        host.answer = gone
        host.positionMs = 14_230
        // Play again: the player has two minutes buffered and has not failed. The wait comes now, not mid-scene.
        host.change()
        advanceTimeBy(100)
        assertEquals("prepare again", host.log.last())
        advanceTimeBy(3_500)
        assertEquals("play 6 from 14230", host.log.last())
        job.cancel()
    }

    @Test fun aPauseThatLeavesTheStreamAliveChangesNothing() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        playing(host)
        advanceTimeBy(60_000)
        host.change()
        host.change()
        advanceTimeBy(1_000)
        assertEquals(listOf("prepare", "play 5"), host.log)
        job.cancel()
    }

    @Test fun aPlayerThatFailsWithTheStreamAliveShowsItsOwnFailure() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        playing(host)
        host.failed = true
        host.change()
        advanceTimeBy(1_000)
        // Nothing is stopped or prepared, and the watch is over.
        assertEquals(listOf("prepare", "play 5"), host.log)
        assertTrue(job.isCompleted)
    }

    @Test fun aStreamLostAgainWithinAMinuteEndsWithWhatHappened() = runTest {
        val host = Host(this)
        host.prepares += after(1_000, 5u)
        host.prepares += again(host, 1_000, 6u)
        val job = launch { superviseStart(host, requestedAtMs = 0) }
        playing(host)
        host.answer = gone
        host.failed = true
        host.change()
        advanceTimeBy(1_500)
        assertEquals("play 6", host.log.last().substringBefore(" from"))
        // Started again, and gone again twenty seconds later.
        advanceTimeBy(500)
        host.hasPicture = true
        advanceTimeBy(20_000)
        host.answer = gone
        host.failed = true
        host.change()
        advanceTimeBy(1_000)
        assertEquals(
            listOf("stop", "ended \"The stream stopped again, right after it was started again\", no release's fault"),
            host.log.takeLast(2),
        )
        assertTrue(job.isCompleted)
    }

    @Test fun leavingEndsTheWatchWhereverItIs() = runTest {
        // While preparing, while waiting for the picture, and while playing.
        for (leaveAfterMs in listOf(500L, 1_500L, 10_000L)) {
            val host = Host(this)
            host.prepares += after(1_000, 5u)
            val job = launch { superviseStart(host, requestedAtMs = currentTime) }
            advanceTimeBy(leaveAfterMs)
            if (leaveAfterMs > 2_000) host.hasPicture = true
            runCurrent()
            val before = host.log.toList()
            job.cancel()
            advanceTimeBy(120_000)
            // Nothing more is asked of the player: stopping it is the screen's own exit.
            assertEquals(before, host.log)
            assertFalse(job.isActive)
        }
    }
}
