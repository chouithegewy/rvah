package com.rvah.tor

import org.junit.Assert.*
import org.junit.Test
import java.io.EOFException

class ProxyReadsTest {
    @Test fun pieceBoundaryShortReadsFillTheRequestedProxyBuffer() {
        val source = ByteArray(31) { it.toByte() }
        val output = ByteArray(31)
        var position = 0
        val count = fillProxyRead(output.size, output) { requested ->
            val size = minOf(requested, 3, source.size - position)
            source.copyOfRange(position, position + size).also { position += size }
        }
        assertEquals(source.size, count)
        assertArrayEquals(source, output)
    }
    @Test fun zeroLengthReadDoesNotTouchTheNativeReader() {
        assertEquals(0, fillProxyRead(0, ByteArray(0)) { error("unexpected read") })
    }
    @Test(expected = EOFException::class) fun earlyNativeEofIsAnError() {
        fillProxyRead(8, ByteArray(8)) { ByteArray(0) }
    }
}
