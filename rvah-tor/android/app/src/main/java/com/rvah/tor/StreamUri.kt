package com.rvah.tor
import java.net.URI
/** Strict path identity; malformed/negative offsets intentionally mean the file start. */
data class StreamUri(val id: String, val offset: Long) {
    companion object {
        fun parse(text: String): StreamUri {
            val uri = try { URI(text) } catch (_: Exception) { throw IllegalArgumentException("Invalid stream URI") }
            require(uri.scheme == "content" && uri.rawAuthority == "com.rvah.tor.stream" && uri.fragment == null) { "Invalid stream URI" }
            val match = Regex("/stream/([0-9a-f]{16})").matchEntire(uri.rawPath ?: "") ?: throw IllegalArgumentException("Invalid stream identity")
            val offsets = uri.rawQuery.orEmpty().split('&').filter { it.substringBefore('=') == "offset" }
            val offset = if (offsets.size == 1) offsets[0].substringAfter('=', "").toLongOrNull()?.coerceAtLeast(0) ?: 0 else 0
            return StreamUri(match.groupValues[1], offset)
        }
    }
}
