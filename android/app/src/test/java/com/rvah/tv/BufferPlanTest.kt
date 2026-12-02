package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class BufferPlanTest {
    private val mib = 1024L * 1024
    private val gib = 1024 * mib

    @Test fun largeHeapTvGetsTheFullBudget() {
        // Typical 2 GB TV with largeHeap: 512 MB heap.
        val plan = bufferPlan(maxHeapBytes = 512 * mib, totalRamBytes = 2 * gib, lowRamDevice = false)
        assertEquals(256 * mib, plan.targetBytes.toLong())
        assertEquals(120_000, plan.maxBufferMs)
    }

    @Test fun budgetIsHalfTheHeapAtMost() {
        val plan = bufferPlan(maxHeapBytes = 192 * mib, totalRamBytes = 2 * gib, lowRamDevice = false)
        assertEquals(96 * mib, plan.targetBytes.toLong())
    }

    @Test fun budgetIsAnEighthOfRamAtMost() {
        val plan = bufferPlan(maxHeapBytes = 512 * mib, totalRamBytes = 3 * gib / 2, lowRamDevice = false)
        assertEquals(192 * mib, plan.targetBytes.toLong())
    }

    @Test fun lowRamDevicesStaySmall() {
        val plan = bufferPlan(maxHeapBytes = 256 * mib, totalRamBytes = 1 * gib, lowRamDevice = true)
        assertEquals(64 * mib, plan.targetBytes.toLong())
    }

    @Test fun durationsSatisfyDefaultLoadControl() {
        // DefaultLoadControl.Builder rejects anything else.
        for (heap in listOf(64 * mib, 192 * mib, 512 * mib, 2 * gib)) {
            for (lowRam in listOf(true, false)) {
                val plan = bufferPlan(heap, 4 * gib, lowRam)
                assertTrue(plan.startMs <= plan.minBufferMs)
                assertTrue(plan.restartMs <= plan.minBufferMs)
                assertTrue(plan.minBufferMs <= plan.maxBufferMs)
                assertTrue(plan.targetBytes in (16 * mib).toInt()..(256 * mib).toInt())
            }
        }
    }

    @Test fun aCompanionStreamGetsAQuarterOfTheBudget() {
        // The companion keeps the read-ahead on disk, and is itself in memory.
        assertEquals(64 * mib, bufferPlan(512 * mib, 2 * gib, lowRamDevice = false).companionBytes.toLong())
        assertEquals(24 * mib, bufferPlan(192 * mib, 2 * gib, lowRamDevice = false).companionBytes.toLong())
        // Never under the smallest budget there is.
        assertEquals(16 * mib, bufferPlan(256 * mib, 1 * gib, lowRamDevice = true).companionBytes.toLong())
        assertEquals(16 * mib, bufferPlan(48 * mib, 1 * gib, lowRamDevice = false).companionBytes.toLong())
    }

    @Test fun theBudgetGoesByWhereTheStreamComesFrom() {
        val plan = bufferPlan(512 * mib, 2 * gib, lowRamDevice = false)
        assertEquals(plan.companionBytes, plan.bytesFor("content://com.rvah.tor.stream/stream/0123456789abcdef"))
        assertEquals(plan.targetBytes, plan.bytesFor("https://cdn.example/film.mkv"))
        // Another app's provider is not the companion.
        assertEquals(plan.targetBytes, plan.bytesFor("content://com.example.other/stream/0123456789abcdef"))
        assertEquals(plan.targetBytes, plan.bytesFor(null))
    }

    @Test fun debugLineShowsSecondsAheadAndBudget() {
        val plan = bufferPlan(512 * mib, 2 * gib, lowRamDevice = false)
        assertEquals("Buffered 42 s ahead · budget 256 MiB", bufferLine(42_400, plan.targetBytes))
        assertEquals("Buffered 3 s ahead · budget 64 MiB", bufferLine(3_900, plan.companionBytes))
        // Stalls are named once there was one.
        assertEquals(
            "Buffered 3 s ahead · budget 64 MiB · 2 stalls, 5.0 s",
            bufferLine(3_900, plan.companionBytes, stalls = 2, stalledMs = 5_000),
        )
        assertEquals(
            "Buffered 0 s ahead · budget 64 MiB · 1 stall, 25.0 s",
            bufferLine(0, plan.companionBytes, stalls = 1, stalledMs = 25_000),
        )
    }
}
