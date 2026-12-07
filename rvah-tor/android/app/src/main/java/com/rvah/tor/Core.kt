package com.rvah.tor
import android.content.Context
import uniffi.rvah_tor_ffi.RvahTor
/** Exactly one native owner, shared by the activity, service and provider. */
object Core {
    @Volatile private var instance: RvahTor? = null
    @Synchronized fun get(context: Context): RvahTor {
        instance?.let { return it }
        val app = context.applicationContext
        val prefs = app.getSharedPreferences("settings", Context.MODE_PRIVATE)
        val streams = java.io.File(app.noBackupFilesDir, "streams")
        // Stream identities are not persisted. Reclaim previous-process files
        // before a new native owner is created, including after a crash.
        streams.listFiles()?.filter { Regex("[0-9a-f]{16}").matches(it.name) && !java.nio.file.Files.isSymbolicLink(it.toPath()) }
            ?.forEach { check(it.deleteRecursively()) { "Could not clear previous stream cache" } }
        // A native library that is not the one these bindings were made from is
        // refused here; an old one would otherwise run until the first call that changed.
        uniffi.rvah_tor_ffi.uniffiEnsureInitialized()
        return RvahTor.start(java.io.File(app.filesDir, "tor").absolutePath,
            streams.absolutePath,
            prefs.getLong("budget", 0).takeIf { it > 0 }?.toULong()?.times(1048576u)).also {
                it.setPool(prefs.getLong("pool", 0).takeIf { value -> value > 0 }?.toUInt())
                it.setPoolMax(prefs.getLong("pool_max", 0).takeIf { value -> value > 0 }?.toUInt())
                instance = it
            }
    }
    fun peek(): RvahTor? = instance
    @Synchronized fun shutdown() { instance?.shutdown(); instance?.close(); instance = null }
}
