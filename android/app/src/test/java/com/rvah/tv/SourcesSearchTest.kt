package com.rvah.tv

import java.lang.reflect.Proxy
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.rvah_android.AndroidCoreException
import uniffi.rvah_android.AndroidCoreInterface
import uniffi.rvah_android.ReleaseRecord
import uniffi.rvah_android.ReleasesListener
import uniffi.rvah_android.SourceQuery

class SourcesSearchTest {
    private fun release(n: Int) = ReleaseRecord("Film.$n", n.toString().padStart(40, '0'), null, null, null, emptyList())

    private fun state() =
        SourcesState(SourcesTarget("tmdb", "movie:1", "Film", SourceQuery(null, "Film", null, null, null)))

    /** A core whose search runs [search] with the listener; anything else but refusals fails the test. */
    private fun core(search: (ReleasesListener) -> List<ReleaseRecord>): Pair<AndroidCoreInterface, () -> Int> {
        var searches = 0
        val nothingElse = Proxy.newProxyInstance(javaClass.classLoader, arrayOf(AndroidCoreInterface::class.java)) { _, method, _ ->
            error("unexpected call ${method.name}")
        } as AndroidCoreInterface
        val core = object : AndroidCoreInterface by nothingElse {
            override fun refusedReleases(debridId: String): Map<String, String> = emptyMap()
            override fun sourcesAsFound(addonId: String, query: SourceQuery, listener: ReleasesListener): List<ReleaseRecord> {
                searches++
                return search(listener)
            }
        }
        return core to { searches }
    }

    /** Runs the search here and now, posting changes straight through. */
    private fun SourcesState.searchNow(core: AndroidCoreInterface) =
        search(core, "prowlarr", "rd", post = { it() }, start = { it() })

    @Test fun releasesFoundEarlyShowWhileTheSearchGoesOnThenTheAnswerReplacesThem() {
        val state = state()
        var seenEarly: List<String>? = null
        val (core, _) = core { listener ->
            listener.found(listOf(release(1)))
            seenEarly = state.releases?.map { it.name }
            assertTrue(state.searching)
            listOf(release(2), release(1))
        }
        state.searchNow(core)
        assertEquals(listOf("Film.1"), seenEarly)
        assertEquals(listOf("Film.2", "Film.1"), state.releases!!.map { it.name })
        assertFalse(state.searching)
        assertNull(state.failure)
    }

    @Test fun aSearchThatFailsAfterFindingSomeKeepsThem() {
        val state = state()
        val (core, _) = core { listener ->
            listener.found(listOf(release(1)))
            throw AndroidCoreException.Unavailable("indexer timed out", false)
        }
        state.searchNow(core)
        assertEquals(listOf("Film.1"), state.releases!!.map { it.name })
        assertNotNull(state.failure)
        assertFalse(state.searching)
    }

    @Test fun aStateSearchesOnce() {
        val state = state()
        val (core, searches) = core { listOf(release(1)) }
        state.searchNow(core)
        state.searchNow(core)
        assertEquals(1, searches())
    }

    @Test fun theFocusedReleaseKeepsFocusAsTheListGrows() {
        val state = state()
        val (core, _) = core { listener ->
            listener.found(listOf(release(1), release(3)))
            state.focused = release(3).infoHash
            listOf(release(2), release(1), release(3))
        }
        state.searchNow(core)
        assertEquals(2, state.focusIndex)
    }
}
