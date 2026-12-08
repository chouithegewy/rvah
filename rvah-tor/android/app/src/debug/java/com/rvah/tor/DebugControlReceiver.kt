package com.rvah.tor

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Only a sender granted android.permission.DUMP (such as adb shell) may
 * deliver these test controls. Public launcher extras are never consumed. */
class DebugControlReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        synchronized(controls) { pending = Intent(intent) }
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP))
    }
    companion object {
        private val controls = Any()
        private var pending: Intent? = null
        fun consume(): Intent? = synchronized(controls) {
            pending.also { pending = null }
        }
    }
}
