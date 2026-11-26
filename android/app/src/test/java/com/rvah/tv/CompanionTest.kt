package com.rvah.tv

import java.util.concurrent.CancellationException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import uniffi.rvah_android.CompanionAnswer

class CompanionTest {
    private val id = "0123456789abcdef"

    /** A companion's status as it writes one: every key present, unknowns null. */
    private fun status(
        state: String = "starting",
        stage: String? = null,
        tor: Int = 100,
        peers: Int = 0,
        buffered: Double = 0.0,
        needed: Double = 10.0,
        fileName: String? = null,
        fileBytes: Long? = null,
        dead: String? = null,
    ): String {
        fun text(value: String?) = if (value == null) "null" else "\"$value\""
        return """{"stream_id":"$id","state":"$state","stage":${text(stage)},"tor_progress":$tor,"peers_found":$peers,""" +
            """"buffered_s":$buffered,"needed_s":$needed,"file_name":${text(fileName)},"file_bytes":${fileBytes ?: "null"},""" +
            """"dead_reason":${text(dead)}}"""
    }

    /** Answers `status` from a script (the last answer repeats) and records every call. */
    private class Scripted(private vararg val statuses: CompanionAnswer) : CompanionChannel {
        val calls = mutableListOf<Pair<String, String>>()
        private var next = 0
        override fun call(method: String, arg: String): CompanionAnswer {
            calls += method to arg
            if (method != "status") return CompanionAnswer.Json("{}")
            return statuses[minOf(next++, statuses.size - 1)]
        }
        val stops get() = calls.filter { it.first == "stop" }.map { it.second }
        val asked get() = calls.count { it.first == "status" }
    }

    private fun json(text: String) = CompanionAnswer.Json(text)

    private class FakePacing : Pacing {
        var now = 0L
        val waits = mutableListOf<Long>()
        override fun now() = now
        override fun pause(millis: Long) {
            waits += millis
            now += millis
        }
    }

    @Test fun aStatusIsReadWithItsUnknownsLeftOut() {
        val starting = CompanionStatus.parse(status(stage = "tor", tor = 40))!!
        assertEquals("starting", starting.state)
        assertEquals("tor", starting.stage)
        assertEquals(40, starting.torProgress)
        assertNull(starting.fileBytes)
        assertNull(starting.fileName)
        assertNull(starting.deadReason)
        val ready = CompanionStatus.parse(status("ready", null, peers = 14, buffered = 6.9, fileName = "film.mkv", fileBytes = 1234567890123))!!
        assertEquals(1234567890123, ready.fileBytes)
        assertEquals("film.mkv", ready.fileName)
        assertNull(ready.stage)
        // An error answer, and anything that is not a status, is no status.
        assertNull(CompanionStatus.parse("""{"error":{"code":"unknown_stream","message":"no such stream"}}"""))
        assertNull(CompanionStatus.parse("not json"))
        assertNull(CompanionStatus.parse("{}"))
    }

    @Test fun progressLinesFollowTheStage() {
        fun line(json: String) = companionProgress(CompanionStatus.parse(json)!!)
        assertEquals("Starting Tor… 40 %", line(status(stage = "tor", tor = 40)))
        assertEquals("Finding peers · 14 found", line(status(stage = "peers", peers = 14)))
        assertEquals("Reading the file list…", line(status(stage = "metadata", peers = 20)))
        assertEquals("Buffering 6 s of 10 s", line(status(stage = "buffering", buffered = 6.9)))
        assertEquals("Buffering 4 s of 5 s", line(status(stage = "buffering", buffered = 4.2, needed = 5.0)))
        assertEquals("Buffering 12 s of 10 s", line(status("ready", null, buffered = 12.0)))
        assertEquals("Starting through Tor…", line(status()))
    }

    @Test fun theStreamIsHandedOverAsSoonAsItsFileIsKnown() {
        val companion = Scripted(
            json(status(stage = "tor", tor = 40)),
            json(status(stage = "peers", peers = 3)),
            json(status(stage = "metadata", peers = 9)),
            json(status(stage = "buffering", fileName = "film.mkv", fileBytes = 700_000_000)),
        )
        val pacing = FakePacing()
        val lines = mutableListOf<String>()
        val found = awaitCompanionStream(companion, id, { lines += it }, { true }, pacing)
        assertEquals("film.mkv", found.fileName)
        assertEquals(4, companion.asked)
        assertEquals(List(4) { "status" to id }, companion.calls)
        assertEquals(listOf(250L, 250L, 250L), pacing.waits)
        assertEquals(
            listOf("Starting Tor… 40 %", "Finding peers · 3 found", "Reading the file list…", "Buffering 0 s of 10 s"),
            lines,
        )
    }

    private fun failure(companion: Scripted, pacing: FakePacing = FakePacing(), wanted: () -> Boolean = { true }): String {
        try {
            awaitCompanionStream(companion, id, {}, wanted, pacing)
        } catch (e: CompanionFailed) {
            return e.reason
        }
        fail("expected the stream to fail")
        return ""
    }

    @Test fun aDeadStreamIsStoppedAndFailsWithItsReason() {
        for ((reason, sentence) in listOf(
            "no_peers" to "No peers for this release",
            "no_metadata" to "The release's file list could not be fetched",
            "no_video" to "This release has no video file",
            "stalled" to "The stream stopped",
        )) {
            val companion = Scripted(json(status(stage = "peers")), json(status("dead", null, dead = reason)))
            assertEquals(sentence, failure(companion))
            assertEquals(listOf(id), companion.stops)
        }
    }

    @Test fun aStreamThatTheCompanionNoLongerKnowsFails() {
        val companion = Scripted(json("""{"error":{"code":"unknown_stream","message":"no such stream"}}"""))
        assertEquals("The stream stopped", failure(companion))
    }

    @Test fun aStreamWithoutAFileAfterAMinuteIsStopped() {
        val companion = Scripted(json(status(stage = "peers", peers = 2)))
        val pacing = FakePacing()
        assertEquals("This release did not start within a minute", failure(companion, pacing))
        assertEquals(60_000L, pacing.now)
        assertEquals(listOf(id), companion.stops)
    }

    @Test fun leavingStopsTheStream() {
        val companion = Scripted(json(status(stage = "peers")))
        var polls = 0
        try {
            awaitCompanionStream(companion, id, {}, { ++polls < 3 }, FakePacing())
            fail("expected the wait to end")
        } catch (_: CancellationException) {
        }
        assertEquals(listOf(id), companion.stops)
        assertEquals(2, companion.asked)
    }

    @Test fun aMissingCompanionSaysSo() {
        val companion = Scripted(CompanionAnswer.Missing)
        try {
            awaitCompanionStream(companion, id, {}, { true }, FakePacing())
            fail("expected the wait to end")
        } catch (e: CompanionDown) {
            // Not a failed release: no other release would do better.
            assertEquals("The RVAH Tor app is not installed", e.reason)
        }
        assertTrue(companion.stops.isEmpty())
    }

    @Test fun aCallThatFailsIsAskedAgainAndGivesUpAtTheLimit() {
        // One failed call is not the stream's end: the next answer counts.
        val recovering = Scripted(
            CompanionAnswer.Failed("the provider threw"),
            json(status(stage = "buffering", fileName = "film.mp4", fileBytes = 5)),
        )
        assertEquals(5L, awaitCompanionStream(recovering, id, {}, { true }, FakePacing()).fileBytes)
        val broken = Scripted(CompanionAnswer.Failed("the provider threw"))
        try {
            awaitCompanionStream(broken, id, {}, { true }, FakePacing())
            fail("expected the wait to end")
        } catch (e: CompanionDown) {
            assertEquals("The RVAH Tor app does not answer", e.reason)
        }
    }

    @Test fun torIsKeptWarmOnlyWhenAnAddOnWantsTheCompanion() {
        val companion = Scripted(json(status()))
        assertFalse(keepWarm(companion) { false })
        assertTrue(companion.calls.isEmpty())
        assertTrue(keepWarm(companion) { true })
        assertEquals(listOf("warm" to ""), companion.calls)
    }

    private fun spec(stream: String?) = PlaybackSpec(1uL, "content://x", StreamProtocol.Progressive, emptyMap(), 0, emptyList(), "Film", stream)

    @Test fun aStreamIsStoppedWhenPlaybackMovesOffIt() {
        // Leaving the player, or playing something else.
        assertEquals(id, streamToStop(spec(id), null))
        assertEquals(id, streamToStop(spec(id), spec(null)))
        assertEquals(id, streamToStop(spec(id), spec("fedcba9876543210")))
        // The same stream played again goes on; and what is not a companion stream has nothing to stop.
        assertNull(streamToStop(spec(id), spec(id)))
        assertNull(streamToStop(spec(null), null))
        assertNull(streamToStop(null, spec(id)))
    }
}
