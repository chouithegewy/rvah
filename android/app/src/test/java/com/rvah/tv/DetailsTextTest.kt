package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Test

class DetailsTextTest {
    @Test fun factsLineJoinsWhatIsKnown() {
        assertEquals(
            "2026 · 1 h 31 min · Comedy, Animation",
            detailsLine(2026u, 91u * 60u, listOf("Comedy", "Animation")),
        )
        assertEquals("2026 · 45 min", detailsLine(2026u, 45u * 60u, emptyList()))
        assertEquals("2 h", detailsLine(null, 120u * 60u, emptyList()))
        assertEquals("", detailsLine(null, null, emptyList()))
    }

    @Test fun ratingSourcesHaveNames() {
        assertEquals("Rotten Tomatoes", ratingLabel("rotten_tomatoes"))
        assertEquals("RT Audience", ratingLabel("rt_audience"))
        assertEquals("IMDb", ratingLabel("imdb"))
        assertEquals("TMDB", ratingLabel("tmdb"))
        assertEquals("someone_new", ratingLabel("someone_new"))
    }

    @Test fun findingATitleSearchesItsWordsAndYear() {
        assertEquals("Coyote vs. Acme 2026", findQuery("Coyote vs. Acme", 2026u))
        assertEquals("Coyote vs. Acme", findQuery("Coyote vs. Acme", null))
    }

    @Test
    fun every_rating_source_with_a_name_has_an_icon_and_an_unknown_one_keeps_its_word() {
        // The page shows the icon in place of the word; a source nobody drew
        // an icon for still says who it is.
        for (source in listOf("rotten_tomatoes", "rt_audience", "imdb", "metacritic", "letterboxd", "tmdb")) {
            org.junit.Assert.assertNotNull(source, ratingIcon(source))
        }
        org.junit.Assert.assertNull(ratingIcon("someone_new"))
    }

    @Test
    fun a_card_shows_the_critics_and_the_audience_scores_of_rotten_tomatoes_in_that_order() {
        val ratings = listOf("imdb" to "7.8/10", "rt_audience" to "88%", "rotten_tomatoes" to "93%")
        assertEquals(listOf("rotten_tomatoes" to "93%", "rt_audience" to "88%"), cardRatings(ratings))
        assertEquals(listOf("rt_audience" to "88%"), cardRatings(listOf("rt_audience" to "88%")))
        assertEquals(emptyList<Pair<String, String>>(), cardRatings(listOf("imdb" to "7.8/10")))
    }

    @Test
    fun a_card_takes_the_shape_of_its_picture_and_guesses_it_from_the_kind_until_it_is_seen() {
        // An episode's picture is a still, wider than high. Cut to a poster's
        // shape it showed a strip of its middle, stretched more than three
        // times: that is what looked pixelated.
        assertEquals(16f / 9f, cardShape("episode", null))
        assertEquals(2f / 3f, cardShape("movie", null))
        assertEquals(2f / 3f, cardShape("series", null))
        assertEquals(2f / 3f, cardShape(null, null))
        // Once the picture is in, its own shape decides, whatever the kind.
        assertEquals(2f / 3f, cardShape("episode", 500 to 750))
        assertEquals(16f / 9f, cardShape("movie", 500 to 281))
        assertEquals(2f / 3f, cardShape("movie", 400 to 400))
        // A picture without a size says nothing: the kind still decides.
        assertEquals(16f / 9f, cardShape("episode", 0 to 0))
        assertEquals(2f / 3f, cardShape("movie", 0 to 0))
    }
}
