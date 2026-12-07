package com.rvah.tv

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.tv.material3.Button
import androidx.tv.material3.Text

/** A title left before this was barely started: it goes on without a question. */
const val RESUME_ASK_FROM_MS = 60_000L

/**
 * What going on says for a title left at [positionMs] ("Resume from 12:34"),
 * or null when there is nothing to ask: it was never started, or barely.
 */
fun resumeOffer(positionMs: Long): String? =
    if (positionMs >= RESUME_ASK_FROM_MS) "Resume from ${clock(positionMs)}" else null

/**
 * Where what was prepared starts: where a stream lost while playing stood,
 * else the beginning when that was chosen, else where the title was left.
 */
fun startPositionMs(savedMs: Long, fromStart: Boolean, lostAtMs: Long?): Long =
    lostAtMs ?: if (fromStart) 0 else savedMs

/**
 * The answer to "go on, or from the beginning?", kept for its title and
 * the list of releases it was chosen from, until that title plays: when a
 * release does not play and another is chosen from the same list, the
 * question is not asked again. The same title another time, from a list
 * fetched anew or from none, is asked about again.
 */
class StartAnswers {
    private var title: Pair<String, String>? = null
    private var list: Any? = null
    private var fromStart = false

    /** The answer given for this title from this list, or null when it is still to be asked. */
    fun of(addonId: String, itemId: String, list: Any?): Boolean? =
        if (list != null && list === this.list && title == addonId to itemId) fromStart else null

    fun give(addonId: String, itemId: String, list: Any?, fromStart: Boolean) {
        title = addonId to itemId
        this.list = list
        this.fromStart = fromStart
    }

    /** The title plays: where it stands is another position by the next time. */
    fun played(addonId: String, itemId: String) {
        if (title == addonId to itemId) {
            title = null
            list = null
        }
    }
}

/** Asked at the moment a title started before is chosen to play, before anything is prepared. */
@Composable
internal fun ResumeQuestion(
    title: String,
    goOn: String,
    onAnswer: (fromStart: Boolean) -> Unit,
    onBack: () -> Unit,
) {
    BackHandler(onBack = onBack)
    val first = remember { FocusRequester() }
    LaunchedEffect(Unit) { runCatching { first.requestFocus() } }
    Column(
        Modifier.fillMaxSize().background(Background).padding(48.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(title, color = Primary, fontSize = 26.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
        Text("You have watched part of this.", color = Secondary, fontSize = 15.sp, modifier = Modifier.padding(bottom = 8.dp))
        Button(onClick = { onAnswer(false) }, modifier = Modifier.focusRequester(first)) { Text(goOn) }
        Button(onClick = { onAnswer(true) }) { Text("Start from the beginning") }
    }
}
