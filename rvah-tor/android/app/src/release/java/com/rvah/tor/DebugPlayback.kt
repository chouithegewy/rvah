package com.rvah.tor
import android.app.Activity
import android.content.Intent
import android.widget.LinearLayout
import org.json.JSONObject
/** Release builds have no test input, intent controls or player dependency. */
class DebugPlayback(activity: Activity, body: LinearLayout) {
    fun accept(intent: Intent) {}
    fun status(status: JSONObject?) {}
    fun close() {}
}
