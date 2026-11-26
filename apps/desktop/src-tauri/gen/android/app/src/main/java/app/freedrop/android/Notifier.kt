package app.freedrop.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap

/**
 * Notifications for transfers. While the app is on screen the web UI shows requests and
 * progress itself, so only the background case is handled here.
 *
 * Every notification of a transfer uses the transfer id as tag and one of the ids below.
 */
object Notifier {
  const val CHANNEL_STATUS = "status"
  private const val CHANNEL_REQUESTS = "requests"
  private const val CHANNEL_TRANSFERS = "transfers"
  private const val CHANNEL_RECEIVED = "received"

  private const val ID_REQUEST = 10
  private const val ID_PROGRESS = 11
  private const val ID_RESULT = 12

  /** Requests wait five minutes in the core; the notification leaves with them. */
  private const val REQUEST_TIMEOUT_MS = 5 * 60 * 1000L
  private const val PROGRESS_INTERVAL_MS = 500L

  private val lastProgress = ConcurrentHashMap<String, Long>()

  fun createChannels(context: Context) {
    val manager = context.getSystemService(NotificationManager::class.java)
    manager.createNotificationChannels(
      listOf(
        NotificationChannel(CHANNEL_STATUS, L.t("channel.status"), NotificationManager.IMPORTANCE_LOW).apply { setShowBadge(false) },
        NotificationChannel(CHANNEL_REQUESTS, L.t("channel.requests"), NotificationManager.IMPORTANCE_HIGH),
        NotificationChannel(CHANNEL_TRANSFERS, L.t("channel.transfers"), NotificationManager.IMPORTANCE_LOW).apply { setShowBadge(false) },
        NotificationChannel(CHANNEL_RECEIVED, L.t("channel.received"), NotificationManager.IMPORTANCE_DEFAULT),
      ),
    )
  }

  private fun post(context: Context, tag: String, id: Int, notification: Notification) {
    try {
      NotificationManagerCompat.from(context).notify(tag, id, notification)
    } catch (_: SecurityException) {
      // POST_NOTIFICATIONS was not granted; the settings page says so.
    }
  }

  private fun cancel(context: Context, tag: String, id: Int) {
    NotificationManagerCompat.from(context).cancel(tag, id)
  }

  fun cancelRequest(context: Context, transferId: String) = cancel(context, transferId, ID_REQUEST)

  /** The app came to the front: its own UI takes over requests and progress. */
  fun onForeground(context: Context) {
    val manager = context.getSystemService(NotificationManager::class.java)
    for (active in manager.activeNotifications) {
      if (active.id == ID_REQUEST || active.id == ID_PROGRESS) manager.cancel(active.tag, active.id)
    }
  }

  private fun openApp(context: Context): PendingIntent = PendingIntent.getActivity(
    context, 0,
    Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
  )

  private fun action(context: Context, code: Int, transferId: String): PendingIntent {
    val intent = Intent(context, ActionReceiver::class.java)
      .setAction(ActionReceiver.ACTION)
      .putExtra("code", code)
      .putExtra("extra", transferId)
    return PendingIntent.getBroadcast(
      context, (transferId + code).hashCode(), intent,
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
  }

  /** "photo.jpg", "3 items" or the beginning of a text. */
  private fun summary(transfer: JSONObject): String {
    val items = transfer.optJSONArray("items") ?: return ""
    if (items.length() != 1) return L.t("items", items.length())
    val item = items.getJSONObject(0)
    if (item.optString("kind") == "text") {
      return item.optString("text").replace('\n', ' ').take(120).ifEmpty { L.t("text") }
    }
    return item.optString("name")
  }

  private fun isTextOnly(transfer: JSONObject): Boolean {
    val items = transfer.optJSONArray("items") ?: return false
    return items.length() > 0 && (0 until items.length()).all { items.getJSONObject(it).optString("kind") == "text" }
  }

  /** A device that is not one of "my devices" asks to send something: accept or decline. */
  fun onIncoming(context: Context, transfer: JSONObject) {
    if (MainActivity.resumed) return
    val id = transfer.getString("id")
    val notification = NotificationCompat.Builder(context, CHANNEL_REQUESTS)
      .setSmallIcon(R.drawable.ic_stat_freedrop)
      .setContentTitle(L.t("request.title", transfer.optString("peerName")))
      .setContentText(summary(transfer))
      .setPriority(NotificationCompat.PRIORITY_HIGH)
      .setCategory(NotificationCompat.CATEGORY_MESSAGE)
      .setDefaults(NotificationCompat.DEFAULT_ALL)
      .setContentIntent(openApp(context))
      .setAutoCancel(true)
      .setTimeoutAfter(REQUEST_TIMEOUT_MS)
      .addAction(0, L.t("action.decline"), action(context, ActionReceiver.DECLINE, id))
      .addAction(0, L.t("action.accept"), action(context, ActionReceiver.ACCEPT, id))
      .build()
    post(context, id, ID_REQUEST, notification)
  }

  fun onTransfer(context: Context, transfer: JSONObject) {
    val id = transfer.getString("id")
    val receiving = transfer.optString("direction") == "receive"
    val peer = transfer.optString("peerName")
    when (transfer.optString("state")) {
      "waiting" -> Unit
      "transferring" -> {
        cancel(context, id, ID_REQUEST)
        if (MainActivity.resumed) return
        val now = SystemClock.elapsedRealtime()
        val last = lastProgress[id]
        if (last != null && now - last < PROGRESS_INTERVAL_MS) return
        lastProgress[id] = now
        val total = transfer.optLong("bytesTotal")
        val done = transfer.optLong("bytesDone")
        val permille = if (total > 0) (done * 1000 / total).toInt() else 0
        val notification = NotificationCompat.Builder(context, CHANNEL_TRANSFERS)
          .setSmallIcon(R.drawable.ic_stat_freedrop)
          .setContentTitle(L.t(if (receiving) "receiving.title" else "sending.title", peer))
          .setContentText(summary(transfer))
          .setProgress(1000, permille, total <= 0)
          .setOngoing(true)
          .setOnlyAlertOnce(true)
          .setPriority(NotificationCompat.PRIORITY_LOW)
          .setContentIntent(openApp(context))
          .addAction(0, L.t("action.cancel"), action(context, ActionReceiver.CANCEL, id))
          .build()
        post(context, id, ID_PROGRESS, notification)
      }
      "done" -> {
        finished(context, id)
        // Files get their notification from Media.publish, once they are in shared storage.
        if (receiving && isTextOnly(transfer) && !MainActivity.resumed) {
          val notification = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
            .setSmallIcon(R.drawable.ic_stat_freedrop)
            .setContentTitle(L.t("received.text", peer))
            .setContentText(summary(transfer))
            .setStyle(NotificationCompat.BigTextStyle().bigText(summary(transfer)))
            .setContentIntent(openApp(context))
            .setAutoCancel(true)
            .build()
          post(context, id, ID_RESULT, notification)
        }
      }
      "failed" -> {
        finished(context, id)
        if (MainActivity.resumed) return
        val notification = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
          .setSmallIcon(R.drawable.ic_stat_freedrop)
          .setContentTitle(L.t(if (receiving) "failed.receive" else "failed.send", peer))
          .setContentText(transfer.optString("error"))
          .setContentIntent(openApp(context))
          .setAutoCancel(true)
          .build()
        post(context, id, ID_RESULT, notification)
      }
      else -> finished(context, id) // declined, cancelled
    }
  }

  private fun finished(context: Context, id: String) {
    lastProgress.remove(id)
    cancel(context, id, ID_REQUEST)
    cancel(context, id, ID_PROGRESS)
  }

  /** Files arrived and are in shared storage; tapping opens the file (or the Downloads view). */
  fun received(context: Context, transferId: String, peer: String, text: String, open: Intent?, partial: Boolean) {
    val builder = NotificationCompat.Builder(context, CHANNEL_RECEIVED)
      .setSmallIcon(R.drawable.ic_stat_freedrop)
      .setContentTitle(L.t("received.title", peer))
      .setContentText(if (partial) L.t("received.partial") else text)
      .setAutoCancel(true)
    val target = open?.let {
      PendingIntent.getActivity(
        context, transferId.hashCode(), it,
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
      )
    }
    builder.setContentIntent(target ?: openApp(context))
    post(context, transferId, ID_RESULT, builder.build())
  }
}
