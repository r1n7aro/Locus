package com.locus.remote

import android.Manifest
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.view.View
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.widget.SwitchCompat
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat

/** All calls are on the Activity's UI thread. */
class TaskAlerts(private val host: MainActivity) {
    private val prefs = host.getSharedPreferences("task-alerts", Context.MODE_PRIVATE)
    private val manager = host.getSystemService(NotificationManager::class.java)
    private val service = Intent(host, DesktopLinkService::class.java)
    private var visible = false
    private var serviceStarted = false
    private var startFailed = false
    private var latestLink = 0L
    private var desktop: String? = null
    private val recent = LinkedHashSet<Pair<String, String>>()
    private var dialog: AlertDialog? = null
    private var refresh: (() -> Unit)? = null

    private var enabled: Boolean
        get() = prefs.getBoolean("enabled", false)
        set(value) {
            prefs.edit().putBoolean("enabled", value).apply()
            if (!value) manager.cancelAll()
            syncService()
        }

    private fun permitted(): Boolean = manager.areNotificationsEnabled() &&
        (Build.VERSION.SDK_INT < 26 ||
            manager.getNotificationChannel(TASK_CHANNEL)?.importance != NotificationManager.IMPORTANCE_NONE)

    fun begin(args: LinkArgs) {
        if (args.link <= latestLink) return
        latestLink = args.link
        desktop = args.desktop.take(80)
        recent.clear()
        syncService()
    }

    fun end(link: Long) {
        if (link != latestLink) return
        desktop = null
        syncService()
    }

    fun foreground(active: Boolean) {
        visible = active
        if (active) syncService()
    }

    private fun syncService() {
        val monitor = desktop != null && enabled && permitted()
        if (!monitor) {
            if (serviceStarted) host.stopService(service)
            serviceStarted = false
            startFailed = false
        } else if (visible && !serviceStarted) {
            try {
                host.createAlertChannels()
                ContextCompat.startForegroundService(host, service)
                serviceStarted = true
                startFailed = false
            } catch (_: RuntimeException) {
                // Some Android distributions restrict foreground services.
                startFailed = true
            }
        }
        refresh?.invoke()
    }

    fun terminal(args: LinkArgs) {
        val name = desktop ?: return
        if (args.link != latestLink || !enabled) return
        val title = when (args.kind) {
            "done" -> R.string.task_done
            "cancelled" -> R.string.task_cancelled
            "error" -> R.string.task_error
            else -> return
        }
        val key = args.session to args.run
        if (!recent.add(key)) return
        if (recent.size > 128) recent.remove(recent.first())
        if (visible || !permitted()) return
        host.createAlertChannels()
        val notification = host.alertBuilder(TASK_CHANNEL)
            .setContentTitle(host.getString(title))
            .setContentText(name)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setCategory(NotificationCompat.CATEGORY_STATUS)
            .setAutoCancel(true)
            .build()
        // One result per session. No chat text, raw errors or tool output.
        manager.notify(args.session, 2, notification)
    }

    fun permissionResult(granted: Boolean) {
        enabled = granted && permitted()
    }

    private fun requestEnable() {
        host.createAlertChannels()
        if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(
                host, Manifest.permission.POST_NOTIFICATIONS
            ) != PackageManager.PERMISSION_GRANTED) {
            prefs.edit().putBoolean("asked", true).apply()
            host.requestAlerts.launch(Manifest.permission.POST_NOTIFICATIONS)
        } else if (permitted()) {
            enabled = true
        } else {
            openSettings()
        }
    }

    private fun openSettings() {
        val intent = if (Build.VERSION.SDK_INT >= 26) {
            val channelBlocked = manager.areNotificationsEnabled() &&
                manager.getNotificationChannel(TASK_CHANNEL)?.importance == NotificationManager.IMPORTANCE_NONE
            Intent(if (channelBlocked) Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS
                else Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, host.packageName)
                .putExtra(Settings.EXTRA_CHANNEL_ID, TASK_CHANNEL)
        } else null
        val details = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:" + host.packageName))
        host.startActivity(if (intent?.resolveActivity(host.packageManager) != null) intent else details)
    }

    fun showSettings() {
        if (!visible || dialog != null) return
        val pad = (24 * host.resources.displayMetrics.density).toInt()
        val toggle = SwitchCompat(host).apply {
            setText(R.string.alert_switch)
            textSize = 16f
            minimumHeight = 2 * pad
        }
        val info = TextView(host).apply { setPadding(0, pad / 2, 0, 0) }
        val content = LinearLayout(host).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad / 2, pad, 0)
            addView(toggle)
            addView(info)
        }
        val panel = AlertDialog.Builder(host).setTitle(R.string.alert_title)
            .setView(content)
            .setPositiveButton(android.R.string.ok, null)
            .setNeutralButton(R.string.alert_system, null)
            .create()
        dialog = panel
        panel.setOnDismissListener { dialog = null; refresh = null }
        panel.show()
        val system = panel.getButton(AlertDialog.BUTTON_NEUTRAL)
        system.setOnClickListener { openSettings() }
        refresh = {
            toggle.isChecked = enabled
            val blocked = !permitted() && (enabled || prefs.getBoolean("asked", false) ||
                Build.VERSION.SDK_INT < 33)
            system.visibility = if (blocked || enabled) View.VISIBLE else View.GONE
            info.setText(when {
                blocked -> R.string.alert_blocked
                startFailed -> R.string.alert_unavailable
                else -> R.string.alert_hint
            })
        }
        toggle.setOnClickListener {
            if (toggle.isChecked) requestEnable() else enabled = false
            refresh?.invoke()
        }
        refresh?.invoke()
    }

    fun destroy() {
        dialog?.dismiss()
        end(latestLink)
    }
}
