package com.locus.remote

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

@InvokeArg
class LinkArgs {
    var link: Long = 0
    var desktop: String = ""
    var run: String = ""
    var session: String = ""
    var kind: String = ""
}

// Registered by Rust only. The remote page has no plugin permission.
@TauriPlugin
class TaskAlertsPlugin(private val host: Activity) : Plugin(host) {
    private fun dispatch(invoke: Invoke, action: (TaskAlerts) -> Unit) {
        host.runOnUiThread {
            try {
                if (!host.isDestroyed) action((host as MainActivity).taskAlerts)
                invoke.resolve()
            } catch (error: Exception) {
                invoke.reject(error.message ?: "Notification operation failed")
            }
        }
    }

    @Command
    fun settings(invoke: Invoke) = dispatch(invoke) { it.showSettings() }

    @Command
    fun begin(invoke: Invoke) = dispatch(invoke) { it.begin(invoke.parseArgs(LinkArgs::class.java)) }

    @Command
    fun terminal(invoke: Invoke) = dispatch(invoke) { it.terminal(invoke.parseArgs(LinkArgs::class.java)) }

    @Command
    fun end(invoke: Invoke) = dispatch(invoke) { it.end(invoke.parseArgs(LinkArgs::class.java).link) }
}
