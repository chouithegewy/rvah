package com.rvah.tv

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ResumeChoiceTest {
    @Test
    fun a_title_left_a_minute_in_or_later_offers_to_go_on_from_there() {
        assertEquals("Resume from 1:00", resumeOffer(60_000))
        assertEquals("Resume from 12:34", resumeOffer(754_500))
        assertEquals("Resume from 1:02:03", resumeOffer(3_723_000))
    }

    @Test
    fun a_title_never_started_or_barely_started_asks_nothing() {
        assertNull(resumeOffer(0))
        assertNull(resumeOffer(59_999))
        assertNull(resumeOffer(-5))
    }

    @Test
    fun playback_starts_where_it_was_left_unless_the_beginning_was_chosen() {
        assertEquals(754_500, startPositionMs(savedMs = 754_500, fromStart = false, lostAtMs = null))
        assertEquals(0, startPositionMs(savedMs = 754_500, fromStart = true, lostAtMs = null))
        assertEquals(0, startPositionMs(savedMs = 0, fromStart = false, lostAtMs = null))
    }

    @Test
    fun a_stream_lost_while_playing_goes_on_where_it_was_whatever_was_chosen() {
        // Chosen from the beginning, watched forty minutes, the stream is
        // lost: it must not start over.
        assertEquals(2_400_000, startPositionMs(savedMs = 754_500, fromStart = true, lostAtMs = 2_400_000))
        assertEquals(2_400_000, startPositionMs(savedMs = 754_500, fromStart = false, lostAtMs = 2_400_000))
    }

    @Test
    fun an_answer_is_kept_for_its_title_and_its_list_of_releases_until_that_title_plays() {
        val answers = StartAnswers()
        val list = Any()
        assertNull(answers.of("a.b", "m1", list))
        answers.give("a.b", "m1", list, fromStart = true)
        // The release chosen did not play; another from the same list is not asked about again.
        assertEquals(true, answers.of("a.b", "m1", list))
        // Another title is its own question.
        assertNull(answers.of("a.b", "m2", list))
        // So is the same title another time, from a list fetched anew, or from none.
        assertNull(answers.of("a.b", "m1", Any()))
        assertNull(answers.of("a.b", "m1", null))
        // Once it plays, the answer is spent: its position is another by then.
        answers.played("a.b", "m1")
        assertNull(answers.of("a.b", "m1", list))
        // Another title's playing does not spend this one's.
        answers.give("a.b", "m1", list, fromStart = false)
        answers.played("a.b", "m2")
        assertEquals(false, answers.of("a.b", "m1", list))
    }

    @Test
    fun a_title_played_without_a_list_of_releases_is_asked_about_each_time() {
        val answers = StartAnswers()
        answers.give("a.b", "m1", null, fromStart = true)
        assertNull(answers.of("a.b", "m1", null))
    }
}
