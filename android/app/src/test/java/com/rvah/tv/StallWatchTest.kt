package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class StallWatchTest {
    private val mib = 1024L * 1024

    private fun snapshot(
        lowMemory: Boolean = false,
        companion: CompanionRead? = null,
        fromCompanion: Boolean = companion != null,
    ) = StallSnapshot(
        positionMs = 515_328,
        heapUsedBytes = 78 * mib,
        heapMaxBytes = 512 * mib,
        freeRamBytes = 210 * mib,
        lowMemory = lowMemory,
        fromCompanion = fromCompanion,
        companion = companion,
    )

    private fun read(heldS: Float) =
        CompanionRead(heldS = heldS, urgency = "starving", peersLive = 32, tunnels = 32, lowStorage = false)

    @Test fun bufferingBeforeTheVideoStartedIsNotAStall() {
        val watch = StallWatch()
        assertFalse(watch.buffering(nowMs = 1_000))
        assertNull(watch.ready(nowMs = 9_000))
        assertEquals(0, watch.count)
    }

    @Test fun bufferingAfterItStartedIsAStallUntilItIsReadyAgain() {
        val watch = StallWatch()
        watch.buffering(1_000)
        watch.ready(9_000)
        assertTrue(watch.buffering(60_000))
        assertEquals(1, watch.count)
        assertEquals(4_200L, watch.ready(64_200))
        assertTrue(watch.buffering(100_000))
        assertEquals(800L, watch.ready(100_800))
        assertEquals(2, watch.count)
        assertEquals(5_000L, watch.totalMs)
        // Ready twice over ends nothing a second time.
        assertNull(watch.ready(100_900))
    }

    @Test fun aStallThatNeverEndsIsCountedAndItsTimeRuns() {
        val watch = StallWatch()
        watch.buffering(1_000)
        watch.ready(9_000)
        assertTrue(watch.buffering(60_000))
        assertEquals(1, watch.count)
        assertEquals(0L, watch.totalMs)
        // What the screen shows while it lasts.
        assertEquals(25_000L, watch.stalledMs(nowMs = 85_000))
        // Told again that it buffers, it is still the same stall.
        assertFalse(watch.buffering(70_000))
        assertEquals(1, watch.count)
        assertEquals(30_000L, watch.ready(90_000))
        assertEquals(30_000L, watch.stalledMs(nowMs = 95_000))
    }

    @Test fun bufferingAfterASeekIsNotAStall() {
        val watch = StallWatch()
        watch.buffering(1_000)
        watch.ready(9_000)
        watch.seeked()
        assertFalse(watch.buffering(20_000))
        assertNull(watch.ready(22_000))
        // The next one is.
        assertTrue(watch.buffering(60_000))
        assertEquals(1, watch.count)
    }

    @Test fun aSeekThatNeededNoBufferingExcusesNothingLater() {
        val watch = StallWatch()
        watch.buffering(1_000)
        watch.ready(9_000)
        // The seek landed inside what was buffered: the player stayed ready.
        watch.seeked()
        watch.ready(9_500)
        assertTrue(watch.buffering(60_000))
    }

    @Test fun theCauseIsReadFromTheCompanionAndTheDevice() {
        // The companion holds nothing at the place the player reads: Tor or the peers do not keep up.
        assertEquals(StallCause.Swarm, stallCause(snapshot(companion = read(heldS = 0.2f))))
        assertEquals(StallCause.Swarm, stallCause(snapshot(lowMemory = true, companion = read(heldS = 0.2f))))
        // The companion holds the video, yet the player ran dry: the way between them is slow.
        assertEquals(StallCause.Reading, stallCause(snapshot(companion = read(heldS = 31f))))
        // ... and the device says it is short of memory.
        assertEquals(StallCause.Memory, stallCause(snapshot(lowMemory = true, companion = read(heldS = 31f))))
        // The companion's stream, and the companion gave no answer: it is gone, or hangs.
        assertEquals(StallCause.NoAnswer, stallCause(snapshot(fromCompanion = true)))
        assertEquals(StallCause.NoAnswer, stallCause(snapshot(lowMemory = true, fromCompanion = true)))
        // Not the companion's stream.
        assertEquals(StallCause.Source, stallCause(snapshot()))
        assertEquals(StallCause.Memory, stallCause(snapshot(lowMemory = true)))
    }

    @Test fun theCompanionsAnswerIsReadForWhatAStallNeeds() {
        // What is held from the reader's place on is `buffered_s`; `read_ahead_s` is only how far the companion means to read.
        val json = """{"state":"ready","buffered_s":2.5,"read_ahead_s":30.5,"urgency":"short","peers_live":32,"tunnels":31,"low_storage":true}"""
        assertEquals(CompanionRead(2.5f, "short", 32, 31, lowStorage = true), CompanionRead.parse(json))
        // A status that does not say what is held says nothing here.
        assertNull(CompanionRead.parse("""{"state":"ready","read_ahead_s":30.5}"""))
        assertNull(CompanionRead.parse("""{"error":"no such stream"}"""))
        assertNull(CompanionRead.parse("not json"))
    }

    @Test fun aStallSaysWhereTheAddressesStandWhenTheCompanionSays() {
        val json = """{"state":"ready","buffered_s":0.0,"urgency":"starving","peers_live":2,"tunnels":32,"low_storage":false,""" +
            """"peers_queued":0,"peers_connecting":5,"peers_failed":67,"peers_unchoked":1,"peers_seeding":2}"""
        val companion = CompanionRead.parse(json)!!
        assertEquals(PeerStanding(queued = 0, connecting = 5, failed = 67, unchoked = 1, seeding = 2), companion.standing)
        assertEquals(
            "stall 2 at 8:35 began: swarm · companion holds 0.0 s, starving, 2 peers (1 choking), 5 dialling, 0 queued, 67 failed, " +
                "32 tunnels · heap 78 of 512 MiB · free 210 MiB",
            stallBegan(2, snapshot(companion = companion)),
        )
        // A companion from before these counts says nothing of them, and the line is as it was.
        assertNull(CompanionRead.parse("""{"state":"ready","buffered_s":2.5,"urgency":"short","peers_live":32,"tunnels":31}""")!!.standing)
    }

    @Test fun aStallReadsAsOneLine() {
        assertEquals(
            "stall 2 at 8:35 began: swarm · companion holds 0.2 s, starving, 32 peers, 32 tunnels · heap 78 of 512 MiB · free 210 MiB",
            stallBegan(2, snapshot(companion = read(heldS = 0.2f))),
        )
        assertEquals(
            "stall 3 at 8:35 began: memory · companion holds 31.0 s, starving, 32 peers, 32 tunnels · heap 78 of 512 MiB · free 210 MiB, low",
            stallBegan(3, snapshot(lowMemory = true, companion = read(heldS = 31f))),
        )
        assertEquals(
            "stall 4 at 8:35 began: no answer from the companion · heap 78 of 512 MiB · free 210 MiB",
            stallBegan(4, snapshot(fromCompanion = true)),
        )
        assertEquals(
            "stall 1 at 8:35 began: source · heap 78 of 512 MiB · free 210 MiB",
            stallBegan(1, snapshot()),
        )
        assertEquals("stall 2 ended after 4.2 s · 2 stalls, 5.0 s in all", stallEnded(2, lastedMs = 4_200, count = 2, totalMs = 5_000))
        assertEquals("stall 1 ended after 0.8 s · 1 stall, 0.8 s in all", stallEnded(1, lastedMs = 800, count = 1, totalMs = 800))
    }

    @Test fun aPositionReadsAsAClock() {
        assertEquals("0:05", clock(5_999))
        assertEquals("8:35", clock(515_328))
        assertEquals("1:02:03", clock(3_723_000))
    }
}
