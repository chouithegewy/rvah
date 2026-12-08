package com.rvah.tv

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runTest
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rvah_android.CompanionAnswer

@OptIn(ExperimentalCoroutinesApi::class)
class DebugPanelTest {
    private fun circuit(id: Int, peers: Int, bytes: Long) = JSONObject()
        .put("id", id).put("peers", peers).put("connecting", 0).put("received_bytes", bytes)
        .put("age_s", 40).put("first_byte_s", 1.0)

    /** A film of 20 GiB at 22.4 Mbit/s that plays calmly, with [change] laid over it. */
    private fun status(change: JSONObject.() -> Unit = {}): String = JSONObject()
        .put("stream_id", "0123456789abcdef").put("state", "ready").put("stage", JSONObject.NULL)
        .put("tor_progress", 100).put("peers_found", 190).put("peers_live", 31)
        .put("buffered_s", 11.4).put("needed_s", 10.0)
        .put("file_bytes", 21474836480L).put("bitrate_bps", 22_400_000)
        .put("cache_bytes", 100_663_296).put("cache_cap_bytes", 143_654_912).put("low_storage", true)
        .put("tunnels", 3).put("swaps", 2).put("tunnels_ejected", 1).put("wasted_bytes", 12_582_912)
        .put("read_ahead_s", 28.2).put("player_lead_s", 30.0).put("urgency", "calm")
        .put("circuits_replaced_for_bad_blocks", 0)
        .put("piece_bytes", 16_777_216).put("received_bytes", 104_857_600L)
        .put("circuits", JSONArray().put(circuit(1, 2, 10_485_760)).put(circuit(2, 1, 2_097_152)).put(circuit(5, 0, 0)))
        .apply(change).toString()

    private fun read(json: String, atMs: Long) = StreamRead.of(CompanionAnswer.Json(json), atMs)

    private val waiting = StartClock(tryBeganMs = 0, handedOverMs = 21_000, firstPictureMs = null, limitMs = 60_000)
    private val player = PlayerNumbers(bufferedAheadMs = 6_400, budgetBytes = 15 * 1024 * 1024, stalls = 0)

    @Test
    fun theAddressesOfAStarvedStreamAreAccountedFor() {
        val starved = status {
            put("peers_found", 74); put("peers_live", 2)
            put("peers_queued", 0); put("peers_connecting", 5); put("peers_failed", 67)
            put("peers_unchoked", 1); put("peers_seeding", 2)
        }
        val lines = DebugPanel().lines(read(starved, 50_000), 50_000, waiting, player)
        assertEquals(
            "Peers    2 connected, 1 choking us · 2 with the whole file · 5 being dialled · 0 queued · 67 failed, to be tried again",
            lines[3],
        )
        // A companion from before these counts: no such line.
        assertEquals("Storage  cache 96 of 137 MiB · low storage", DebugPanel().lines(read(status(), 50_000), 50_000, waiting, player)[3])
    }

    @Test
    fun twoReadingsASecondApartGiveTheLinesOfTheDesign() {
        val panel = DebugPanel()
        panel.lines(read(status(), 33_000), 33_000, waiting, player)
        val second = status {
            put("received_bytes", 104_857_600L + 6_081_741)
            put("circuits", JSONArray().put(circuit(1, 2, 10_485_760 + 325_059)).put(circuit(2, 1, 2_097_152 + 20_972)).put(circuit(5, 0, 0)))
        }
        assertEquals(
            listOf(
                "Start    34 s of 60 · file known after 21 s · 20.0 GiB · pieces 16 MiB · 22.4 Mbit/s",
                "Stream   held 11 s · read-ahead 28 s · calm · player 6 s of 15 MiB · 0 stalls",
                "Network  5.8 MiB/s in, needs 2.7 · thrown away 12 MiB · 31 peers connected · 190 addresses known",
                "Storage  cache 96 of 137 MiB · low storage",
                "Circuits 3 open, 2 with a peer · 1 closed as idle · 0 for bad blocks · all swapped 2 times",
                "  1 0.31   2 0.02   5 ..",
            ),
            panel.lines(read(second, 34_000), 34_000, waiting, player),
        )
    }

    @Test
    fun afterTheFirstPictureTheStartLineSaysHowLongItTook() {
        val clock = waiting.copy(firstPictureMs = 41_500)
        val lines = DebugPanel().lines(read(status(), 50_000), 50_000, clock, player)
        assertEquals("Start    first picture after 41 s · file known after 21 s · 20.0 GiB · pieces 16 MiB · 22.4 Mbit/s", lines[0])
    }

    @Test
    fun theFirstReadingHasNoRates() {
        val lines = DebugPanel().lines(read(status(), 22_000), 22_000, waiting, player)
        assertEquals("Network  — MiB/s in, needs 2.7 · thrown away 12 MiB · 31 peers connected · 190 addresses known", lines[2])
        assertEquals("  1 new    2 new    5 new", lines[5])
    }

    @Test
    fun aCircuitWithPeersThatBringsNothingForFiveSecondsShowsAsQuiet() {
        val panel = DebugPanel()
        fun at(ms: Long, json: String = status()) = panel.lines(read(json, ms), ms, waiting, player)[5]
        at(0)
        assertEquals("  1 0.00   2 0.00   5 ..", at(4_000))
        assertEquals("  1 --     2 --     5 ..", at(5_000))
        val again = status {
            put("circuits", JSONArray().put(circuit(1, 2, 10_485_760 + 1_048_576)).put(circuit(2, 1, 2_097_152)).put(circuit(5, 0, 0)))
        }
        assertEquals("  1 1.00   2 --     5 ..", at(6_000, again))
    }

    @Test
    fun circuitsThatComeGoOrStartOverNeverGiveARateBelowNothing() {
        val panel = DebugPanel()
        panel.lines(read(status(), 0), 0, waiting, player)
        val changed = status {
            put("received_bytes", 1000)
            put("tunnels", 2)
            put("circuits", JSONArray().put(circuit(2, 1, 4096)).put(circuit(9, 1, 8192)))
        }
        val lines = panel.lines(read(changed, 1_000), 1_000, waiting, player)
        assertTrue(lines[2], lines[2].startsWith("Network  — MiB/s in"))
        assertEquals("  2 new    9 new", lines[5])
        assertFalse(lines.any { it.contains("-0.") || it.contains("−") })
    }

    @Test
    fun moreThanEightCircuitsGoOnTheNextLine() {
        val panel = DebugPanel()
        val many = status {
            put("tunnels", 10)
            put("circuits", JSONArray().apply { (1..10).forEach { put(circuit(it, 0, 0)) } })
        }
        panel.lines(read(many, 0), 0, waiting, player)
        val lines = panel.lines(read(many, 1_000), 1_000, waiting, player)
        assertEquals(7, lines.size)
        assertEquals("  1 ..     2 ..     3 ..     4 ..     5 ..     6 ..     7 ..     8 ..", lines[5])
        assertEquals("  9 ..    10 ..", lines[6])
    }

    @Test
    fun aCompanionFromBeforeTheDisplayShowsWhatItHas() {
        val old = status { remove("piece_bytes"); remove("received_bytes"); remove("circuits") }
        val panel = DebugPanel()
        panel.lines(read(old, 30_000), 30_000, waiting, player)
        val lines = panel.lines(read(old, 31_000), 31_000, waiting, player)
        assertEquals("Start    31 s of 60 · file known after 21 s · 20.0 GiB · 22.4 Mbit/s", lines[0])
        assertTrue(lines[2], lines[2].startsWith("Network  — MiB/s in"))
        assertEquals("Circuits 3 open · 1 closed as idle · 0 for bad blocks · all swapped 2 times", lines[4])
        assertEquals(5, lines.size)
    }

    @Test
    fun aCompanionThatDoesNotAnswerIsSaidNotGuessed() {
        val panel = DebugPanel()
        panel.lines(read(status(), 30_000), 30_000, waiting, player)
        assertEquals(
            listOf("Start    32 s of 60 · file known after 21 s", "Stream   no answer from the RVAH Tor app"),
            panel.lines(StreamRead.NoAnswer, 32_000, waiting, player),
        )
    }

    @Test
    fun aStreamThatDiedIsSaidToHaveStopped() {
        // A dead stream's numbers are all nothing: shown as they are, they read as a calm stream without peers.
        val dead = status { put("state", "dead"); put("dead_reason", "stalled"); put("buffered_s", 0.0); put("peers_live", 0) }
        assertEquals(
            listOf(
                "Start    40 s of 60 · file known after 21 s · 20.0 GiB · pieces 16 MiB · 22.4 Mbit/s",
                "Stream   stopped: The stream stopped",
            ),
            DebugPanel().lines(read(dead, 40_000), 40_000, waiting, player),
        )
        val noPeers = status { put("state", "dead"); put("dead_reason", "no_peers") }
        assertEquals("Stream   stopped: No peers for this release", DebugPanel().lines(read(noPeers, 0), 0, waiting, player)[1])
    }

    @Test
    fun aStreamTheCompanionNoLongerHasIsNotCalledNoAnswer() {
        val gone = read("""{"error":{"code":"unknown_stream","message":"Unknown stream"}}""", 0)
        assertEquals(StreamRead.Gone, gone)
        assertEquals(
            listOf("Start    30 s of 60 · file known after 21 s", "Stream   the RVAH Tor app no longer has this stream"),
            DebugPanel().lines(gone, 30_000, waiting, player),
        )
        assertEquals(StreamRead.NoAnswer, StreamRead.of(null, 0))
        assertEquals(StreamRead.NoAnswer, StreamRead.of(CompanionAnswer.Failed("DeadObjectException"), 0))
        assertEquals(StreamRead.NoAnswer, StreamRead.of(CompanionAnswer.Missing, 0))
        assertEquals(StreamRead.NoAnswer, StreamRead.of(CompanionAnswer.Json("not json"), 0))
    }

    private val ready get() = read(status(), 0)

    @Test
    fun theLinesAreShownOnceASecondWhileSwitchedOn() = runTest {
        val shown = mutableListOf<List<String>>()
        var asked = 0
        val job = backgroundScope.launch {
            watchStreamDetails({ asked += 1; ready }, { true }, { waiting }, { player }, { currentTime }, { shown += it })
        }
        advanceTimeBy(3_500)
        job.cancel()
        assertEquals(4, asked)
        assertEquals(4, shown.size)
        assertTrue(shown.all { it.size == 6 && it[1].startsWith("Stream   held") })
    }

    @Test
    fun aCompanionThatHangsIsNotAskedAgainUntilItHasAnswered() = runTest {
        val shown = mutableListOf<List<String>>()
        var asked = 0
        val hung = CompletableDeferred<StreamRead>()
        val job = backgroundScope.launch {
            watchStreamDetails(
                { asked += 1; if (asked == 1) hung.await() else ready },
                { true }, { waiting }, { player }, { currentTime }, { shown += it },
            )
        }
        advanceTimeBy(10_000)
        assertEquals("a call that hangs is not followed by more of them", 1, asked)
        assertTrue(shown.isNotEmpty())
        assertTrue(shown.all { it.last() == "Stream   no answer from the RVAH Tor app" })
        hung.complete(ready)
        advanceTimeBy(4_000)
        job.cancel()
        assertTrue(asked >= 2)
        assertTrue(shown.last()[1], shown.last()[1].startsWith("Stream   held"))
    }

    @Test
    fun switchedOffTheLinesGoAwayAndTheCompanionIsLeftAlone() = runTest {
        val shown = mutableListOf<List<String>>()
        var asked = 0
        var on = true
        val job = backgroundScope.launch {
            watchStreamDetails({ asked += 1; ready }, { on }, { waiting }, { player }, { currentTime }, { shown += it })
        }
        advanceTimeBy(1_500)
        on = false
        advanceTimeBy(5_000)
        job.cancel()
        assertEquals(2, asked)
        assertEquals(listOf(6, 6, 0), shown.map { it.size })
    }

    @Test
    fun onlyAStatusIsRead() {
        assertNotNull(StreamReading.parse(status(), 0))
        assertNull(StreamReading.parse("""{"error":{"code":"unknown_stream","message":"Unknown stream"}}""", 0))
        assertNull(StreamReading.parse("not json", 0))
        val reading = StreamReading.parse(status { put("file_bytes", JSONObject.NULL); put("bitrate_bps", JSONObject.NULL) }, 0)!!
        assertNull(reading.fileBytes)
        assertNull(reading.bitrateBps)
    }

    @Test
    fun smallPiecesAreGivenInKib() {
        val lines = DebugPanel().lines(read(status { put("piece_bytes", 262_144) }, 0), 0, waiting, player)
        assertTrue(lines[0], lines[0].contains("pieces 256 KiB"))
    }

    private class Memory : Flags {
        val kept = mutableMapOf<String, Boolean>()
        override fun get(name: String, otherwise: Boolean) = kept[name] ?: otherwise
        override fun set(name: String, value: Boolean) { kept[name] = value }
    }

    @Test
    fun theDisplayIsOnUntilSwitchedOffAndThatIsRemembered() {
        val flags = Memory()
        assertTrue(AppSettings(flags).streamDetails)
        AppSettings(flags).chooseStreamDetails(false)
        assertFalse(AppSettings(flags).streamDetails)
        AppSettings(flags).chooseStreamDetails(true)
        assertTrue(AppSettings(flags).streamDetails)
    }
}
