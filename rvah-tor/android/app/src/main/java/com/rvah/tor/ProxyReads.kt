package com.rvah.tor

import java.io.EOFException
import java.io.IOException

/** Fill the kernel's entire request. The caller clips it to the known EOF. */
internal fun fillProxyRead(requested: Int, data: ByteArray, read: (Int) -> ByteArray): Int {
    require(requested in 0..data.size)
    var filled = 0
    while (filled < requested) {
        val remaining = requested - filled
        val bytes = read(remaining)
        if (bytes.isEmpty()) throw EOFException("Stream ended before the requested data")
        if (bytes.size > remaining) throw IOException("Stream exceeded the requested read")
        bytes.copyInto(data, filled)
        filled += bytes.size
    }
    return filled
}
