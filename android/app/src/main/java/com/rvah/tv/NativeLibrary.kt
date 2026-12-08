package com.rvah.tv

import uniffi.rvah_android.uniffiEnsureInitialized

/**
 * Work that is done once, by whoever needs it first. Everybody else who
 * asks meanwhile waits until it is done. Work that failed fails for the one
 * who asked, and is tried again for the next.
 */
internal class Once(private val work: () -> Unit) {
    private var done = false

    @Synchronized
    fun ensure() {
        if (done) return
        work()
        done = true
    }
}

/**
 * The core's native library, loaded once before anything is asked of it.
 *
 * Two threads that made their first call into the library at the same
 * moment locked each other out for good: one was registering the library
 * and held the lock of a class the other needed, while that one, building
 * its first structure for a call, held the lock the first waited for. The
 * app then stayed on "Starting…". (Seen on a Shield: the ad blocker's rules
 * were built while the core was being opened.) Whoever may call into the
 * core off the main thread before it is open goes through here first, and
 * waits here, holding nothing.
 */
internal val nativeLibrary = Once { uniffiEnsureInitialized() }
