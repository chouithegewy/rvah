package com.rvah.tor
import org.junit.Assert.*
import org.junit.Test
class StreamUriTest {
    @Test fun offsetAndIdentity() {
        val id = "00112233aabbccdd"
        assertEquals(StreamUri(id, 1048576), StreamUri.parse("content://com.rvah.tor.stream/stream/$id?offset=1048576"))
        assertEquals(0L, StreamUri.parse("content://com.rvah.tor.stream/stream/$id").offset)
        assertEquals(0L, StreamUri.parse("content://com.rvah.tor.stream/stream/$id?offset=-1").offset)
        for (uri in listOf("content://com.rvah.tor.stream/stream/ab12", "content://wrong/stream/$id", "content://com.rvah.tor.stream/stream/$id/extra")) {
            assertThrows(IllegalArgumentException::class.java) { StreamUri.parse(uri) }
        }
    }
}
