package com.locus.remote

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat

internal const val TASK_CHANNEL = "task-results"
private const val LINK_CHANNEL = "desktop-link"

internal fun Context.createAlertChannels() {
    if (Build.VERSION.SDK_INT < 26) return
    val manager = getSystemService(NotificationManager::class.java)
    if (manager.getNotificationChannel(TASK_CHANNEL) == null) {
        manager.createNotificationChannel(NotificationChannel(
            TASK_CHANNEL, getString(R.string.alert_title), NotificationManager.IMPORTANCE_HIGH
        ))
    }
    if (manager.getNotificationChannel(LINK_CHANNEL) == null) {
        manager.createNotificationChannel(NotificationChannel(
            LINK_CHANNEL, getString(R.string.link_channel), NotificationManager.IMPORTANCE_LOW
        ).apply { setShowBadge(false) })
    }
}

internal fun Context.alertBuilder(channel: String): NotificationCompat.Builder {
    val launch = Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
    val pending = PendingIntent.getActivity(
        this, 0, launch, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
    return NotificationCompat.Builder(this, channel)
        .setSmallIcon(R.drawable.ic_task_alert)
        .setVisibility(Notification.VISIBILITY_PRIVATE)
        .setContentIntent(pending)
}

// The socket remains in Rust in this process. No second connection, device
// token or polling job is needed. A killed process cannot resume without pairing.
class DesktopLinkService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        createAlertChannels()
        val notice = alertBuilder(LINK_CHANNEL)
            .setContentTitle(getString(R.string.link_channel))
            .setContentText(getString(R.string.link_status))
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setOngoing(true)
            .setSilent(true)
            .build()
        startForeground(1, notice)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_NOT_STICKY
}
