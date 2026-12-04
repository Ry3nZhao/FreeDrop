package app.freedrop.android

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.os.Process
import android.provider.Settings
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.IntentCompat
import androidx.core.content.pm.PackageInfoCompat
import org.json.JSONObject
import java.io.File
import java.net.URL
import javax.net.ssl.HttpsURLConnection

/**
 * The Android half of "check for updates + one-click install" (docs/UPDATER-DESIGN.md, section 3).
 * Rust (src-tauri/src/update) decides and verifies; this side only does what needs Android:
 *
 *   update.device    ABI, API level, own versionCode, unmetered network
 *   update.fetch     a small text over HTTPS (manifest, signature, GitHub's release list)
 *   update.download  an APK into the app's cache, progress through `toCore("update_progress")`
 *   update.inspect   package name, versionCode and whether the APK's signer continues ours
 *   update.install   hands the verified APK to PackageInstaller; the system asks the user
 *   update.discard   deletes a downloaded APK
 *   update.notify    "update available" / "update downloaded" notification
 *
 * Nothing here runs downloaded code: the only thing installed is an APK the system checks too.
 */
object Updater {
  private const val MAX_TEXT = 2 * 1024 * 1024
  const val ACTION_RESULT = "app.freedrop.android.UPDATE_RESULT"
  private const val CHANNEL = "updates"
  private const val NOTIFICATION_ID = 30

  private fun dir(context: Context) = File(context.cacheDir, "updates").apply { mkdirs() }

  private fun userAgent(context: Context) = "FreeDrop/${packageInfo(context).versionName ?: "?"} (Android)"

  private fun packageInfo(context: Context, flags: Int = 0): PackageInfo =
    if (Build.VERSION.SDK_INT >= 33) {
      context.packageManager.getPackageInfo(context.packageName, PackageManager.PackageInfoFlags.of(flags.toLong()))
    } else {
      @Suppress("DEPRECATION")
      context.packageManager.getPackageInfo(context.packageName, flags)
    }

  fun device(context: Context): String {
    val cm = context.getSystemService(ConnectivityManager::class.java)
    val caps = cm.activeNetwork?.let { cm.getNetworkCapabilities(it) }
    val unmetered = caps?.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) == true
    return JSONObject()
      .put("abi", Build.SUPPORTED_ABIS.firstOrNull() ?: "")
      .put("sdk", Build.VERSION.SDK_INT)
      .put("versionCode", PackageInfoCompat.getLongVersionCode(packageInfo(context)))
      .put("unmetered", unmetered)
      .toString()
  }

  /** HTTPS only: a redirect to plain HTTP is not followed (HttpURLConnection never changes protocol). */
  private fun connect(context: Context, url: String, accept: String): HttpsURLConnection {
    require(url.startsWith("https://")) { "not an https address: $url" }
    val conn = URL(url).openConnection() as HttpsURLConnection
    conn.connectTimeout = 20_000
    conn.readTimeout = 30_000
    conn.instanceFollowRedirects = true
    conn.setRequestProperty("User-Agent", userAgent(context))
    conn.setRequestProperty("Accept", accept)
    val code = conn.responseCode
    if (code !in 200..299) {
      conn.disconnect()
      throw IllegalStateException("$url: HTTP $code")
    }
    if (conn.url.protocol != "https") {
      conn.disconnect()
      throw IllegalStateException("$url: redirected away from https")
    }
    return conn
  }

  fun fetch(context: Context, url: String): String {
    val conn = connect(context, url, "application/vnd.github+json, application/json, application/octet-stream")
    try {
      conn.inputStream.use { input ->
        val out = java.io.ByteArrayOutputStream()
        val buffer = ByteArray(16 * 1024)
        while (true) {
          val n = input.read(buffer)
          if (n < 0) break
          out.write(buffer, 0, n)
          if (out.size() > MAX_TEXT) throw IllegalStateException("$url: answer too large")
        }
        return out.toString("UTF-8")
      }
    } finally {
      conn.disconnect()
    }
  }

  /** Downloads `{url, size, name}` into the cache and returns its path. */
  fun download(context: Context, payload: String): String {
    val request = JSONObject(payload)
    val url = request.getString("url")
    val size = request.getLong("size")
    val name = request.getString("name")
    require(name.isNotEmpty() && !name.contains('/') && !name.contains("..")) { "bad file name" }
    val folder = dir(context)
    // One download at a time; leftovers of earlier ones go.
    folder.listFiles()?.forEach { it.delete() }
    val part = File(folder, "$name.part")
    val conn = connect(context, url, "application/octet-stream")
    var done = 0L
    try {
      conn.inputStream.use { input ->
        part.outputStream().use { out ->
          val buffer = ByteArray(64 * 1024)
          var reported = 0L
          while (true) {
            val n = input.read(buffer)
            if (n < 0) break
            done += n
            if (done > size) throw IllegalStateException("larger than announced")
            out.write(buffer, 0, n)
            if (done - reported >= 512 * 1024) {
              reported = done
              Native.toCore("update_progress", "$done $size")
            }
          }
        }
      }
    } catch (t: Throwable) {
      part.delete()
      throw t
    } finally {
      conn.disconnect()
    }
    Native.toCore("update_progress", "$done $size")
    if (done != size) {
      part.delete()
      throw IllegalStateException("incomplete download ($done of $size bytes)")
    }
    val target = File(folder, name)
    if (!part.renameTo(target)) {
      part.delete()
      throw IllegalStateException("cannot store the download")
    }
    return target.path
  }

  private fun inCache(context: Context, path: String): File {
    val file = File(path).canonicalFile
    require(file.parentFile == dir(context).canonicalFile) { "not a downloaded update" }
    return file
  }

  /**
   * What the downloaded APK is: package name, versionCode, and whether its signer is ours or
   * continues ours (APK signature scheme v3 key rotation: the new key's lineage includes the
   * certificate this installation was signed with).
   */
  fun inspect(context: Context, path: String): String {
    val file = inCache(context, path)
    val pm = context.packageManager
    val flags = PackageManager.GET_SIGNING_CERTIFICATES
    val archive = if (Build.VERSION.SDK_INT >= 33) {
      pm.getPackageArchiveInfo(file.path, PackageManager.PackageInfoFlags.of(flags.toLong()))
    } else {
      @Suppress("DEPRECATION")
      pm.getPackageArchiveInfo(file.path, flags)
    } ?: throw IllegalStateException("not an APK")
    val installed = packageInfo(context, flags).signingInfo
    val theirs = archive.signingInfo
    val same = if (installed == null || theirs == null || installed.hasMultipleSigners() || theirs.hasMultipleSigners()) {
      false
    } else {
      // The new APK's history (oldest first, current last) must contain our current certificate.
      val ours = installed.apkContentsSigners.map { it.toCharsString() }.toSet()
      theirs.signingCertificateHistory.any { it.toCharsString() in ours }
    }
    return JSONObject()
      .put("packageName", archive.packageName)
      .put("versionCode", PackageInfoCompat.getLongVersionCode(archive))
      .put("sameSigner", same)
      .toString()
  }

  /** "needs_permission" (the system page for "install unknown apps" is open) or "started". */
  fun install(context: Context, path: String): String {
    val file = inCache(context, path)
    val pm = context.packageManager
    if (!pm.canRequestPackageInstalls()) {
      val intent = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}"))
      val activity = MainActivity.get()
      if (activity != null) activity.startActivity(intent) else context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
      return "needs_permission"
    }
    val installer = pm.packageInstaller
    val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
    params.setAppPackageName(context.packageName)
    val id = installer.createSession(params)
    try {
      installer.openSession(id).use { session ->
        file.inputStream().use { input ->
          session.openWrite("freedrop.apk", 0, file.length()).use { out ->
            input.copyTo(out)
            session.fsync(out)
          }
        }
        // Mutable: the installer adds the status to the intent.
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
        val result = PendingIntent.getBroadcast(
          context, id, Intent(context, UpdateReceiver::class.java).setAction(ACTION_RESULT), flags,
        )
        session.commit(result.intentSender)
      }
    } catch (t: Throwable) {
      installer.abandonSession(id)
      throw t
    }
    return "started"
  }

  fun discard(context: Context, path: String) {
    try {
      inCache(context, path).delete()
    } catch (_: Exception) {
    }
  }

  fun cleanup(context: Context) {
    dir(context).listFiles()?.forEach { it.delete() }
  }

  /** `{state: "available" | "ready", version}`; tapping opens FreeDrop's settings. */
  fun notify(context: Context, payload: String) {
    val json = JSONObject(payload)
    val manager = context.getSystemService(NotificationManager::class.java)
    manager.createNotificationChannel(
      NotificationChannel(CHANNEL, L.t("channel.updates"), NotificationManager.IMPORTANCE_DEFAULT),
    )
    val open = PendingIntent.getActivity(
      context, NOTIFICATION_ID,
      Intent(context, MainActivity::class.java)
        .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
        .putExtra(MainActivity.EXTRA_OPEN, "update"),
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
    val version = json.optString("version")
    val ready = json.optString("state") == "ready"
    val notification = NotificationCompat.Builder(context, CHANNEL)
      .setSmallIcon(R.drawable.ic_stat_freedrop)
      .setContentTitle(L.t(if (ready) "update.ready" else "update.available", version))
      .setContentText(L.t(if (ready) "update.readyText" else "update.availableText"))
      .setContentIntent(open)
      .setAutoCancel(true)
      .build()
    try {
      NotificationManagerCompat.from(context).notify(NOTIFICATION_ID, notification)
    } catch (_: SecurityException) {
      // Notifications not allowed: the banner in the app still shows it.
    }
  }

  // ---------------------------------------------------------------- feedback ("Report a problem")

  fun deviceLine(): String =
    "${Build.MANUFACTURER} ${Build.MODEL}, Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT}), ${Build.SUPPORTED_ABIS.firstOrNull() ?: "?"}"

  /** This process's recent warnings and errors (reading one's own log needs no permission). */
  fun recentLog(): String = try {
    val process = ProcessBuilder("logcat", "-d", "-t", "500", "-v", "tag", "--pid=${Process.myPid()}", "*:W")
      .redirectErrorStream(true)
      .start()
    val lines = process.inputStream.bufferedReader().readLines()
    process.waitFor()
    lines.filter { it.isNotBlank() && !it.startsWith("-----") }.takeLast(40).joinToString("\n")
  } catch (e: Exception) {
    Log.w(Native.TAG, "cannot read the log", e)
    ""
  }

  /** Opens one of the project's GitHub pages (Rust only passes those). */
  fun openUrl(context: Context, url: String) {
    require(url.startsWith("https://github.com/"))
    val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url))
    val activity = MainActivity.get()
    if (activity != null) activity.startActivity(intent) else context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
  }
}

/** The system installer's answer for a session started by [Updater.install]. */
class UpdateReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    if (intent.action != Updater.ACTION_RESULT) return
    when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
      PackageInstaller.STATUS_PENDING_USER_ACTION -> {
        val confirm = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java) ?: return
        context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
      }
      // The new version replaces this process; MY_PACKAGE_REPLACED follows.
      PackageInstaller.STATUS_SUCCESS -> Unit
      PackageInstaller.STATUS_FAILURE_ABORTED -> report("cancelled")
      else -> report("failed: " + (intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "unknown error"))
    }
  }

  private fun report(result: String) {
    try {
      Native.toCore("update_result", result)
    } catch (t: Throwable) {
      Log.w(Native.TAG, "update_result failed", t)
    }
  }
}

/**
 * After an update the system starts this process again for this broadcast: the application class
 * starts the core, and the background service comes back if the user had it on (it is started
 * from here, which Android allows after a package replacement).
 */
class PackageReplacedReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    if (intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
    Updater.cleanup(context)
    ServiceController.sync(context)
  }
}
