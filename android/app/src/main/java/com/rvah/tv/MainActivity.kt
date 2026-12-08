package com.rvah.tv

import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.rvah_android.AndroidCore
import uniffi.rvah_android.setDebugLogging

class MainActivity : ComponentActivity() {
    private lateinit var owner: RvahPlayerOwner

    /** Debug builds: the release an intent asked to play, until the screens take it. */
    private var debugPlay by mutableStateOf<DebugPlay?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        silenceFrom(intent)
        debugPlayFrom(intent)
        // The companion app (RVAH Tor), when it is installed: add-ons with the
        // permission have it stream releases, and the player reads them from it.
        val client = CompanionClient(applicationContext)
        // A debug build writes down what became of a stream's addresses.
        val companion = WatchedCompanion(
            if (BuildConfig.DEBUG) DiallingNotes(client, SystemClock::elapsedRealtime) { Log.i("rvah", "play: $it") } else client,
        )
        owner = RvahPlayerOwner(this, lifecycleScope).also { it.companion = companion }
        // While RVAH is in front and an add-on may use the companion, its Tor is
        // kept running: starting it takes seconds a start has not got.
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.RESUMED) {
                while (true) {
                    val asked = withContext(Dispatchers.IO) {
                        runCatching { keepWarm(companion) { owner.companionWanted } }.getOrDefault(false)
                    }
                    // Until the add-ons are listed and one of them wants it, look again soon:
                    // a flag the screens keep, so nothing is asked of the core for it.
                    delay(if (asked) WARM_EVERY_MS else 5_000)
                }
            }
        }
        // The web player's ad blocker: fetch due filter lists and build it now.
        FilterLists.warmUp(applicationContext, lifecycleScope)
        // Opening the core touches SQLite and compiles every installed add-on;
        // RvahTvApp calls this on Dispatchers.IO, never on the main thread.
        val openCore = {
            // Refuse a native library that is not the one these bindings were made
            // from, here and with a sentence: an old one otherwise runs until the
            // first call that changed, and dies there. (Loaded once, with anyone
            // else who needs it waiting: see [nativeLibrary].)
            nativeLibrary.ensure()
            // Core debug lines in logcat (`adb logcat -s rvah`) for debug builds.
            if (BuildConfig.DEBUG) setDebugLogging(true)
            AndroidCore.open(filesDir.absolutePath, AndroidKeystoreSecretStore(applicationContext), companion)
        }
        setContent {
            RvahTvApp(
                openCore = openCore,
                owner = owner,
                packagesDir = getExternalFilesDir("addons"),
                // Some devices keep the shell out of the shared folder: a debug
                // build also looks in one of its own, which `adb shell run-as` can fill.
                debugPackagesDir = if (BuildConfig.DEBUG) java.io.File(filesDir, "packages") else null,
                trustedKeys = parseTrustedKeys(BuildConfig.TRUSTED_KEYS),
                companion = companion,
                debugPlay = debugPlay,
                onDebugPlayTaken = { debugPlay = null },
            )
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        silenceFrom(intent)
        debugPlayFrom(intent)
    }

    /** Debug builds: play the release named by `rvah.play_hash` at once (see [debugPlayRequest]). */
    private fun debugPlayFrom(intent: Intent?) {
        val request = debugPlayRequest(BuildConfig.DEBUG, { intent?.getStringExtra(it) }, SystemClock.elapsedRealtime())
            ?: return
        debugPlay = request
        Log.i("rvah", "play: requested")
    }

    /** Debug builds: videos play without sound while launched with `rvah.silent`. */
    private fun silenceFrom(intent: Intent?) {
        if (!BuildConfig.DEBUG) return
        DebugSilence.on = intent?.getBooleanExtra("rvah.silent", false) == true
        if (DebugSilence.on) Log.d("rvah", "silent: videos play without sound")
    }

    override fun onDestroy() {
        owner.release()
        super.onDestroy()
    }
}
