package app.freedrop.android

import android.app.Notification
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.text.DateFormat
import java.util.Date

/**
 * Keeps the process (and with it the core) alive while this device should be reachable in the
 * background or with the screen off, and shows the persistent notification with its actions.
 *
 * It takes no wake lock: the device may sleep, and incoming packets wake it. It does hold the
 * Wi-Fi multicast lock (see [NetState]) for as long as it runs, which is the main cost on battery.
 */
class FreeDropService : Service() {
  companion object {
    const val NOTIFICATION_ID = 1

    @Volatile var running = false
      private set

    @Volatile private var instance: FreeDropService? = null

    fun refresh() {
      instance?.let { service ->
        try {
          NotificationManagerCompat.from(service).notify(NOTIFICATION_ID, service.buildNotification())
        } catch (_: SecurityException) {
          // Notifications are not allowed; the service runs without a visible notification.
        }
      }
    }
  }

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    instance = this
    running = true
    NetState.acquire(this, "service")
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    try {
      ServiceCompat.startForeground(
        this,
        NOTIFICATION_ID,
        buildNotification(),
        ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
      )
    } catch (e: Exception) {
      // Android 12+: not allowed to enter the foreground from the background right now.
      Log.w(Native.TAG, "cannot enter the foreground", e)
      stopSelf()
      return START_NOT_STICKY
    }
    // Restarted by the system although nothing needs it any more (e.g. visibility is off).
    if (!CoreState.wantsService) {
      stopSelf()
      return START_NOT_STICKY
    }
    return START_STICKY
  }

  override fun onDestroy() {
    NetState.release(this, "service")
    running = false
    instance = null
    super.onDestroy()
  }

  private fun action(code: Int, extra: String? = null): PendingIntent {
    val intent = Intent(this, ActionReceiver::class.java).setAction(ActionReceiver.ACTION).putExtra("code", code)
    if (extra != null) intent.putExtra("extra", extra)
    return PendingIntent.getBroadcast(this, code, intent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
  }

  fun buildNotification(): Notification {
    val mode = CoreState.visibility
    val title = when (mode) {
      "everyone" -> L.t("status.everyone", DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(CoreState.expiresAt)))
      "off" -> L.t("status.off")
      else -> L.t("status.mine")
    }
    val text = when {
      CoreState.activeTransfers > 0 -> L.t("status.busy")
      CoreState.onlineMine > 0 -> L.t("status.online", CoreState.onlineMine)
      else -> L.t("status.noDevices")
    }
    val open = PendingIntent.getActivity(
      this, 0,
      Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
    val builder = NotificationCompat.Builder(this, Notifier.CHANNEL_STATUS)
      .setSmallIcon(R.drawable.ic_stat_freedrop)
      .setContentTitle(title)
      .setContentText(text)
      .setContentIntent(open)
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setShowWhen(false)
      .setCategory(NotificationCompat.CATEGORY_SERVICE)
      .setPriority(NotificationCompat.PRIORITY_LOW)
      .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)

    // Switch visibility.
    if (mode == "mine") {
      builder.addAction(0, L.t("action.everyone"), action(ActionReceiver.VISIBILITY_EVERYONE))
    } else {
      builder.addAction(0, L.t("action.mine"), action(ActionReceiver.VISIBILITY_MINE))
    }
    // Without Shizuku the app cannot see copies made while it is in the background; this action
    // briefly brings an invisible activity to the front to read the clipboard once.
    if (CoreState.clipboard && CoreState.myDevices > 0 && !ShizukuClip.active) {
      val sync = PendingIntent.getActivity(
        this, 1,
        Intent(this, ClipSyncActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
      )
      builder.addAction(0, L.t("action.syncClipboard"), sync)
    }
    // Stop: visibility off, which also ends this service.
    builder.addAction(0, L.t("action.stop"), action(ActionReceiver.STOP))
    return builder.build()
  }
}

/** Starts and stops [FreeDropService] to match [CoreState.wantsService]. */
object ServiceController {
  private val main = Handler(Looper.getMainLooper())

  fun sync(context: Context) {
    val app = context.applicationContext
    main.post {
      val wanted = CoreState.wantsService
      if (wanted && !FreeDropService.running) {
        try {
          ContextCompat.startForegroundService(app, Intent(app, FreeDropService::class.java))
        } catch (e: Exception) {
          // Not allowed from the background; the next time the app is opened it starts.
          Log.w(Native.TAG, "cannot start the background service", e)
        }
      } else if (!wanted && FreeDropService.running) {
        app.stopService(Intent(app, FreeDropService::class.java))
      } else {
        FreeDropService.refresh()
      }
    }
  }
}

/** Notification buttons. */
class ActionReceiver : BroadcastReceiver() {
  companion object {
    const val ACTION = "app.freedrop.android.ACTION"
    const val VISIBILITY_MINE = 1
    const val VISIBILITY_EVERYONE = 2
    const val STOP = 3
    const val ACCEPT = 4
    const val DECLINE = 5
    const val CANCEL = 6
  }

  override fun onReceive(context: Context, intent: Intent) {
    val id = intent.getStringExtra("extra") ?: ""
    try {
      when (intent.getIntExtra("code", 0)) {
        VISIBILITY_MINE -> Native.toCore("set_visibility", "mine")
        VISIBILITY_EVERYONE -> Native.toCore("set_visibility", "everyone")
        STOP -> Native.toCore("set_visibility", "off")
        ACCEPT -> {
          Notifier.cancelRequest(context, id)
          Native.toCore("respond", """{"id":"$id","accept":true}""")
        }
        DECLINE -> {
          Notifier.cancelRequest(context, id)
          Native.toCore("respond", """{"id":"$id","accept":false}""")
        }
        CANCEL -> Native.toCore("cancel", id)
      }
    } catch (t: Throwable) {
      Log.w(Native.TAG, "notification action failed", t)
    }
  }
}
