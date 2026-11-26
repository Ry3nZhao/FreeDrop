package app.freedrop.android

import android.app.DownloadManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.system.Os
import android.system.OsConstants
import android.util.Log
import android.webkit.MimeTypeMap
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Files in and out of the app without any storage permission:
 *
 *  - sending reads `content://` URIs (share sheet, document picker) through the ContentResolver
 *    and hands the core an open file descriptor, so the bytes are streamed, never loaded whole;
 *  - receiving lets the core write into the app's private "incoming" directory and then
 *    publishes the result through MediaStore: images to Pictures/FreeDrop, videos to
 *    Movies/FreeDrop (both show up in the gallery), everything else to Download/FreeDrop.
 */
object Media {
  private const val FOLDER = "FreeDrop"

  private class Published(val uri: Uri, val mime: String, val name: String)

  /** transfer id -> what was published, for "show" in the UI (this process only). */
  private val received = ConcurrentHashMap<String, List<Published>>()

  // ------------------------------------------------------------------ sending

  private fun displayName(context: Context, uri: Uri): String? {
    try {
      context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst() && !cursor.isNull(0)) return cursor.getString(0)
      }
    } catch (_: Exception) {
    }
    return uri.lastPathSegment?.substringAfterLast('/')
  }

  private fun lastModified(context: Context, uri: Uri): Long? {
    try {
      context.contentResolver.query(uri, arrayOf(DocumentsContract.Document.COLUMN_LAST_MODIFIED), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst() && !cursor.isNull(0)) return cursor.getLong(0) / 1000
      }
    } catch (_: Exception) {
    }
    return null
  }

  /** Name, size and type of a shared item for the UI (does not open the content). */
  fun describe(context: Context, uri: Uri): JSONObject {
    var size = -1L
    try {
      context.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst() && !cursor.isNull(0)) size = cursor.getLong(0)
      }
    } catch (_: Exception) {
    }
    return JSONObject()
      .put("uri", uri.toString())
      .put("name", displayName(context, uri) ?: "file")
      .put("size", size)
      .put("mime", context.contentResolver.getType(uri) ?: "")
  }

  /**
   * Opens every URI for reading and returns `[{fd, name, mtime} | {error}]`. The descriptors are
   * detached: the Rust side owns and closes them.
   *
   * The core needs a regular file (it announces the size up front and checks it). Providers
   * that only offer a pipe get their content spooled into the cache first - streamed, and the
   * cache file is unlinked right away so it disappears when the descriptor is closed.
   */
  fun openForSend(context: Context, urisJson: String): String {
    val uris = JSONArray(urisJson)
    val result = JSONArray()
    for (i in 0 until uris.length()) {
      val entry = JSONObject()
      try {
        val uri = Uri.parse(uris.getString(i))
        var pfd = context.contentResolver.openFileDescriptor(uri, "r") ?: throw IllegalStateException("cannot open $uri")
        val regular = try {
          OsConstants.S_ISREG(Os.fstat(pfd.fileDescriptor).st_mode)
        } catch (_: Exception) {
          false
        }
        if (!regular) {
          pfd.close()
          pfd = spool(context, uri)
        }
        entry.put("name", displayName(context, uri) ?: "file")
        lastModified(context, uri)?.let { entry.put("mtime", it) }
        entry.put("fd", pfd.detachFd())
      } catch (e: Exception) {
        Log.w(Native.TAG, "cannot open a shared item", e)
        entry.put("error", e.message ?: e.javaClass.simpleName)
      }
      result.put(entry)
    }
    return result.toString()
  }

  private fun spool(context: Context, uri: Uri): ParcelFileDescriptor {
    val dir = File(context.cacheDir, "outgoing").apply { mkdirs() }
    val file = File(dir, UUID.randomUUID().toString())
    try {
      context.contentResolver.openInputStream(uri).use { input ->
        requireNotNull(input) { "cannot read $uri" }
        file.outputStream().use { output -> input.copyTo(output, 256 * 1024) }
      }
      return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
    } finally {
      file.delete()
    }
  }

  // ------------------------------------------------------------------ receiving

  private fun mimeOf(name: String): String {
    val ext = name.substringAfterLast('.', "").lowercase()
    return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
  }

  /** Copies one file into a MediaStore collection and removes the private copy. */
  private fun publishFile(context: Context, file: File, subFolder: String?): Published {
    val mime = mimeOf(file.name)
    // Inside a received folder everything stays together under Download/.
    val (collection, base) = when {
      subFolder != null -> MediaStore.Downloads.EXTERNAL_CONTENT_URI to Environment.DIRECTORY_DOWNLOADS
      mime.startsWith("image/") -> MediaStore.Images.Media.EXTERNAL_CONTENT_URI to Environment.DIRECTORY_PICTURES
      mime.startsWith("video/") -> MediaStore.Video.Media.EXTERNAL_CONTENT_URI to Environment.DIRECTORY_MOVIES
      else -> MediaStore.Downloads.EXTERNAL_CONTENT_URI to Environment.DIRECTORY_DOWNLOADS
    }
    val relative = if (subFolder != null) "$base/$FOLDER/$subFolder" else "$base/$FOLDER"
    val values = ContentValues().apply {
      put(MediaStore.MediaColumns.DISPLAY_NAME, file.name)
      put(MediaStore.MediaColumns.MIME_TYPE, mime)
      put(MediaStore.MediaColumns.RELATIVE_PATH, relative)
      put(MediaStore.MediaColumns.IS_PENDING, 1)
    }
    val resolver = context.contentResolver
    val uri = resolver.insert(collection, values) ?: throw IllegalStateException("MediaStore refused ${file.name}")
    try {
      resolver.openOutputStream(uri).use { output ->
        requireNotNull(output) { "cannot write ${file.name}" }
        file.inputStream().use { input -> input.copyTo(output, 256 * 1024) }
      }
      resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
    } catch (e: Exception) {
      resolver.delete(uri, null, null)
      throw e
    }
    file.delete()
    return Published(uri, mime, file.name)
  }

  /** A folder name under Download/FreeDrop that does not exist yet. */
  private fun freeFolderName(name: String): String {
    val root = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), FOLDER)
    var candidate = name
    var n = 1
    while (File(root, candidate).exists()) candidate = "$name (${n++})"
    return candidate
  }

  private fun publishTree(context: Context, dir: File, relative: String, out: MutableList<Published>, errors: MutableList<String>) {
    val children = dir.listFiles()?.sortedBy { it.name } ?: emptyList()
    if (children.isEmpty()) {
      // MediaStore has no notion of an empty directory; create it directly (works on Android 11+).
      try {
        File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "$FOLDER/$relative").mkdirs()
      } catch (_: Exception) {
      }
    }
    for (child in children) {
      if (child.isDirectory) {
        publishTree(context, child, "$relative/${child.name}", out, errors)
      } else {
        try {
          out += publishFile(context, child, relative)
        } catch (e: Exception) {
          errors += "${child.name}: ${e.message}"
        }
      }
    }
    dir.delete() // only succeeds once everything inside was published
  }

  /**
   * `{id, peerName, paths}`: move a finished transfer out of the staging directory and tell the
   * user. Files that could not be published stay where the core put them.
   */
  fun publish(context: Context, request: JSONObject): String {
    val id = request.getString("id")
    val peer = request.optString("peerName")
    val paths = request.getJSONArray("paths")
    val published = ArrayList<Published>()
    val errors = ArrayList<String>()
    for (i in 0 until paths.length()) {
      val source = File(paths.getString(i))
      try {
        if (source.isDirectory) {
          publishTree(context, source, freeFolderName(source.name), published, errors)
        } else if (source.isFile) {
          published += publishFile(context, source, null)
        }
      } catch (e: Exception) {
        errors += "${source.name}: ${e.message}"
      }
    }
    if (errors.isNotEmpty()) Log.w(Native.TAG, "not published: $errors")
    received[id] = published

    val text = if (paths.length() == 1) File(paths.getString(0)).name else L.t("items", paths.length())
    Notifier.received(context, id, peer, text, openIntent(published, paths.length() == 1), errors.isNotEmpty())
    return JSONObject().put("published", published.size).put("failed", errors.size).toString()
  }

  /** One file: view it. A folder or several files: the system's Downloads view. */
  private fun openIntent(published: List<Published>, single: Boolean): Intent? {
    if (published.isEmpty()) return null
    if (single && published.size == 1) {
      val item = published[0]
      return Intent(Intent.ACTION_VIEW)
        .setDataAndType(item.uri, item.mime)
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
    }
    return Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
  }

  /** "Show" in the UI. */
  fun openReceived(context: Context, transferId: String) {
    val published = received[transferId] ?: emptyList()
    val intent = openIntent(published, published.size == 1)
      ?: Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    try {
      context.startActivity(intent)
    } catch (e: Exception) {
      // No app can show this type: fall back to the Downloads view.
      context.startActivity(Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }
  }
}

/** What another app shared with FreeDrop, waiting for the user to pick a device. */
object ShareInbox {
  private var pending: JSONObject? = null

  @Synchronized
  fun set(context: Context, text: String?, uris: List<Uri>) {
    val files = JSONArray()
    for (uri in uris) files.put(Media.describe(context, uri))
    if (text.isNullOrEmpty() && files.length() == 0) return
    pending = JSONObject().put("text", text ?: JSONObject.NULL).put("files", files)
    Native.uiEvent("android_share")
  }

  /** Returns `{text, files:[{uri,name,size,mime}]}` or "" and forgets it. */
  @Synchronized
  fun take(): String {
    val share = pending ?: return ""
    pending = null
    return share.toString()
  }
}
