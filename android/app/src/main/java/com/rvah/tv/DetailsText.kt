package com.rvah.tv

/** "2026 · 1 h 31 min · Comedy, Animation", leaving out what is unknown. */
fun detailsLine(year: UShort?, runtimeSecs: UInt?, genres: List<String>): String {
    val runtime = runtimeSecs?.let { secs ->
        val minutes = (secs / 60u).toInt()
        when {
            minutes < 60 -> "$minutes min"
            minutes % 60 == 0 -> "${minutes / 60} h"
            else -> "${minutes / 60} h ${minutes % 60} min"
        }
    }
    val genreList = genres.takeIf { it.isNotEmpty() }?.joinToString(", ")
    return listOfNotNull(year?.toString(), runtime, genreList).joinToString(" · ")
}

/**
 * The ratings a card has room for, as source and value: the critics' score
 * of Rotten Tomatoes and its audience score, in that order, whichever there are.
 */
fun cardRatings(ratings: List<Pair<String, String>>): List<Pair<String, String>> =
    listOf("rotten_tomatoes", "rt_audience").mapNotNull { source -> ratings.firstOrNull { it.first == source } }

/**
 * The shape of a card's picture, as width over height: that of the picture
 * itself once it has been seen (wider than high: a still; else a poster),
 * and until then a guess from the item's kind, an episode's being a still.
 * A still cut to a poster's shape shows a strip of its middle, stretched.
 */
fun cardShape(kind: String?, picture: Pair<Int, Int>?): Float {
    val wide = picture?.takeIf { it.first > 0 && it.second > 0 }?.let { it.first > it.second } ?: (kind == "episode")
    return if (wide) 16f / 9f else 2f / 3f
}

/** How a rating's source is named on screen. */
fun ratingLabel(source: String): String = when (source) {
    "rotten_tomatoes" -> "Rotten Tomatoes"
    "rt_audience" -> "RT Audience"
    "imdb" -> "IMDb"
    "metacritic" -> "Metacritic"
    "letterboxd" -> "Letterboxd"
    "tmdb" -> "TMDB"
    else -> source
}

/** What "Find in …" searches for: the title's words, and its year when known. */
fun findQuery(title: String, year: UShort?): String =
    listOfNotNull(title, year?.toString()).joinToString(" ")
