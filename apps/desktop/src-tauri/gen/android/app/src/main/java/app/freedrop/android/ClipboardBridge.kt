package app.freedrop.android

import android.app.Activity
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.database.MatrixCursor
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.util.Log
import android.widget.Toast
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileNotFoundException
import java.util.concurrent.Executors

/**
 * The system clipboard for the shared clipboard engine (crates/freedrop-clipboard/src/android.rs).
 *
 * Writing works at any time. Reading is what Android restricts: since Android 10 only the app
 * that has input focus (and the default keyboard) may read the clipboard or be told that it
 * changed. So this class can only see a copy
 *
 *  - while a FreeDrop window has focus ([readIfNew], called when the window gains focus, plus
 *    the change listener for copies made inside the app), or
 *  - when the user taps "Sync clipboard" on the notification ([ClipSyncActivity]).
 *
 * Copies made while FreeDrop is in the background are only seen with Shizuku ([ShizukuClip]).
 */
object ClipboardBridge {
  /**
   * Label of every clip FreeDrop writes; such clips are never reported as local copies. Any app
   * can use the same label (which then only keeps its clip from being synced); what proves a
   * clip is FreeDrop's own is [ClipMac].
   */
  const val LABEL = "FreeDrop"
  const val EXTRA_IS_SENSITIVE = "android.content.extra.IS_SENSITIVE"

  /** A copy older than this was not made "just now" and is not announced when the app opens. */
  private const val FRESH_MS = 120_000L
  private const val MAX_IMAGE_PIXELS = 40_000_000L

  enum class Outcome { SHARED, SENSITIVE, EMPTY, UNREADABLE, UNCHANGED }

  /** What made the app look at the clipboard; only used in the log. */
  enum class Source(val label: String) {
    FOCUS("window focus"),
    LISTENER("copy inside the app"),
    KEYBOARD("FreeDrop keyboard"),
    NOTIFICATION("notification button"),
    SHIZUKU("Shizuku"),
  }

  private lateinit var app: Context
  private lateinit var manager: ClipboardManager
  private val worker = Executors.newSingleThreadExecutor()

  /**
   * Whether a FreeDrop window has input focus. Without focus the change listener only fires when
   * FreeDrop's keyboard is the default keyboard (the system lets the default keyboard's app read
   * the clipboard); then copies are only read if the keyboard's "hand copies to FreeDrop" is on.
   */
  @Volatile var appFocused = false

  /** `ClipDescription.getTimestamp()` of the last clip that was looked at. */
  @Volatile private var lastStamp = 0L

  fun init(context: Context) {
    app = context.applicationContext
    manager = app.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    // Only delivered while the app may read the clipboard, i.e. while it has focus.
    manager.addPrimaryClipChangedListener {
      // In the background this is only delivered while FreeDrop's keyboard is the default one;
      // its "hand copies to FreeDrop" setting decides (read by the main process's Rust).
      if (appFocused) {
        readIfNew(Source.LISTENER, force = false)
      } else if (relayAllowed()) {
        readIfNew(Source.KEYBOARD, force = false)
      } else {
        Log.i(Native.TAG, "clipboard read (${Source.KEYBOARD.label}): not read, the keyboard does not hand copies to FreeDrop")
      }
    }
  }

  private fun relayAllowed() = try {
    Native.toCore("ime_relay", "") != "0"
  } catch (_: Throwable) {
    true
  }

  fun authority(context: Context) = "${context.packageName}.clip"

  // ------------------------------------------------------------------ reading

  /**
   * Looks at the clipboard and reports new content to the core. Without `force` only a clip
   * that is new and recent counts (so that opening the app does not announce something copied
   * an hour ago); the notification action forces. Must be called while the app has focus.
   *
   * Only the description is inspected first: fetching the content itself makes Android 12+
   * show its "pasted from your clipboard" toast.
   *
   * Every call is logged with its source and outcome (types and sizes only, never content).
   */
  fun readIfNew(source: Source, force: Boolean): Outcome {
    val description = try {
      manager.primaryClipDescription
    } catch (_: Exception) {
      null
    }
    if (description == null) {
      // Android answers a read it does not allow as if the clipboard were empty.
      return if (manager.hasPrimaryClip()) logged(source, Outcome.UNREADABLE, "refused by the system")
      else logged(source, Outcome.EMPTY, "clipboard empty or not readable")
    }
    if (description.label == LABEL) return logged(source, Outcome.UNCHANGED, "our own clip")
    val stamp = if (Build.VERSION.SDK_INT >= 26) description.timestamp else 0L
    if (!force) {
      if (stamp != 0L && stamp == lastStamp) return logged(source, Outcome.UNCHANGED, "already seen")
      lastStamp = stamp
      if (stamp != 0L && System.currentTimeMillis() - stamp > FRESH_MS) {
        return logged(source, Outcome.UNCHANGED, "copied ${(System.currentTimeMillis() - stamp) / 1000} s ago, too old")
      }
    } else {
      lastStamp = stamp
    }
    if (!CoreState.clipboard) return logged(source, Outcome.UNCHANGED, "clipboard sync is off")
    // Password managers mark their clips; such content is neither read nor shared.
    if (description.extras?.getBoolean(EXTRA_IS_SENSITIVE, false) == true) {
      report(null, null, sensitive = true)
      return logged(source, Outcome.SENSITIVE, "marked sensitive, not read")
    }
    val clip = try {
      manager.primaryClip
    } catch (_: Exception) {
      null
    } ?: return logged(source, Outcome.UNREADABLE, "refused by the system")
    if (clip.itemCount == 0) return logged(source, Outcome.EMPTY, "no items")
    val item = clip.getItemAt(0)
    val uri = item.uri
    val isImage = uri != null && ((0 until description.mimeTypeCount).any { description.getMimeType(it).startsWith("image/") })
    if (isImage) {
      worker.execute {
        val png = encodePng(uri!!)
        Log.i(Native.TAG, "clipboard read (${source.label}): image, ${png?.size ?: 0} bytes as PNG" + if (png == null) ", not shared" else "")
        report(null, png, sensitive = false)
      }
      return Outcome.SHARED
    }
    val text = item.text?.toString() ?: if (uri == null) item.coerceToText(app)?.toString() else null
    if (text.isNullOrEmpty()) return logged(source, Outcome.EMPTY, "no text")
    report(text, null, sensitive = false)
    return logged(source, Outcome.SHARED, "text, ${text.toByteArray().size} bytes")
  }

  private fun logged(source: Source, outcome: Outcome, detail: String): Outcome {
    Log.i(Native.TAG, "clipboard read (${source.label}): $outcome, $detail")
    return outcome
  }

  /** The engine only syncs PNG; whatever image format was copied is re-encoded. */
  private fun encodePng(uri: Uri): ByteArray? {
    return try {
      val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
      app.contentResolver.openInputStream(uri).use { BitmapFactory.decodeStream(it, null, bounds) }
      if (bounds.outWidth <= 0 || bounds.outWidth.toLong() * bounds.outHeight > MAX_IMAGE_PIXELS) return null
      val bitmap = app.contentResolver.openInputStream(uri).use { BitmapFactory.decodeStream(it) } ?: return null
      val out = ByteArrayOutputStream()
      bitmap.compress(Bitmap.CompressFormat.PNG, 100, out)
      bitmap.recycle()
      out.toByteArray()
    } catch (e: Exception) {
      Log.w(Native.TAG, "cannot read the copied image", e)
      null
    }
  }

  /** Called on the main thread or the worker; the core call itself is quick. */
  fun report(text: String?, png: ByteArray?, sensitive: Boolean) {
    try {
      Native.clipboardCopied(text, png, sensitive)
    } catch (t: Throwable) {
      Log.w(Native.TAG, "reporting a copy failed", t)
    }
  }

  // ------------------------------------------------------------------ writing (called from Rust)

  /** Marked with [ClipMac], so that FreeDrop's keyboard can tell it from a clip that only copies the label. */
  fun setText(text: String) {
    clearImages()
    val clip = ClipData.newPlainText(LABEL, text)
    ClipMac.mark(app, clip, text)
    manager.setPrimaryClip(clip)
  }

  /**
   * Images are offered lazily: the clip only holds a URI of [ClipProvider], and the pixels are
   * fetched from the other device when an app opens it, i.e. when the user pastes.
   */
  fun setImage(token: String) {
    clearImages()
    val uri = Uri.Builder().scheme("content").authority(authority(app)).appendPath("$token.png").build()
    manager.setPrimaryClip(ClipData(ClipDescription(LABEL, arrayOf("image/png")), ClipData.Item(uri)))
  }

  /**
   * The offer ended. The clipboard is only cleared if it can be seen to still hold our clip,
   * which Android allows while the app has focus; otherwise the text simply stays (and an
   * image URI stops working, see [ClipProvider]).
   */
  fun clearOwn() {
    clearImages()
    try {
      if (manager.primaryClipDescription?.label == LABEL) manager.clearPrimaryClip()
    } catch (_: Exception) {
    }
  }

  fun imageDir(context: Context) = File(context.cacheDir, "clip")

  private fun clearImages() {
    imageDir(app).listFiles()?.forEach { it.delete() }
  }
}

/**
 * Serves the image of a remote clipboard offer. `content://<package>.clip/<token>.png` is what
 * [ClipboardBridge.setImage] puts on the clipboard; the system grants the pasting app read
 * access to exactly that URI. The first open fetches the PNG from the offering device.
 */
class ClipProvider : ContentProvider() {
  override fun onCreate() = true

  override fun getType(uri: Uri) = "image/png"

  override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor {
    val columns = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
    val cursor = MatrixCursor(columns, 1)
    val cached = cacheFile(uri)
    cursor.addRow(columns.map { column ->
      when (column) {
        OpenableColumns.DISPLAY_NAME -> "clipboard.png"
        OpenableColumns.SIZE -> if (cached.isFile) cached.length() else null
        else -> null
      }
    })
    return cursor
  }

  private fun token(uri: Uri): String {
    val token = uri.lastPathSegment?.removeSuffix(".png") ?: ""
    if (token.isEmpty() || !token.all { it in '0'..'9' || it in 'a'..'f' }) throw FileNotFoundException("bad clipboard URI")
    return token
  }

  private fun cacheFile(uri: Uri) = File(ClipboardBridge.imageDir(context!!), "${token(uri)}.png")

  @Synchronized
  override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
    if (mode != "r") throw FileNotFoundException("read only")
    val file = cacheFile(uri)
    if (!file.isFile) {
      // Blocks this binder thread while the image travels; null once the offer expired.
      val data = Native.clipboardImage(token(uri)) ?: throw FileNotFoundException("this clipboard image has expired")
      file.parentFile?.mkdirs()
      file.writeBytes(data)
    }
    return ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
  }

  override fun insert(uri: Uri, values: ContentValues?): Uri? = null
  override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0
  override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = 0
}

/**
 * The fallback for reading the clipboard without Shizuku: started from the notification's
 * "Sync clipboard" action, this invisible activity takes focus for a moment (which is what
 * permits the read), reports the clipboard to the core and finishes.
 */
class ClipSyncActivity : Activity() {
  private var done = false

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    // If focus never arrives (e.g. the keyguard is up), do not linger.
    window.decorView.postDelayed({
      if (!done) {
        Log.i(Native.TAG, "clipboard read (${ClipboardBridge.Source.NOTIFICATION.label}): ${ClipboardBridge.Outcome.UNREADABLE}, never got focus")
        finishWith(ClipboardBridge.Outcome.UNREADABLE)
      }
    }, 3000)
  }

  override fun onWindowFocusChanged(hasFocus: Boolean) {
    super.onWindowFocusChanged(hasFocus)
    if (!hasFocus || done) return
    finishWith(ClipboardBridge.readIfNew(ClipboardBridge.Source.NOTIFICATION, force = true))
  }

  private fun finishWith(outcome: ClipboardBridge.Outcome) {
    done = true
    val key = when (outcome) {
      ClipboardBridge.Outcome.SHARED -> "clip.synced"
      ClipboardBridge.Outcome.SENSITIVE -> "clip.sensitive"
      ClipboardBridge.Outcome.EMPTY, ClipboardBridge.Outcome.UNCHANGED -> "clip.empty"
      ClipboardBridge.Outcome.UNREADABLE -> "clip.unreadable"
    }
    Toast.makeText(applicationContext, L.t(key), Toast.LENGTH_SHORT).show()
    finish()
  }
}
