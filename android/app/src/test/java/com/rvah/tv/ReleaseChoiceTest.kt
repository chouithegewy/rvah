package com.rvah.tv

import java.lang.reflect.Proxy
import java.util.concurrent.CancellationException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import uniffi.rvah_android.AndroidCoreException
import uniffi.rvah_android.AndroidCoreInterface
import uniffi.rvah_android.NativePreparedPlayback
import uniffi.rvah_android.NativeProtocol
import uniffi.rvah_android.ReleaseRecord
import uniffi.rvah_android.SourceQuery

class ReleaseChoiceTest {
    private fun release(n: Int) = ReleaseRecord("Film.$n", n.toString().padStart(40, '0'), null, null, null, emptyList())

    private val found = (1..8).map(::release)

    private fun state(refused: Map<String, String> = emptyMap()) =
        SourcesState(SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null)))
            .apply { show(found, refused) }

    private fun pick(state: SourcesState, n: Int) = ReleasePick("rd", release(n), state.target)

    private val playback = NativePreparedPlayback(
        1u, "https://cdn.example/film.mp4", NativeProtocol.PROGRESSIVE, emptyList(), 0u, emptyList(), "Film", null, emptyList(), null,
    )

    private val stream = "0123456789abcdef"

    /** What the core hands out for a release that the companion app streams. */
    private fun companionPlayback(session: ULong) = NativePreparedPlayback(
        session, "content://com.rvah.tor.stream/stream/$stream", NativeProtocol.COMPANION, emptyList(), 0u, emptyList(), "Film", null,
        emptyList(), stream,
    )

    /** Sessions the tries ended at the core. */
    private val stopped = mutableListOf<ULong>()

    /** Whether the add-on the releases play through declared the companion permission. */
    private var declares = false

    /** The running time each release was asked for with. */
    private val runtimes = mutableListOf<UInt?>()

    /** A core whose prepareRelease answers per release; anything else fails the test. */
    private fun core(answer: (ReleaseRecord) -> NativePreparedPlayback): Pair<AndroidCoreInterface, MutableList<String>> {
        val asked = mutableListOf<String>()
        val nothingElse = Proxy.newProxyInstance(javaClass.classLoader, arrayOf(AndroidCoreInterface::class.java)) { _, method, _ ->
            error("unexpected call ${method.name}")
        } as AndroidCoreInterface
        val core = object : AndroidCoreInterface by nothingElse {
            override fun addonDeclaresCompanion(addonId: String) = declares

            override fun prepareRelease(
                debridId: String,
                release: ReleaseRecord,
                season: UInt?,
                episode: UInt?,
                runtimeSecs: UInt?,
                titleAddonId: String,
                titleItemId: String,
                title: String?,
            ): NativePreparedPlayback {
                asked += release.name
                runtimes += runtimeSecs
                return answer(release)
            }

            override fun stopPlayback(sessionId: ULong): Boolean {
                stopped += sessionId
                return true
            }
        }
        return core to asked
    }

    private fun unavailable(why: String) = AndroidCoreException.Unavailable(why, false)

    @Test fun refusedReleasesAreListedLastInTheirOrder() {
        val state = state(mapOf(release(2).infoHash to "blocked", release(5).infoHash to "blocked"))
        assertEquals(listOf(1, 3, 4, 6, 7, 8, 2, 5).map { "Film.$it" }, state.releases!!.map { it.name })
    }

    @Test fun aChoiceTriesTheReleasesAfterItThenTheOnesAboveThatHaveNotFailed() {
        val state = state(mapOf(release(4).infoHash to "blocked"))
        state.tried[release(3).infoHash] = "not cached"
        assertEquals(
            listOf(5, 6, 7, 8, 1, 2).map { "Film.$it" },
            state.candidates(release(5)).map { it.name },
        )
        // A release chosen on purpose is tried, refused before or not.
        assertEquals("Film.4", state.candidates(release(4)).first().name)
    }

    @Test fun aChoiceTriesTheOneChosenAndAtMostFortyMore() {
        val state = SourcesState(SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null)))
            .apply { show((1..60).map(::release), emptyMap()) }
        val tries = state.candidates(release(30))
        assertEquals(41, tries.size)
        assertEquals((30..60).map { "Film.$it" } + (1..10).map { "Film.$it" }, tries.map { it.name })
    }

    /** A clock that only moves when the tries wait, or a release takes time. */
    private class FakePacing : Pacing {
        var now = 0L
        val waits = mutableListOf<Long>()
        override fun now() = now
        override fun pause(millis: Long) {
            waits += millis
            now += millis
        }
    }

    private fun prepare(
        core: AndroidCoreInterface,
        state: SourcesState,
        n: Int,
        pacing: Pacing = FakePacing(),
        wanted: () -> Boolean = { true },
        progress: (String) -> Unit = {},
    ) = prepareFirstPlayable(core, pick(state, n), state, "Film", progress, wanted, pacing)

    @Test fun theFirstReleaseThatPlaysWinsAndEachFailureIsMarked() {
        val state = state()
        val (core, asked) = core { release ->
            if (release.name == "Film.3") playback else throw unavailable("${release.name} not cached")
        }
        val progress = mutableListOf<String>()
        val prepared = prepare(core, state, 1, progress = { progress += it })

        assertSame(playback, prepared)
        assertEquals(listOf("Film.1", "Film.2", "Film.3"), asked)
        assertEquals(mapOf(release(1).infoHash to "Film.1 not cached", release(2).infoHash to "Film.2 not cached"), state.tried.toMap())
        assertEquals("Film.3", state.playing?.name)
        assertEquals(2, state.focusIndex)
        assertEquals(2, progress.size)
        assertTrue(progress.last(), progress.last().contains("3 of 8"))
    }

    @Test fun theTitlesRunningTimeGoesWithEveryReleaseAskedFor() {
        val timed = SourcesState(
            SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null), runtimeSecs = 5_400u),
        ).apply { show(found, emptyMap()) }
        val (core, _) = core { release -> if (release.name == "Film.2") playback else throw unavailable("not cached") }
        prepareFirstPlayable(core, pick(timed, 1), timed, "Film", {}, { true }, FakePacing())
        assertEquals(listOf<UInt?>(5_400u, 5_400u), runtimes)
        // A title whose details gave none is asked for without one.
        runtimes.clear()
        prepare(core, state(), 2)
        assertEquals(listOf<UInt?>(null), runtimes)
    }

    @Test fun theTriesGoOnBehindAReleaseThatFailedWhileStarting() {
        val state = state()
        val (core, asked) = core { release -> if (release.name == "Film.1") throw unavailable("not cached") else playback }
        // Film.2 was prepared and played, and then did not start: it is marked, and the next is tried.
        assertSame(playback, prepare(core, state, 1))
        asked.clear()
        val again = prepareFirstPlayable(
            core, pick(state, 1), state, "Film", {}, { true }, FakePacing(),
            failedAtStart = StartFailure(release(2), "The stream stopped"),
        )
        assertSame(playback, again)
        // Neither the one chosen, which had failed, nor the one that did not start is asked for again.
        assertEquals(listOf("Film.3"), asked)
        assertEquals("The stream stopped", state.tried[release(2).infoHash])
        assertEquals("Film.3", state.playing?.name)
    }

    @Test fun whenNothingIsLeftBehindAReleaseThatFailedWhileStartingItsReasonIsThrown() {
        // Played without a list behind it: there is no next release.
        val (core, asked) = core { playback }
        val only = ReleasePick("rd", release(1), state().target)
        try {
            prepareFirstPlayable(
                core, only, null, "Film", {}, { true }, FakePacing(),
                failedAtStart = StartFailure(release(1), "No peers for this release"),
            )
            fail("expected the reason")
        } catch (e: AndroidCoreException.Unavailable) {
            assertEquals("No peers for this release", e.reason)
        }
        assertTrue(asked.isEmpty())
    }

    @Test fun everyTrySaysWhenItBegins() {
        val state = state()
        val pacing = FakePacing()
        val began = mutableListOf<Long>()
        var busy = 1
        val (core, _) = core { release ->
            when {
                release.name == "Film.1" -> throw unavailable("not cached")
                busy-- > 0 -> throw AndroidCoreException.Busy("busy")
                else -> playback
            }
        }
        prepareFirstPlayable(core, pick(state, 1), state, "Film", {}, { true }, pacing, tryBegan = { began += pacing.now })
        // Film.1, Film.2 a second later, and Film.2 again after the busy wait: the last is the one that plays.
        assertEquals(listOf(0L, TRY_SPACING_MS, TRY_SPACING_MS + BUSY_WAITS_MS[0]), began)
    }

    private fun forPlayer(
        core: AndroidCoreInterface,
        state: SourcesState?,
        request: StartRequest,
        chosen: ReleasePick? = state?.let { pick(it, 1) },
    ) = prepareForPlayer(
        core, "tmdb", "movie:1", "Film", chosen, state, request, {}, { true },
        CompanionChannel { _, _ -> uniffi.rvah_android.CompanionAnswer.Missing }, { null }, {}, FakePacing(),
    )

    @Test fun aStreamGivenUpIsPreparedAgainFromTheReleaseThatWasPlaying() {
        val state = state()
        var chosenFails = true
        val (core, asked) = core { release ->
            if (release.name == "Film.1" && chosenFails) throw unavailable("not cached") else playback
        }
        // Film.1 was chosen and could not play; Film.2 played.
        assertSame(playback, forPlayer(core, state, StartRequest()))
        assertEquals("Film.2", state.playing?.name)
        // Its stream is lost. Film.1 would answer by now, but Film.2 is what was on screen.
        chosenFails = false
        asked.clear()
        forPlayer(core, state, StartRequest(again = true))
        assertEquals(listOf("Film.2"), asked)
        assertEquals("Film.2", state.playing?.name)
    }

    @Test fun whatDidNotStartIsMarkedByTheReleaseThatWasPlayingNotTheOneChosen() {
        val state = state()
        val (core, asked) = core { release -> if (release.name == "Film.1") throw unavailable("not cached") else playback }
        forPlayer(core, state, StartRequest())
        asked.clear()
        forPlayer(core, state, StartRequest(failedAtStart = "The stream stopped"))
        assertEquals("The stream stopped", state.tried[release(2).infoHash])
        assertEquals("not cached", state.tried[release(1).infoHash])
        assertEquals(listOf("Film.3"), asked)
    }

    @Test fun aTitleThatDidNotStartHasNoNextRelease() {
        val (core, asked) = core { playback }
        try {
            forPlayer(core, null, StartRequest(failedAtStart = "No peers for this release"), chosen = null)
            fail("expected the reason")
        } catch (e: CompanionFailed) {
            assertEquals("No peers for this release", e.reason)
        }
        assertTrue(asked.isEmpty())
    }

    @Test fun whatIsNotAReleasesFaultIsSaidAboveTheListAndMarksNone() {
        val state = state()
        prepareFailed(state, release(3), "The RVAH Tor app is not installed", ofRelease = false)
        assertTrue(state.tried.isEmpty())
        assertEquals("The RVAH Tor app is not installed", state.notice)
        // A release's own failure marks it, and is not said twice.
        prepareFailed(state, release(3), "network down", ofRelease = true)
        assertEquals(mapOf(release(3).infoHash to "network down"), state.tried.toMap())
        // One that the tries had marked already keeps its own reason.
        state.failed(release(4), "not cached")
        prepareFailed(state, release(4), "Film.8 not cached", ofRelease = true)
        assertEquals("not cached", state.tried[release(4).infoHash])
        // No list behind the player: nothing to mark, nothing to say.
        prepareFailed(null, release(1), "anything", ofRelease = false)
    }

    @Test fun whenNoneOfTheTriesPlaysTheLastFailureIsThrown() {
        val state = state()
        val (core, asked) = core { release -> throw unavailable("${release.name} not cached") }
        try {
            prepare(core, state, 4)
            fail("expected Unavailable")
        } catch (e: AndroidCoreException.Unavailable) {
            assertEquals("Film.3 not cached", e.reason)
        }
        assertEquals(listOf(4, 5, 6, 7, 8, 1, 2, 3).map { "Film.$it" }, asked)
        assertEquals(8, state.tried.size)
        assertEquals(2, state.focusIndex)
    }

    @Test fun triesStartAtLeastASecondApart() {
        val state = state()
        val pacing = FakePacing()
        // Refused at once, then one that takes 1.5 s to say it is not cached.
        val (core, _) = core { release ->
            when (release.name) {
                "Film.1" -> throw unavailable("refused")
                "Film.2" -> { pacing.now += 1_500; throw unavailable("not cached") }
                else -> playback
            }
        }
        prepare(core, state, 1, pacing)
        assertEquals(listOf(TRY_SPACING_MS), pacing.waits)
    }

    @Test fun aBusyServiceIsWaitedOutAndTheSameReleaseTriedAgain() {
        val state = state()
        val pacing = FakePacing()
        var busy = 2
        val (core, asked) = core { release ->
            when {
                release.name == "Film.1" -> throw unavailable("refused")
                busy-- > 0 -> throw AndroidCoreException.Busy("Real-Debrid is busy")
                else -> playback
            }
        }
        val progress = mutableListOf<String>()
        assertSame(playback, prepare(core, state, 1, pacing, progress = { progress += it }))

        assertEquals(listOf("Film.1", "Film.2", "Film.2", "Film.2"), asked)
        assertEquals(listOf(TRY_SPACING_MS) + BUSY_WAITS_MS.take(2), pacing.waits)
        // Busy is not a verdict on the release.
        assertEquals(setOf(release(1).infoHash), state.tried.keys)
        assertTrue(progress.toString(), progress.any { "busy" in it })
    }

    @Test fun aServiceStillBusyAfterEveryWaitEndsTheTries() {
        val state = state()
        val pacing = FakePacing()
        val (core, asked) = core { throw AndroidCoreException.Busy("Real-Debrid is busy") }
        try {
            prepare(core, state, 1, pacing)
            fail("expected Busy")
        } catch (_: AndroidCoreException.Busy) {
        }
        assertEquals(List(BUSY_WAITS_MS.size + 1) { "Film.1" }, asked)
        assertEquals(BUSY_WAITS_MS, pacing.waits)
        assertTrue(state.tried.isEmpty())
    }

    @Test fun leavingThePlayerStopsTheTries() {
        val state = state()
        var wanted = true
        val (core, asked) = core { release ->
            wanted = false
            throw unavailable("${release.name} not cached")
        }
        try {
            prepare(core, state, 1, wanted = { wanted })
            fail("expected the tries to stop")
        } catch (_: CancellationException) {
        }
        assertEquals(listOf("Film.1"), asked)
    }

    @Test fun otherFailuresStopAtOnce() {
        val state = state()
        val (core, asked) = core { throw AndroidCoreException.Playback("network down") }
        try {
            prepare(core, state, 1)
            fail("expected Playback")
        } catch (_: AndroidCoreException.Playback) {
        }
        assertEquals(listOf("Film.1"), asked)
        assertTrue(state.tried.isEmpty())
    }

    /** A companion whose every stream has the same status. */
    private class OneStatus(private val status: String) : CompanionChannel {
        val calls = mutableListOf<Pair<String, String>>()
        override fun call(method: String, arg: String): uniffi.rvah_android.CompanionAnswer {
            calls += method to arg
            return uniffi.rvah_android.CompanionAnswer.Json(if (method == "status") status else "{}")
        }
    }

    @Test fun aCompanionReleaseIsWaitedForUntilItsFileIsKnown() {
        declares = true
        val state = state()
        val (core, asked) = core { companionPlayback(4u) }
        val companion = OneStatus(
            """{"stream_id":"0123456789abcdef","state":"starting","stage":"buffering","tor_progress":100,"peers_found":9,""" +
                """"buffered_s":1.5,"needed_s":10.0,"file_name":"film.mkv","file_bytes":700000000,"dead_reason":null}""",
        )
        val progress = mutableListOf<String>()
        val prepared = prepareFirstPlayable(core, pick(state, 1), state, "Film", { progress += it }, { true }, FakePacing(), companion)
        assertEquals(stream, prepared.companionStream)
        assertEquals(listOf("Film.1"), asked)
        assertEquals(listOf("Buffering 1 s of 10 s"), progress)
        assertTrue(stopped.isEmpty())
        assertEquals("Film.1", state.playing?.name)
    }

    @Test fun aCompanionReleaseThatDiesGivesWayToTheNext() {
        declares = true
        val state = state()
        val (core, asked) = core { release -> if (release.name == "Film.1") companionPlayback(4u) else playback }
        val companion = OneStatus(
            """{"stream_id":"0123456789abcdef","state":"dead","stage":null,"tor_progress":100,"peers_found":0,""" +
                """"buffered_s":0.0,"needed_s":10.0,"file_name":null,"file_bytes":null,"dead_reason":"no_peers"}""",
        )
        val prepared = prepareFirstPlayable(core, pick(state, 1), state, "Film", {}, { true }, FakePacing(), companion)
        assertSame(playback, prepared)
        assertEquals(listOf("Film.1", "Film.2"), asked)
        // The stream was stopped at the companion, and its session at the core.
        assertEquals(listOf("status" to stream, "stop" to stream), companion.calls.filter { it.first != "list" })
        assertEquals(listOf<ULong>(4u), stopped)
        // It is marked as tried, with the reason, and nothing is remembered as refused.
        assertEquals(mapOf(release(1).infoHash to "No peers for this release"), state.tried.toMap())
        assertTrue(state.refused.isEmpty())
        assertEquals("Film.2", state.playing?.name)
    }

    @Test fun aCompanionThatIsGoneWhenItsStreamIsLookedAtStopsTheTries() {
        declares = true
        val state = state()
        val (core, asked) = core { release -> if (release.name == "Film.1") companionPlayback(4u) else playback }
        // The default channel: no companion app to ask. No other release would do better.
        try {
            prepare(core, state, 1)
            fail("expected the tries to stop")
        } catch (e: CompanionDown) {
            assertEquals("The RVAH Tor app is not installed", e.reason)
        }
        assertEquals(listOf("Film.1"), asked)
        assertTrue(state.tried.isEmpty())
        assertEquals(listOf<ULong>(4u), stopped)
    }
}
