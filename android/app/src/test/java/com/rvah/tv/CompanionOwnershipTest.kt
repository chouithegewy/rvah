package com.rvah.tv

import java.lang.reflect.Proxy
import java.util.concurrent.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import uniffi.rvah_android.AndroidCoreException
import uniffi.rvah_android.AndroidCoreInterface
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePreparedPlayback
import uniffi.rvah_android.NativeProtocol
import uniffi.rvah_android.ReleaseRecord
import uniffi.rvah_android.SourceQuery

/**
 * RVAH is the companion's only host: every stream running there is one it
 * plays or is about to, and what the companion cannot do for its own
 * reasons is not held against a release.
 */
class CompanionOwnershipTest {
    private fun release(n: Int) = ReleaseRecord("Film.$n", n.toString().padStart(40, '0'), null, null, null, emptyList())

    private fun state() =
        SourcesState(SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null)))
            .apply { show((1..4).map(::release), emptyMap()) }

    private val stream = "0123456789abcdef"
    private val stray = "fedcba9876543210"

    /** Everything asked of the core and of the companion, in the order it was asked. */
    private val log = mutableListOf<String>()
    private fun note(line: String) = synchronized(log) { log += line }

    private var session = 3uL

    private fun companionPlayback() = NativePreparedPlayback(
        ++session, "content://com.rvah.tor.stream/stream/$stream", NativeProtocol.COMPANION, emptyList(), 0u, emptyList(), "Film", null,
        emptyList(), stream,
    )

    private fun webPlayback() = NativePreparedPlayback(
        ++session, "https://cdn.example/film.mp4", NativeProtocol.PROGRESSIVE, emptyList(), 0u, emptyList(), "Film", null, emptyList(), null,
    )

    /** A core with one add-on, `rd`, that may use the companion or may not; `title` answers a plain resolve. */
    private fun core(
        declared: Boolean = true,
        title: () -> NativePreparedPlayback = { companionPlayback() },
        answer: (ReleaseRecord) -> NativePreparedPlayback = { companionPlayback() },
    ): AndroidCoreInterface {
        val nothingElse = Proxy.newProxyInstance(javaClass.classLoader, arrayOf(AndroidCoreInterface::class.java)) { _, method, _ ->
            error("unexpected call ${method.name}")
        } as AndroidCoreInterface
        return object : AndroidCoreInterface by nothingElse {
            override fun addonDeclaresCompanion(addonId: String) = declared && addonId == "rd"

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
                note("prepare ${release.name}")
                return answer(release)
            }

            override fun preparePlayback(addonId: String, itemId: String, title: String?): NativePreparedPlayback {
                note("resolve $itemId")
                return title()
            }

            override fun stopPlayback(sessionId: ULong): Boolean {
                note("end session $sessionId")
                return true
            }
        }
    }

    private fun status(id: String = stream, state: String = "ready", stage: String? = null, fileBytes: Long? = 700_000_000, dead: String? = null) =
        """{"stream_id":"$id","state":"$state","stage":${if (stage == null) "null" else "\"$stage\""},"tor_progress":100,""" +
            """"peers_found":9,"buffered_s":30.0,"needed_s":5.0,"file_name":"film.mkv","file_bytes":${fileBytes ?: "null"},""" +
            """"dead_reason":${if (dead == null) "null" else "\"$dead\""}}"""

    private fun listed(vararg streams: String) = """{"streams":[${streams.joinToString(",")}]}"""

    /** A companion that answers `status` and `list` from scripts (the last answer of each repeats). */
    private inner class Companion(
        private val statuses: List<String> = listOf(status()),
        private val lists: List<String> = listOf(listed()),
    ) : CompanionChannel {
        private var nextStatus = 0
        private var nextList = 0
        override fun call(method: String, arg: String): CompanionAnswer {
            note("$method $arg".trim())
            return CompanionAnswer.Json(
                when (method) {
                    "status" -> statuses[minOf(nextStatus++, statuses.size - 1)]
                    "list" -> lists[minOf(nextList++, lists.size - 1)]
                    else -> "{}"
                },
            )
        }
    }

    private class Queue : AheadQueue {
        private val pending = ArrayDeque<() -> Unit>()
        override fun run(work: () -> Unit) {
            pending += work
        }
        override fun settle() {
            while (pending.isNotEmpty()) pending.removeFirst()()
        }
    }

    private class FakePacing : Pacing {
        var now = 0L
        override fun now() = now
        override fun pause(millis: Long) {
            now += millis
        }
    }

    private fun play(
        core: AndroidCoreInterface,
        state: SourcesState,
        n: Int,
        companion: CompanionChannel,
        queue: AheadQueue = Queue(),
        wanted: () -> Boolean = { true },
        held: () -> String? = { null },
    ) = prepareFirstPlayable(core, ReleasePick("rd", release(n), state.target), state, "Film", {}, wanted, FakePacing(), companion, queue, held)

    private val stops get() = synchronized(log) { log.filter { it.startsWith("stop ") } }
    private fun at(line: String) = synchronized(log) { log.indexOf(line) }

    // A stream begun before Play belongs to the try that plays it, until a playback has it.

    @Test fun playThenBackWhileTheFirstReleaseIsBeingBegunStopsItsStream() {
        val state = state()
        val queue = Queue()
        val core = core()
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        try {
            // Play, then Back while "Resolving video…" shows: the player is not wanted when the queue has drained.
            play(core, state, 1, companion, queue, wanted = { false })
            fail("expected the try to end")
        } catch (_: CancellationException) {
        }
        assertEquals(listOf("stop $stream"), stops)
    }

    @Test fun aFaultAtPlayStopsTheStreamBegunAhead() {
        val state = state()
        val queue = Queue()
        var asked = 0
        val core = core { if (++asked == 1) companionPlayback() else throw AndroidCoreException.Playback("add-on error: Timeout: wall-clock deadline") }
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        try {
            play(core, state, 1, companion, queue)
            fail("expected the fault")
        } catch (_: AndroidCoreException.Playback) {
        }
        assertEquals(listOf("stop $stream"), stops)
    }

    @Test fun aReleaseBegunAheadThatCannotPlayAfterAllIsStoppedBeforeTheNextIsAskedFor() {
        val state = state()
        val queue = Queue()
        var asked = 0
        val core = core { release ->
            when {
                release.name == "Film.2" -> webPlayback()
                ++asked == 1 -> companionPlayback()
                else -> throw AndroidCoreException.Unavailable("Too large to stream", false)
            }
        }
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()

        val prepared = play(core, state, 1, companion, queue)
        assertNull(prepared.companionStream)
        assertEquals(listOf("stop $stream"), stops)
        // The companion runs one stream: it is free before the add-on is asked for the next release.
        assertTrue(log.toString(), at("stop $stream") < at("prepare Film.2"))
        assertEquals(mapOf(release(1).infoHash to "Too large to stream"), state.tried.toMap())
    }

    @Test fun aStreamBegunAheadIsStoppedWhenTheAddOnAnswersWithAnotherSource() {
        val state = state()
        val queue = Queue()
        var asked = 0
        val core = core { if (++asked == 1) companionPlayback() else webPlayback() }
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()

        assertNull(play(core, state, 1, companion, queue).companionStream)
        assertEquals(listOf("stop $stream"), stops)
    }

    @Test fun leavingWhileACompanionReleaseIsAwaitedStopsItAndEndsItsSession() {
        val state = state()
        val core = core()
        // Finding peers, and the person leaves on the second look.
        val companion = Companion(statuses = listOf(status(state = "starting", stage = "peers", fileBytes = null)))
        var looks = 0
        try {
            play(core, state, 1, companion, wanted = { ++looks < 3 })
            fail("expected the try to end")
        } catch (_: CancellationException) {
        }
        assertEquals(listOf("stop $stream"), stops)
        assertTrue(log.toString(), "end session 4" in log)
    }

    // What was prepared for a player that is gone goes back.

    @Test fun aPlaybackPreparedForAPlayerThatWasLeftIsGivenBack() = runBlocking {
        val state = state()
        val core = core()
        lateinit var job: Job
        val companion = object : CompanionChannel {
            override fun call(method: String, arg: String): CompanionAnswer {
                note("$method $arg".trim())
                // Back is pressed while the status that names the file is under way.
                if (method == "status") job.cancel()
                return CompanionAnswer.Json(if (method == "status") status() else listed())
            }
        }
        var played: NativePreparedPlayback? = null
        val givenBack = mutableListOf<NativePreparedPlayback>()
        job = launch {
            onIoOwned({ givenBack += it }) { play(core, state, 1, companion, wanted = { job.isActive }) }.onSuccess { played = it }
        }
        job.join()
        assertNull(played)
        assertEquals(1, givenBack.size)
        assertEquals(stream, givenBack.single().companionStream)
    }

    @Test fun aPlaybackThePlayerTakesIsNotGivenBackAndNeitherIsAFailure() = runBlocking {
        val givenBack = mutableListOf<String>()
        assertEquals("film", onIoOwned<String>({ givenBack += it }) { "film" }.getOrNull())
        assertTrue(onIoOwned<String>({ givenBack += it }) { error("no film") }.isFailure)
        assertTrue(givenBack.isEmpty())
    }

    @Test fun aPreparedPlaybackNobodyWillPlayIsStoppedAndItsSessionEnded() {
        val companion = Companion()
        abandonPrepared(companionPlayback(), core(), companion)
        assertEquals(listOf("stop $stream", "end session 4"), log)
        log.clear()
        // What the companion does not stream has only its session to end.
        abandonPrepared(webPlayback(), core(), companion)
        assertEquals(listOf("end session 5"), log)
    }

    // Nothing else runs at the companion when an add-on is asked for something to play.

    @Test fun streamsNobodyPlaysAreStoppedAndTheOnesKeptAreLeft() {
        val kept = "1111111111111111"
        val keptButDead = "2222222222222222"
        val companion = Companion(
            lists = listOf(
                listed(status(kept), status(stray), status(keptButDead, state = "dead", dead = "stalled"), status("3333333333333333", state = "starting", fileBytes = null)),
            ),
        )
        stopOtherStreams(companion, setOf(kept, keptButDead))
        // A stream kept on purpose stays while it lives; a dead one would only be found dead.
        assertEquals(listOf("list", "stop $stray", "stop $keptButDead", "stop 3333333333333333"), log)
    }

    @Test fun aCompanionThatCannotListStopsNothing() {
        for (answer in listOf(
            CompanionAnswer.Missing,
            CompanionAnswer.Failed("DeadObjectException"),
            CompanionAnswer.Json("not json"),
            CompanionAnswer.Json("""{"error":{"code":"stopped","message":"The companion is stopped"}}"""),
            CompanionAnswer.Json("""{"streams":"none"}"""),
        )) {
            val asked = mutableListOf<String>()
            stopOtherStreams({ method, _ -> asked += method; answer }, emptySet())
            assertEquals(listOf("list"), asked)
        }
    }

    @Test fun whatStillRunsAtTheCompanionIsStoppedBeforeAReleaseIsAskedFor() {
        val state = state()
        // Left by an app that was killed, or by a start nobody heard the end of.
        val companion = Companion(lists = listOf(listed(status(stray)), listed()))
        val prepared = play(core(), state, 1, companion)
        assertEquals(stream, prepared.companionStream)
        assertEquals(listOf("list", "stop $stray", "prepare Film.1", "status $stream"), log)
    }

    @Test fun anAddOnThatMayNotUseTheCompanionIsNotAskedAboutIt() {
        val state = state()
        val companion = Companion(lists = listOf(listed(status(stray))))
        play(core(declared = false) { webPlayback() }, state, 1, companion)
        assertEquals(listOf("prepare Film.1"), log)
    }

    @Test fun theStreamThePlayerHoldsIsNotStopped() {
        val state = state()
        val companion = Companion(lists = listOf(listed(status(stray))))
        play(core { webPlayback() }, state, 1, companion, held = { stray })
        assertEquals(emptyList<String>(), stops)
    }

    @Test fun aTryThatEndsInAFaultLeavesNothingRunning() {
        val state = state()
        // The add-on began a stream and then failed: the app never heard its id.
        val companion = Companion(lists = listOf(listed(), listed(status(stray, state = "starting", fileBytes = null))))
        val core = core { throw AndroidCoreException.Playback("add-on error: Timeout: wall-clock deadline") }
        try {
            play(core, state, 1, companion)
            fail("expected the fault")
        } catch (_: AndroidCoreException.Playback) {
        }
        assertEquals(listOf("list", "prepare Film.1", "list", "stop $stray"), log)
    }

    // What the companion cannot do for its own reasons is no verdict on a release.

    @Test fun aPrepareTheCompanionWouldNotTakeForItsOwnReasonsIsTrouble() {
        fun refused(code: String, message: String) = CompanionAnswer.Json("""{"error":{"code":"$code","message":"$message"}}""")
        assertEquals("The RVAH Tor app is not installed", prepareTrouble(CompanionAnswer.Missing))
        assertEquals("The RVAH Tor app does not answer", prepareTrouble(CompanionAnswer.Failed("DeadObjectException")))
        assertEquals("Tor is not connected", prepareTrouble(refused("tor_down", "Tor is not connected")))
        assertEquals("not enough free storage", prepareTrouble(refused("low_storage", "not enough free storage")))
        assertEquals("The companion is stopped", prepareTrouble(refused("stopped", "The companion is stopped")))
        // Taken, or turned away for what was asked: the add-on's answer stands.
        assertNull(prepareTrouble(CompanionAnswer.Json("""{"stream_id":"$stream"}""")))
        assertNull(prepareTrouble(refused("bad_request", "the info hash must be 40 hexadecimal characters")))
        // An answer nobody can read is the companion's trouble, not the release's.
        assertEquals("The RVAH Tor app gave an answer RVAH cannot read", prepareTrouble(CompanionAnswer.Json("not json")))
    }

    @Test fun troubleIsRememberedForAPrepareOnlyAndToldOnce() {
        var answer: CompanionAnswer = CompanionAnswer.Missing
        val watched = WatchedCompanion { _, _ -> answer }
        watched.call("status", stream)
        watched.call("warm", "")
        assertNull(watched.takeTrouble())
        assertSame(CompanionAnswer.Missing, watched.call("prepare", "{}"))
        assertEquals("The RVAH Tor app is not installed", watched.takeTrouble())
        assertNull(watched.takeTrouble())
        // A prepare that is taken clears what an earlier one left.
        watched.call("prepare", "{}")
        answer = CompanionAnswer.Json("""{"stream_id":"$stream"}""")
        watched.call("prepare", "{}")
        assertNull(watched.takeTrouble())
    }

    /** An add-on's call that reaches the companion as the real one does, and answers as the guide says. */
    private fun asksCompanionThenGivesUp(watched: WatchedCompanion): (ReleaseRecord) -> NativePreparedPlayback = { release ->
        watched.call("prepare", """{"info_hash":"${release.infoHash}"}""")
        throw AndroidCoreException.Unavailable("the companion would not take it", false)
    }

    @Test fun whenTheCompanionIsMissingTheTriesStopAtOnceAndNoReleaseIsBlamed() {
        val state = state()
        val watched = WatchedCompanion { method, _ -> note(method); CompanionAnswer.Missing }
        try {
            play(core(answer = asksCompanionThenGivesUp(watched)), state, 1, watched)
            fail("expected the tries to stop")
        } catch (e: CompanionDown) {
            assertEquals("The RVAH Tor app is not installed", e.reason)
        }
        assertEquals(1, log.count { it == "prepare Film.1" })
        assertEquals(0, log.count { it.startsWith("prepare Film.") && it != "prepare Film.1" })
        assertTrue(state.tried.isEmpty())
    }

    @Test fun aCompanionThatRefusesForItsOwnReasonsStopsTheTriesWithItsMessageWhateverTheAddOnSays() {
        for (addOnSays in listOf<() -> Nothing>(
            { throw AndroidCoreException.Unavailable("Tor is not connected", false) },
            { throw AndroidCoreException.Playback("add-on error: Tor is not connected") },
            { throw AndroidCoreException.Busy("Tor is not connected") },
        )) {
            val state = state()
            val watched = WatchedCompanion { method, _ ->
                CompanionAnswer.Json(if (method == "prepare") """{"error":{"code":"tor_down","message":"Tor is not connected"}}""" else listed())
            }
            val pacing = FakePacing()
            try {
                prepareFirstPlayable(
                    core { release -> watched.call("prepare", release.infoHash); addOnSays() },
                    ReleasePick("rd", release(1), state.target), state, "Film", {}, { true }, pacing, watched, Queue(),
                )
                fail("expected the tries to stop")
            } catch (e: CompanionDown) {
                assertEquals("Tor is not connected", e.reason)
            }
            assertTrue(state.tried.isEmpty())
            // Not waited out as a busy service either.
            assertEquals(0L, pacing.now)
        }
    }

    @Test fun aRefusalThatIsAboutWhatWasAskedLeavesTheAddOnsAnswerStanding() {
        val state = state()
        val watched = WatchedCompanion { method, _ ->
            CompanionAnswer.Json(if (method == "prepare") """{"error":{"code":"bad_request","message":"the info hash is not valid"}}""" else listed())
        }
        val core = core { release ->
            if (release.name == "Film.2") {
                webPlayback()
            } else {
                watched.call("prepare", release.infoHash)
                throw AndroidCoreException.Unavailable("This release has no usable info hash", false)
            }
        }
        assertNull(play(core, state, 1, watched).companionStream)
        assertEquals(mapOf(release(1).infoHash to "This release has no usable info hash"), state.tried.toMap())
    }

    @Test fun aCompanionThatWillNotTakeTheJobIsNotHeldAgainstTheFirstReleaseBeforePlay() {
        val state = state()
        val queue = Queue()
        val watched = WatchedCompanion { _, _ -> CompanionAnswer.Missing }
        state.prepareAhead(core(answer = asksCompanionThenGivesUp(watched)), "rd", watched, enabled = true, queue = queue)
        queue.settle()
        assertTrue(state.tried.isEmpty())
        // And what it left does not stop a later try that the companion takes.
        assertNull(watched.takeTrouble())
    }

    private fun waitFails(companion: CompanionChannel, pacing: FakePacing = FakePacing()): Exception {
        try {
            awaitCompanionStream(companion, stream, {}, { true }, pacing)
        } catch (e: CompanionDown) {
            return e
        } catch (e: CompanionFailed) {
            return e
        }
        throw AssertionError("expected the wait to fail")
    }

    @Test fun aWaitThatEndsForTheCompanionsOwnReasonsIsNoVerdictOnTheRelease() {
        // Uninstalled, or dead, between the add-on's call and the first look.
        val gone = waitFails(CompanionChannel { _, _ -> CompanionAnswer.Missing })
        assertTrue(gone is CompanionDown)
        assertEquals("The RVAH Tor app is not installed", gone.message)

        // A minute, and Tor is still connecting: the next release would wait the same minute.
        val pacing = FakePacing()
        val connecting = Companion(statuses = listOf(status(state = "starting", stage = "tor", fileBytes = null)))
        val noTor = waitFails(connecting, pacing)
        assertTrue(noTor is CompanionDown)
        assertEquals("Tor did not connect within a minute", noTor.message)
        assertEquals(60_000L, pacing.now)
        assertEquals(listOf("stop $stream"), stops)

        // A minute without an answer.
        log.clear()
        val silent = waitFails(CompanionChannel { method, arg -> note("$method $arg"); CompanionAnswer.Failed("DeadObjectException") })
        assertTrue(silent is CompanionDown)
        assertEquals("The RVAH Tor app does not answer", silent.message)
        assertEquals(listOf("stop $stream"), stops)

        // A minute of finding peers is the release's own slowness.
        val slow = waitFails(Companion(statuses = listOf(status(state = "starting", stage = "peers", fileBytes = null))))
        assertTrue(slow is CompanionFailed)
    }

    // A title an add-on resolves by itself is waited for like a release.

    private fun title(core: AndroidCoreInterface, companion: CompanionChannel, progress: (String) -> Unit = {}) =
        prepareTitle(core, "rd", "movie:7", "Film", progress, { true }, FakePacing(), companion, Queue())

    @Test fun aTitleResolvedToACompanionStreamIsWaitedForUntilItsFileIsKnown() {
        val companion = Companion(statuses = listOf(status(state = "starting", stage = "peers", fileBytes = null), status()))
        val lines = mutableListOf<String>()
        val prepared = title(core(), companion) { lines += it }
        assertEquals(stream, prepared.companionStream)
        assertEquals(listOf("list", "resolve movie:7", "status $stream", "status $stream"), log)
        assertEquals(listOf("Finding peers · 9 found", "Buffering 30 s of 5 s"), lines)
    }

    @Test fun aTitleWhoseStreamDiesFailsWithItsReasonAndEndsItsSession() {
        val companion = Companion(statuses = listOf(status(state = "dead", fileBytes = null, dead = "no_peers")))
        try {
            title(core(), companion)
            fail("expected the title to fail")
        } catch (e: CompanionFailed) {
            assertEquals("No peers for this release", e.reason)
        }
        assertEquals(listOf("stop $stream"), stops)
        assertTrue(log.toString(), "end session 4" in log)
    }

    @Test fun aTitleThatIsNotACompanionStreamIsHandedOverAtOnce() {
        val companion = Companion()
        assertNull(title(core(declared = false, title = { webPlayback() }), companion).companionStream)
        assertEquals(listOf("resolve movie:7"), log)
    }

    // One call to the companion's provider, read as an answer.

    @Test fun aProviderCallIsReadAsAnAnswer() {
        assertEquals(CompanionAnswer.Json("{}"), companionAnswer { "{}" })
        // No such provider, or one that is not RVAH Tor signed like this app.
        assertSame(CompanionAnswer.Missing, companionAnswer { throw NoCompanion() })
        // Installed, and it will not have this app: signed with another key.
        assertSame(CompanionAnswer.Missing, companionAnswer { throw SecurityException("Permission Denial") })
        // Anything else is a call that failed, and may work when asked again: the
        // provider died meanwhile, sent nothing, or is from before this method.
        assertEquals(CompanionAnswer.Failed("no answer"), companionAnswer { null })
        assertEquals(CompanionAnswer.Failed("IllegalStateException"), companionAnswer { throw IllegalStateException("content://com.rvah.tor.stream") })
        assertEquals(CompanionAnswer.Failed("IllegalArgumentException"), companionAnswer { throw IllegalArgumentException("Unknown control method") })
    }
}
