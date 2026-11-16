package com.rvah.tv

import androidx.media3.common.C
import androidx.media3.common.TrackSelectionParameters

/** The viewer's language for audio and subtitles. */
const val PREFERRED_LANGUAGE = "en"

/**
 * English audio when the file has it; otherwise the track the file marks as
 * default, which is normally the original language. English subtitles are
 * on by default, full ones ahead of forced (signs-only) ones.
 */
fun TrackSelectionParameters.withLanguageDefaults(): TrackSelectionParameters =
    buildUpon()
        .setPreferredAudioLanguage(PREFERRED_LANGUAGE)
        .setPreferredTextLanguage(PREFERRED_LANGUAGE)
        .build()

/**
 * The language defaults again: no track picked by hand, subtitles back on,
 * and sound on unless the video is to play [silent] (no audio track at all,
 * so nothing reaches the speakers, passed-through surround included).
 */
fun TrackSelectionParameters.forNewVideo(silent: Boolean = false): TrackSelectionParameters =
    buildUpon()
        .clearOverrides()
        .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
        .setTrackTypeDisabled(C.TRACK_TYPE_AUDIO, silent)
        .build()

/**
 * Debug builds only: videos play without sound, for testing on a TV
 * someone is near. Set from MainActivity's `rvah.silent` launch extra
 * (`adb shell am start -n com.rvah.tv.debug/com.rvah.tv.MainActivity --ez rvah.silent true`);
 * any launch without it turns sound back on.
 */
object DebugSilence {
    @Volatile var on = false
}
