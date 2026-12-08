package com.rvah.tv

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import uniffi.rvah_android.CompanionAnswer

class DiallingNotesTest {
    /** A stream that plays on one peer of 64 addresses, with [change] laid over it. */
    private fun status(change: JSONObject.() -> Unit = {}): String = JSONObject()
        .put("state", "ready").put("file_bytes", 1_700_000_000L).put("peers_found", 64).put("peers_live", 1)
        .put("peers_queued", 0).put("peers_connecting", 2).put("peers_failed", 61).put("peers_unchoked", 1).put("peers_seeding", 1)
        .put("dials", 130).put("dial_streams", 5).put("dial_answers", 1).put("dial_encrypted", 1)
        .put("tor_dials", JSONObject().put("Opened", 9).put("ExitTimeout", 150).put("RemoteConnectionRefused", 40))
        .apply(change).toString()

    private class Fake(var json: String?) : CompanionChannel {
        val calls = mutableListOf<String>()

        override fun call(method: String, arg: String): CompanionAnswer {
            calls += "$method $arg"
            return json?.takeIf { method == "status" }?.let { CompanionAnswer.Json(it) } ?: CompanionAnswer.Json("{}")
        }

        override fun takeTrouble(): String? = "busy"
    }

    @Test fun theFiguresOfAStreamAreOneLine() {
        assertEquals(
            "dials: 64 known · 1 connected, 2 dialling, 0 queued, 61 failed · 130 dials, 5 opened, 1 answered (1 encrypted) · " +
                "Tor: ExitTimeout 150, RemoteConnectionRefused 40, Opened 9",
            diallingLine(status()),
        )
        // Before the file is known the engine counts no dials of its own: only what Tor made of them.
        assertEquals(
            "dials: 100 known · Tor: ExitTimeout 80, Opened 12",
            diallingLine(
                JSONObject().put("state", "starting").put("stage", "peers").put("peers_found", 100)
                    .put("tor_dials", JSONObject().put("Opened", 12).put("ExitTimeout", 80)).toString(),
            ),
        )
        // A companion from before the encrypted handshake does not say how many were.
        assertEquals(
            "dials: 64 known · 1 connected, 2 dialling, 0 queued, 61 failed · 130 dials, 5 opened, 1 answered",
            diallingLine(status { remove("dial_encrypted"); remove("tor_dials"); put("tor_dials", JSONObject()) }),
        )
        // A companion from before these figures, and what is not a status.
        assertNull(diallingLine("""{"state":"ready","peers_found":64,"peers_live":1}"""))
        assertNull(diallingLine("""{"error":"no such stream"}"""))
        assertNull(diallingLine("not json"))
    }

    @Test fun aLineIsNotedAtMostEveryTenSecondsAndOnlyWhenItChanged() {
        var now = 0L
        val notes = mutableListOf<String>()
        val fake = Fake(status())
        val channel = DiallingNotes(fake, { now }) { notes += it }
        channel.call("status", "s1")
        assertEquals(1, notes.size)
        // Changed, but too soon.
        now = 4_000
        fake.json = status { put("peers_failed", 62) }
        channel.call("status", "s1")
        assertEquals(1, notes.size)
        // Ten seconds on: said.
        now = 10_000
        channel.call("status", "s1")
        assertEquals(2, notes.size)
        assertEquals(true, notes[1].contains("62 failed"))
        // Unchanged: not said again, however long.
        now = 60_000
        channel.call("status", "s1")
        assertEquals(2, notes.size)
        // Every call goes through as it is, and so does the other question.
        assertEquals(listOf("status s1", "status s1", "status s1", "status s1"), fake.calls)
        assertEquals("busy", channel.takeTrouble())
    }

    @Test fun aStreamThatIsStoppedLeavesItsLastFigures() {
        var now = 0L
        val notes = mutableListOf<String>()
        val fake = Fake(status())
        val channel = DiallingNotes(fake, { now }) { notes += it }
        channel.call("status", "s1")
        now = 3_000
        fake.json = status { put("peers_failed", 63); put("peers_connecting", 0) }
        channel.call("status", "s1")
        assertEquals(1, notes.size)
        // A release given up is stopped: what it stood at is said then.
        channel.call("stop", "s1")
        assertEquals(2, notes.size)
        assertEquals(true, notes[1].startsWith("dials at the stop: 64 known · 1 connected, 0 dialling, 0 queued, 63 failed"))
        // Stopped again, or another stream stopped: nothing more.
        channel.call("stop", "s1")
        channel.call("stop", "s2")
        assertEquals(2, notes.size)
        // The next stream starts its own count of time.
        now = 4_000
        channel.call("status", "s2")
        assertEquals(3, notes.size)
    }
}
