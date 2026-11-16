package com.rvah.tv

import android.content.Intent
import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.lifecycle.lifecycleScope
import uniffi.rvah_android.AndroidCore
import uniffi.rvah_android.setDebugLogging

class MainActivity : ComponentActivity() {
    private lateinit var owner: RvahPlayerOwner

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        silenceFrom(intent)
        owner = RvahPlayerOwner(this, lifecycleScope)
        // The web player's ad blocker: fetch due filter lists and build it now.
        FilterLists.warmUp(applicationContext, lifecycleScope)
        // Opening the core touches SQLite and compiles every installed add-on;
        // RvahTvApp calls this on Dispatchers.IO, never on the main thread.
        val openCore = {
            // Core debug lines in logcat (`adb logcat -s rvah`) for debug builds.
            if (BuildConfig.DEBUG) setDebugLogging(true)
            AndroidCore.open(filesDir.absolutePath, AndroidKeystoreSecretStore(applicationContext))
        }
        setContent {
            RvahTvApp(
                openCore = openCore,
                owner = owner,
                packagesDir = getExternalFilesDir("addons"),
                trustedKeys = parseTrustedKeys(BuildConfig.TRUSTED_KEYS),
            )
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        silenceFrom(intent)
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
