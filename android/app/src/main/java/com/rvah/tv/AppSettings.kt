package com.rvah.tv

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** Yes-or-no choices the app keeps for itself, by name. */
internal interface Flags {
    fun get(name: String, otherwise: Boolean): Boolean

    fun set(name: String, value: Boolean)
}

/** [Flags] in the app's private preferences. */
internal class PreferenceFlags(context: Context) : Flags {
    private val preferences = context.applicationContext.getSharedPreferences("rvah_settings", Context.MODE_PRIVATE)

    override fun get(name: String, otherwise: Boolean) = preferences.getBoolean(name, otherwise)

    override fun set(name: String, value: Boolean) {
        preferences.edit().putBoolean(name, value).apply()
    }
}

/** The app's own settings; add-ons keep theirs. */
internal class AppSettings(private val flags: Flags) {
    /**
     * Begin the first source a list offers before Play is pressed, when the
     * companion app would stream it: it starts sooner, and now and then a
     * stream is begun that nobody watches. Off until the person switches it on.
     */
    var prepareAhead by mutableStateOf(flags.get(PREPARE_AHEAD, false))
        private set

    fun choosePrepareAhead(on: Boolean) {
        flags.set(PREPARE_AHEAD, on)
        prepareAhead = on
    }

    /**
     * Show what a stream of the companion app's is doing, over the player:
     * its start, what it holds, the rate coming in, the cache and every
     * circuit. On until the person switches it off.
     */
    var streamDetails by mutableStateOf(flags.get(STREAM_DETAILS, true))
        private set

    fun chooseStreamDetails(on: Boolean) {
        flags.set(STREAM_DETAILS, on)
        streamDetails = on
    }

    private companion object {
        const val PREPARE_AHEAD = "prepare_ahead"
        const val STREAM_DETAILS = "stream_details"
    }
}
