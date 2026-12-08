package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The parts of the companion's data source that need no device. */
class CompanionDataSourceTest {
    private val stream = "content://com.rvah.tor.stream/stream/0123456789abcdef"

    @Test fun onlyACompanionStreamIsRoutedToItsDataSource() {
        assertTrue(isCompanionStream(stream))
        for (other in listOf(
            "https://cdn.example/film.mp4",
            "content://com.example.other/stream/0123456789abcdef",
            "content://com.rvah.tor.stream/status/0123456789abcdef",
            "content://com.rvah.tor.stream/stream/0123456789ABCDEF",
            "content://com.rvah.tor.stream/stream/0123456789abcde",
            "content://com.rvah.tor.stream/stream/0123456789abcdef/more",
            "content://com.rvah.tor.stream/stream/0123456789abcdef?offset=5",
            "file:///stream/0123456789abcdef",
            "",
        )) {
            assertFalse(other, isCompanionStream(other))
        }
    }

    @Test fun theBytesToReadFollowThePositionAndTheLength() {
        // To the end of the file.
        assertEquals(1_000L, bytesToRead(fileBytes = 1_000, position = 0, wanted = -1))
        assertEquals(400L, bytesToRead(fileBytes = 1_000, position = 600, wanted = -1))
        // A bounded read, which the end of the file cuts short.
        assertEquals(100L, bytesToRead(fileBytes = 1_000, position = 600, wanted = 100))
        assertEquals(400L, bytesToRead(fileBytes = 1_000, position = 600, wanted = 5_000))
        // At the end there is nothing left; past it there is no such place.
        assertEquals(0L, bytesToRead(fileBytes = 1_000, position = 1_000, wanted = -1))
        assertNull(bytesToRead(fileBytes = 1_000, position = 1_001, wanted = -1))
        assertNull(bytesToRead(fileBytes = 1_000, position = -1, wanted = -1))
    }
}
