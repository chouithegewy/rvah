package com.rvah.tv

import java.lang.reflect.Proxy
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rvah_android.AndroidCoreException
import uniffi.rvah_android.AndroidCoreInterface
import uniffi.rvah_android.CompanionAnswer
import uniffi.rvah_android.NativePreparedPlayback
import uniffi.rvah_android.NativeProtocol
import uniffi.rvah_android.ReleaseRecord
import uniffi.rvah_android.SourceQuery

/** The first source of a list, begun at the companion before Play is pressed. */
class PrepareAheadTest {
    private fun release(n: Int) = ReleaseRecord("Film.$n", n.toString().padStart(40, '0'), null, null, null, emptyList())

    private fun state(refused: Map<String, String> = emptyMap()) =
        SourcesState(SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null)))
            .apply { show((1..4).map(::release), refused) }

    private val stream = "0123456789abcdef"

    /** Everything asked of the core and of the companion, in the order it was asked. */
    private val log = mutableListOf<String>()

    private var session = 3uL

    /** What the core hands out for a release the companion streams: a session of its own each time. */
    private fun companionPlayback() = NativePreparedPlayback(
        ++session, "content://com.rvah.tor.stream/stream/$stream", NativeProtocol.COMPANION, emptyList(), 0u, emptyList(), "Film", null,
        emptyList(), stream,
    )

    private fun webPlayback() = NativePreparedPlayback(
        ++session, "https://cdn.example/film.mp4", NativeProtocol.PROGRESSIVE, emptyList(), 0u, emptyList(), "Film", null, emptyList(), null,
    )

    /** A core with one add-on, `rd`, that may use the companion or may not. */
    private fun core(
        declared: Boolean = true,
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
                log += "prepare ${release.name}"
                return answer(release)
            }

            override fun stopPlayback(sessionId: ULong): Boolean {
                log += "end session $sessionId"
                return true
            }
        }
    }

    private fun status(state: String = "ready", fileBytes: Long? = 700_000_000, dead: String? = null) =
        """{"stream_id":"$stream","state":"$state","stage":null,"tor_progress":100,"peers_found":9,"buffered_s":30.0,""" +
            """"needed_s":5.0,"file_name":"film.mkv","file_bytes":${fileBytes ?: "null"},""" +
            """"dead_reason":${if (dead == null) "null" else "\"$dead\""}}"""

    /** A companion whose stream answers from a script (the last answer repeats). */
    private inner class Companion(private vararg val statuses: String = arrayOf(status())) : CompanionChannel {
        private var next = 0
        override fun call(method: String, arg: String): CompanionAnswer {
            log += "$method $arg"
            if (method != "status") return CompanionAnswer.Json("{}")
            return CompanionAnswer.Json(statuses[minOf(next++, statuses.size - 1)])
        }
    }

    /** Work in the order it was asked, run when the test lets it. */
    private class Queue : AheadQueue {
        private val pending = ArrayDeque<() -> Unit>()
        override fun run(work: () -> Unit) {
            pending += work
        }
        override fun settle() {
            while (pending.isNotEmpty()) pending.removeFirst()()
        }
    }

    private class Memory : Flags {
        private val kept = mutableMapOf<String, Boolean>()
        override fun get(name: String, otherwise: Boolean) = kept[name] ?: otherwise
        override fun set(name: String, value: Boolean) {
            kept[name] = value
        }
    }

    private class FakePacing : Pacing {
        var now = 0L
        override fun now() = now
        override fun pause(millis: Long) {
            now += millis
        }
    }

    private fun play(core: AndroidCoreInterface, state: SourcesState, n: Int, companion: CompanionChannel, queue: AheadQueue) =
        prepareFirstPlayable(core, ReleasePick("rd", release(n), state.target), state, "Film", {}, { true }, FakePacing(), companion, queue)

    private val stops get() = log.filter { it.startsWith("stop ") }
    private val prepares get() = log.filter { it.startsWith("prepare ") }

    @Test fun theSettingIsOffUntilItIsSwitchedOnAndIsKept() {
        val flags = Memory()
        assertFalse(AppSettings(flags).prepareAhead)
        AppSettings(flags).choosePrepareAhead(true)
        assertTrue(AppSettings(flags).prepareAhead)
        AppSettings(flags).choosePrepareAhead(false)
        assertFalse(AppSettings(flags).prepareAhead)
    }

    @Test fun offByDefaultNothingIsPrepared() {
        val state = state()
        val queue = Queue()
        state.prepareAhead(core(), "rd", Companion(), enabled = AppSettings(Memory()).prepareAhead, queue = queue)
        queue.settle()
        assertEquals(emptyList<String>(), log)
    }

    @Test fun onTheFirstReleaseIsBegunOnceAndPlayFindsItRunning() {
        val state = state()
        val queue = Queue()
        val core = core()
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        // The list is shown again, longer: nothing more is begun.
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        // The add-on began the stream; the core's session for it is not held.
        assertEquals(listOf("prepare Film.1", "end session 4"), log)

        val prepared = play(core, state, 1, companion, queue)
        // Play asks the add-on again, which finds the stream it began; nothing stopped it.
        assertEquals(listOf("prepare Film.1", "prepare Film.1"), prepares)
        assertEquals(emptyList<String>(), stops)
        assertEquals(5uL, prepared.sessionId)
        assertEquals(stream, prepared.companionStream)
        assertEquals("Film.1", state.playing?.name)
    }

    @Test fun anotherReleasePlayedStopsTheOneBegunAheadFirst() {
        val state = state()
        val queue = Queue()
        val core = core { release -> if (release.name == "Film.1") companionPlayback() else webPlayback() }
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        log.clear()

        play(core, state, 3, companion, queue)
        // Stopped once, and before the other release is asked for: the companion runs one stream at a time.
        assertEquals(listOf("stop $stream", "list ", "prepare Film.3"), log)
        // Back at the list, another release: there is nothing left to stop.
        play(core, state, 2, companion, queue)
        assertEquals(listOf("stop $stream"), stops)
    }

    @Test fun leavingTheListStopsIt() {
        val state = state()
        val queue = Queue()
        val core = core()
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        log.clear()

        state.dropAhead(companion, queue)
        state.dropAhead(companion, queue)
        queue.settle()
        assertEquals(listOf("stop $stream"), log)
        // The list is shown again: one stream a list, and it has had it.
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        assertEquals(listOf("stop $stream"), log)
    }

    @Test fun aListLeftWhileItsFirstReleaseIsBeingBegunHasTheStreamStoppedAfterwards() {
        val state = state()
        val queue = Queue()
        val companion = Companion()
        lateinit var core: AndroidCoreInterface
        // The person leaves while the add-on is at work.
        core = core { state.dropAhead(companion, queue); companionPlayback() }
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        assertEquals(listOf("prepare Film.1", "end session 4", "stop $stream"), log)
    }

    @Test fun aListLeftBeforeItsFirstReleaseWasBegunBeginsNothing() {
        val state = state()
        val queue = Queue()
        val companion = Companion()
        state.prepareAhead(core(), "rd", companion, enabled = true, queue = queue)
        state.dropAhead(companion, queue)
        queue.settle()
        assertEquals(emptyList<String>(), log)
    }

    @Test fun playWaitsForWhatWasBegunAheadAndSkipsWhatWasNot() {
        val state = state()
        val queue = Queue()
        val core = core { release -> if (release.name == "Film.1") companionPlayback() else webPlayback() }
        val companion = Companion()
        // Asked for, and not begun yet when another release is played: it is never begun.
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        play(core, state, 2, companion, queue)
        assertEquals(listOf("list ", "prepare Film.2"), log)

        // Asked for, and not begun yet when that very release is played: begun first, then played.
        log.clear()
        val other = state()
        other.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        play(core, other, 1, companion, queue)
        assertEquals(listOf("prepare Film.1", "prepare Film.1"), prepares)
        assertEquals(emptyList<String>(), stops)
    }

    @Test fun noStreamIsBegunAheadOnceAReleaseOfTheListHasBeenPlayed() {
        val state = state()
        val queue = Queue()
        val core = core { webPlayback() }
        val companion = Companion()
        play(core, state, 2, companion, queue)
        log.clear()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        assertEquals(emptyList<String>(), log)
    }

    @Test fun aReleaseAlreadyTriedOrRefusedIsNotBegun() {
        val queue = Queue()
        val companion = Companion()
        // Every release was refused before: the first listed is one of them.
        val refused = state((1..4).associate { release(it).infoHash to "blocked" })
        refused.prepareAhead(core(), "rd", companion, enabled = true, queue = queue)
        val tried = state().apply { tried[release(1).infoHash] = "not cached" }
        tried.prepareAhead(core(), "rd", companion, enabled = true, queue = queue)
        // And a list with nothing in it yet has no first release; when it has one, that is begun.
        val empty = SourcesState(SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null)))
        empty.prepareAhead(core(), "rd", companion, enabled = true, queue = queue)
        queue.settle()
        assertEquals(emptyList<String>(), log)
        empty.show(listOf(release(2)), emptyMap())
        empty.prepareAhead(core(), "rd", companion, enabled = true, queue = queue)
        queue.settle()
        assertEquals(listOf("prepare Film.2", "end session 4"), log)
    }

    @Test fun anAppLeftWhileTheListWasEmptyStillBeginsTheFirstReleaseWhenItIsBack() {
        val state = SourcesState(SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null)))
        val queue = Queue()
        val companion = Companion()
        // Nothing to stop yet; the search goes on meanwhile.
        state.dropAhead(companion, queue)
        state.show(listOf(release(1)), emptyMap())
        state.prepareAhead(core(), "rd", companion, enabled = true, queue = queue)
        queue.settle()
        assertEquals(listOf("prepare Film.1", "end session 4"), log)
    }

    @Test fun nothingIsBegunThroughAnAddOnWithoutThePermission() {
        val state = state()
        val queue = Queue()
        state.prepareAhead(core(declared = false), "rd", Companion(), enabled = true, queue = queue)
        queue.settle()
        assertEquals(emptyList<String>(), log)
    }

    @Test fun aSourceThatIsNotACompanionStreamIsLetGo() {
        val state = state()
        val queue = Queue()
        val core = core { webPlayback() }
        val companion = Companion()
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        assertEquals(listOf("prepare Film.1", "end session 4"), log)
        // Nothing is held for it: another release played has no stream to stop.
        play(core, state, 2, companion, queue)
        assertEquals(emptyList<String>(), stops)
    }

    @Test fun aStreamTheCompanionGaveUpIsStoppedSoThatPlayBeginsItAfresh() {
        val state = state()
        val queue = Queue()
        val core = core()
        // Ten minutes on the list: the companion stopped the stream nobody read. Asked again, it starts.
        val companion = Companion(status("dead", null, "stopped"), status())
        state.prepareAhead(core, "rd", companion, enabled = true, queue = queue)
        queue.settle()
        log.clear()

        val prepared = play(core, state, 1, companion, queue)
        assertEquals(listOf("status $stream", "stop $stream", "list ", "prepare Film.1", "status $stream"), log)
        assertSame(stream, prepared.companionStream)
        // The release is not marked as one that cannot play.
        assertTrue(state.tried.isEmpty())
        assertEquals("Film.1", state.playing?.name)
    }

    @Test fun aReleaseTheAddOnCannotPlayIsMarkedBeforePlayIsPressed() {
        val state = state().apply { focusIndex = 2 }
        val queue = Queue()
        val core = core { throw AndroidCoreException.Unavailable("No trackers for this release", false) }
        state.prepareAhead(core, "rd", Companion(), enabled = true, queue = queue)
        queue.settle()
        assertEquals(mapOf(release(1).infoHash to "No trackers for this release"), state.tried.toMap())
        // The remote is where the person left it.
        assertEquals(2, state.focusIndex)
    }

    @Test fun aBusyServiceSaysNothingAboutTheRelease() {
        val state = state()
        val queue = Queue()
        val core = core { throw AndroidCoreException.Busy("busy") }
        state.prepareAhead(core, "rd", Companion(), enabled = true, queue = queue)
        queue.settle()
        assertTrue(state.tried.isEmpty())
        assertEquals(listOf("prepare Film.1"), log)
    }
}
