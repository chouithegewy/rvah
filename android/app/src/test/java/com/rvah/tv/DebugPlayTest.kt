package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** A debug build can be told by an intent to play a release; nothing else can. */
class DebugPlayTest {
    private val hash = "0123456789abcdef0123456789abcdef01234567"

    private fun request(debug: Boolean = true, vararg extras: Pair<String, String>) =
        debugPlayRequest(debug, extras.toMap()::get, nowMs = 42)

    @Test fun aReleaseBuildNeverPlaysFromAnIntent() {
        assertNull(request(false, "rvah.play_hash" to hash, "rvah.play_name" to "Film"))
        assertEquals(hash, request(true, "rvah.play_hash" to hash)?.infoHash)
    }

    @Test fun aHashThatIsNotFortyHexDigitsIsIgnored() {
        for (bad in listOf("", "xyz", hash.dropLast(1), hash + "0", "g" + hash.drop(1), " ")) {
            assertNull(bad, request(true, "rvah.play_hash" to bad))
        }
        assertNull(request(true, "rvah.play_name" to "Film"))
        // Any case, and the space a shell may leave around it.
        assertEquals(hash, request(true, "rvah.play_hash" to " ${hash.uppercase()} ")?.infoHash)
    }

    @Test fun severalHashesAreAListWithTheFirstOneChosen() {
        val second = "f".repeat(40)
        val listed = request(true, "rvah.play_hash" to "$hash, ${second.uppercase()},$hash")!!
        assertEquals(hash, listed.infoHash)
        // Each once, in the order given: the releases behind the one chosen.
        assertEquals(listOf(hash, second), listed.infoHashes)
        assertEquals(listOf(hash), request(true, "rvah.play_hash" to hash)!!.infoHashes)
        // One that is no hash spoils the request: a list is not guessed at.
        assertNull(request(true, "rvah.play_hash" to "$hash,xyz"))
        assertNull(request(true, "rvah.play_hash" to "$hash,"))
    }

    @Test fun theOptionalPartsAreReadWhenTheyAreNumbers() {
        val bare = request(true, "rvah.play_hash" to hash)!!
        assertEquals(DebugPlay(hash, "release", null, null, null, 42), bare)
        val full = request(
            true,
            "rvah.play_hash" to hash,
            "rvah.play_name" to "Show.S01E02.1080p",
            "rvah.play_runtime_s" to "2700",
            "rvah.play_season" to "1",
            "rvah.play_episode" to "2",
        )!!
        assertEquals(DebugPlay(hash, "Show.S01E02.1080p", 2700u, 1u, 2u, 42), full)
        val odd = request(true, "rvah.play_hash" to hash, "rvah.play_name" to " ", "rvah.play_runtime_s" to "long", "rvah.play_season" to "-1")!!
        assertEquals(DebugPlay(hash, "release", null, null, null, 42), odd)
    }

    @Test fun aTitleKeepsRequestsUnderOneTitleSoThatALaterOneGoesOnWhereAnEarlierStopped() {
        // Without one, each request is a title of its own and none resumes.
        val bare = request(true, "rvah.play_hash" to hash)!!
        assertNull(bare.title)
        assertEquals("debug:42", bare.titleItemId)
        val named = request(true, "rvah.play_hash" to hash, "rvah.play_title" to " sintel ")!!
        assertEquals("sintel", named.title)
        assertEquals("debug:title:sintel", named.titleItemId)
        assertNull(request(true, "rvah.play_hash" to hash, "rvah.play_title" to "  ")!!.title)
    }
}
