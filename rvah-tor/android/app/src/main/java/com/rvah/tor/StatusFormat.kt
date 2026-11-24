package com.rvah.tor
import org.json.JSONObject
object StatusFormat {
    const val LOW_STORAGE = "Low storage: playing with a small cache; expect more buffering and slower seeking"
    fun line(status: JSONObject): String {
        val line = when (status.optString("state")) {
            "ready" -> "Playing · ${status.optInt("tunnels")} tunnels · ${status.optLong("cache_bytes") / 1048576} of ${status.optLong("cache_cap_bytes") / 1048576} MiB cached"
            "dead" -> "Stopped · " + status.optString("dead_reason", "stalled").replace('_', ' ')
            else -> when (status.optString("stage")) {
                "buffering" -> "Buffering ${status.optDouble("buffered_s", 0.0).toInt()} s of ${status.optDouble("needed_s", 0.0).toInt()} s"
                "peers" -> "Starting · finding peers · ${status.optInt("peers_found")} found"
                "metadata" -> "Starting · getting file list"
                else -> "Starting · connecting Tor · ${status.optInt("tor_progress")}%"
            }
        }
        return if (status.optBoolean("low_storage")) "$line · $LOW_STORAGE" else line
    }
}
