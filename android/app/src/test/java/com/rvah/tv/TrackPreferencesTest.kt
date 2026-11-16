package com.rvah.tv

import androidx.media3.common.C
import androidx.media3.common.TrackSelectionParameters
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TrackPreferencesTest {
    private val defaults = TrackSelectionParameters.DEFAULT_WITHOUT_CONTEXT

    @Test fun aSilentVideoPlaysNoAudioTrackAtAll() {
        val silent = defaults.forNewVideo(silent = true)
        assertTrue(C.TRACK_TYPE_AUDIO in silent.disabledTrackTypes)
        // Subtitles still come back on.
        assertFalse(C.TRACK_TYPE_TEXT in silent.disabledTrackTypes)
    }

    @Test fun theNextVideoHasItsSoundBack() {
        val next = defaults.forNewVideo(silent = true).forNewVideo()
        assertFalse(C.TRACK_TYPE_AUDIO in next.disabledTrackTypes)
    }
}
