package com.rvah.tv

/**
 * A release a debug build was told to play at once, by the extras of the
 * intent that started or reached the activity (see `android/README.md`).
 * It plays through the first enabled `debrid` add-on, with no list behind
 * it, so that a start can be repeated and timed without a catalogue.
 */
data class DebugPlay(
    val infoHash: String,
    val name: String,
    val runtimeSecs: UInt? = null,
    val season: UInt? = null,
    val episode: UInt? = null,
    /** When it was asked for, on the clock the timing lines count from. */
    val requestedAtMs: Long = 0,
    /**
     * Every release named, the one to play first: with more than one there
     * is a list behind the player, and a release that cannot play gives way
     * to the next as it does from a sources list.
     */
    val infoHashes: List<String> = listOf(infoHash),
    /**
     * A name its progress is kept under. Requests with the same one are one
     * title: a later one goes on where an earlier stopped, and is asked
     * about as any title started before. Without it each request is a title
     * of its own, and none resumes where another stopped.
     */
    val title: String? = null,
) {
    /** The item its progress is kept under. */
    val titleItemId: String get() = title?.let { "debug:title:$it" } ?: "debug:$requestedAtMs"
}

/**
 * The release an intent asks for: null from a build that is not a debug
 * build, and unless `rvah.play_hash` is 40 hex digits, or several such
 * hashes with commas between them. [extra] reads one string extra.
 * `rvah.play_name`, `rvah.play_runtime_s`, `rvah.play_season`,
 * `rvah.play_episode` and `rvah.play_title` are optional, and ignored when
 * they do not read.
 */
internal fun debugPlayRequest(debug: Boolean, extra: (String) -> String?, nowMs: Long): DebugPlay? {
    if (!debug) return null
    val hashes = (extra("rvah.play_hash") ?: return null).split(',').map { it.trim().lowercase() }
    if (hashes.any { hash -> hash.length != 40 || !hash.all { it in '0'..'9' || it in 'a'..'f' } }) return null
    fun number(key: String) = extra(key)?.trim()?.toUIntOrNull()
    return DebugPlay(
        infoHash = hashes.first(),
        infoHashes = hashes.distinct(),
        name = extra("rvah.play_name")?.trim()?.takeIf { it.isNotEmpty() } ?: "release",
        runtimeSecs = number("rvah.play_runtime_s"),
        season = number("rvah.play_season"),
        episode = number("rvah.play_episode"),
        requestedAtMs = nowMs,
        title = extra("rvah.play_title")?.trim()?.takeIf { it.isNotEmpty() },
    )
}
