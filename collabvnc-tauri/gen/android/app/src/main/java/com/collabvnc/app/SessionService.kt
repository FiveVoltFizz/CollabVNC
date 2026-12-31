package com.collabvnc.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

// Keeps CollabVNC running while desktops are connected and the app is in the
// background, so sound, chat, terminals and file transfers carry on (Android
// otherwise freezes or closes it). Pictures stop while out of sight anyway.
class SessionService : Service() {
  companion object {
    private const val CHANNEL = "sessions"
    private const val ID = 1
    private const val EXTRA_COUNT = "count"
    private const val EXTRA_NAMES = "names"
    @Volatile private var running = false

    fun update(context: Context, count: Int, names: String) {
      val intent = Intent(context, SessionService::class.java)
      if (count <= 0) {
        if (running) context.stopService(intent)
        return
      }
      intent.putExtra(EXTRA_COUNT, count).putExtra(EXTRA_NAMES, names)
      try {
        context.startForegroundService(intent)
      } catch (e: Exception) {
        // Android refuses to start one from the background; the next change
        // while the app is on screen starts it.
      }
    }
  }

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val count = intent?.getIntExtra(EXTRA_COUNT, 0) ?: 0
    if (count <= 0) {
      stopSelf()
      return START_NOT_STICKY
    }
    val names = intent?.getStringExtra(EXTRA_NAMES).orEmpty()
    val notification = build(count, names)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
      startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
    } else {
      startForeground(ID, notification)
    }
    running = true
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    running = false
    super.onDestroy()
  }

  // Swiping the app away from recents ends the sessions with it.
  override fun onTaskRemoved(rootIntent: Intent?) {
    stopSelf()
    super.onTaskRemoved(rootIntent)
  }

  private fun build(count: Int, names: String): Notification {
    val manager = getSystemService(NotificationManager::class.java)
    if (manager.getNotificationChannel(CHANNEL) == null) {
      manager.createNotificationChannel(
        NotificationChannel(CHANNEL, "Connected desktops", NotificationManager.IMPORTANCE_LOW).apply {
          description = "Shown while CollabVNC keeps desktops connected in the background."
          setShowBadge(false)
        }
      )
    }
    val open = PendingIntent.getActivity(
      this, 0,
      Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    )
    val title = if (count == 1) "Connected to 1 desktop" else "Connected to $count desktops"
    val builder = Notification.Builder(this, CHANNEL)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(title)
      .setContentText(names)
      .setContentIntent(open)
      .setOngoing(true)
      .setCategory(Notification.CATEGORY_SERVICE)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
    }
    return builder.build()
  }
}
