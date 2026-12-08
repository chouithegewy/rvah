package com.rvah.tor
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test
class StatusFormatTest {
    @Test fun lines() {
        assertEquals("Starting · finding peers · 14 found", StatusFormat.line(JSONObject("""{"state":"starting","stage":"peers","peers_found":14}""")))
        assertEquals("Buffering 6 s of 10 s", StatusFormat.line(JSONObject("""{"state":"starting","stage":"buffering","buffered_s":6,"needed_s":10}""")))
        assertEquals("Playing · 6 tunnels · 212 of 256 MiB cached", StatusFormat.line(JSONObject("""{"state":"ready","tunnels":6,"cache_bytes":222298112,"cache_cap_bytes":268435456}""")))
        assertEquals("Stopped · no peers", StatusFormat.line(JSONObject("""{"state":"dead","dead_reason":"no_peers"}""")))
        assertEquals("Buffering 0 s of 0 s · Low storage: playing with a small cache; expect more buffering and slower seeking", StatusFormat.line(JSONObject("""{"state":"starting","stage":"buffering","low_storage":true}""")))
    }
}
