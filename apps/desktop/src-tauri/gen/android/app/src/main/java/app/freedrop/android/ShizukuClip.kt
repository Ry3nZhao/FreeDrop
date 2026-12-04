package app.freedrop.android

import android.content.ClipData
import android.content.ComponentName
import android.content.Context
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.Binder
import android.os.IBinder
import android.os.Parcel
import android.os.Process
import android.util.Log
import rikka.shizuku.Shizuku
import java.lang.reflect.Method
import kotlin.system.exitProcess

/**
 * Reading the clipboard in the background, through Shizuku.
 *
 * The restriction: since Android 10 the system's ClipboardService only lets the app with input
 * focus and the default keyboard read the clipboard or receive change notifications
 * (`ClipboardService.clipboardAccessAllowed`). Callers holding the signature-level permission
 * `READ_CLIPBOARD_IN_BACKGROUND` are exempt - and the shell identity (`com.android.shell`, uid
 * 2000, what `adb shell` runs as) holds it.
 *
 * Shizuku lets an app the user approved start a small process of its own *as the shell user*
 * (or as root on rooted devices). FreeDrop starts [ClipWatcherService] that way. That process
 * registers a clipboard listener and reads new clips under the shell identity, and sends the
 * text back to the app over Binder. The app itself gains no permission; nothing is modified on
 * the system; stopping Shizuku (or revoking the authorisation in the Shizuku app) ends it.
 *
 * Limits: text only (the helper has no access to the content URIs that image clips point to),
 * and at most [ClipWatcherService.MAX_TEXT_CHARS] characters.
 */
object ShizukuClip {
  private const val MANAGER_PACKAGE = "moe.shizuku.privileged.api"
  const val PERMISSION_REQUEST = 4711

  private lateinit var app: Context
  @Volatile private var watcher: IClipWatcher? = null
  @Volatile private var binding = false
  /** Why the helper could not start although Shizuku is authorised (shown in settings). */
  @Volatile var lastError: String? = null
    private set

  /** The helper is running and reports copies. */
  val active: Boolean get() = watcher != null

  private val sink = object : IClipSink.Stub() {
    override fun onClip(text: String?, sensitive: Boolean) {
      val what = when {
        !CoreState.clipboard -> "UNCHANGED, clipboard sync is off"
        sensitive -> "SENSITIVE, marked sensitive, not read"
        text.isNullOrEmpty() -> "EMPTY, no text"
        else -> "SHARED, text, ${text.toByteArray().size} bytes"
      }
      Log.i(Native.TAG, "clipboard read (${ClipboardBridge.Source.SHIZUKU.label}): $what")
      if (CoreState.clipboard) ClipboardBridge.report(text, null, sensitive)
    }
  }

  private val args by lazy {
    Shizuku.UserServiceArgs(ComponentName(app.packageName, ClipWatcherService::class.java.name))
      .daemon(false)
      .processNameSuffix("clipwatch")
      .debuggable(BuildConfig.DEBUG)
      .version(1)
  }

  private val connection = object : ServiceConnection {
    override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
      binding = false
      if (binder == null || !binder.pingBinder()) return
      val service = IClipWatcher.Stub.asInterface(binder)
      try {
        val error = service.start(sink, Process.myUid() / 100000, ClipboardBridge.LABEL)
        if (error.isNullOrEmpty()) {
          watcher = service
          lastError = null
        } else {
          lastError = error
          Log.w(Native.TAG, "clipboard watcher could not start: $error")
        }
      } catch (e: Exception) {
        lastError = e.message
        Log.w(Native.TAG, "clipboard watcher failed", e)
      }
      changed()
    }

    override fun onServiceDisconnected(name: ComponentName?) {
      watcher = null
      binding = false
      changed()
    }
  }

  fun init(context: Context) {
    app = context.applicationContext
    try {
      Shizuku.addBinderReceivedListenerSticky { sync() }
      Shizuku.addBinderDeadListener {
        watcher = null
        binding = false
        changed()
      }
      Shizuku.addRequestPermissionResultListener { _, _ ->
        sync()
        changed()
      }
    } catch (t: Throwable) {
      Log.w(Native.TAG, "Shizuku is unavailable", t)
    }
  }

  private fun changed() {
    ServiceController.sync(app) // the notification's "Sync clipboard" action depends on `active`
    try {
      Native.uiEvent("android_status")
    } catch (_: Throwable) {
    }
  }

  /** "not_installed" | "not_running" | "not_authorized" | "authorized" */
  fun status(): String {
    val running = try {
      Shizuku.pingBinder()
    } catch (_: Throwable) {
      false
    }
    if (!running) {
      val installed = try {
        app.packageManager.getPackageInfo(MANAGER_PACKAGE, 0)
        true
      } catch (_: PackageManager.NameNotFoundException) {
        false
      }
      return if (installed) "not_running" else "not_installed"
    }
    val granted = try {
      !Shizuku.isPreV11() && Shizuku.checkSelfPermission() == PackageManager.PERMISSION_GRANTED
    } catch (_: Throwable) {
      false
    }
    return if (granted) "authorized" else "not_authorized"
  }

  /** Asks the user (Shizuku's own dialog). Returns false when Shizuku is not running. */
  fun requestPermission(): Boolean {
    return try {
      if (!Shizuku.pingBinder() || Shizuku.isPreV11()) return false
      Shizuku.requestPermission(PERMISSION_REQUEST)
      true
    } catch (t: Throwable) {
      false
    }
  }

  fun openManager(context: Context): Boolean {
    val intent = context.packageManager.getLaunchIntentForPackage(MANAGER_PACKAGE) ?: return false
    context.startActivity(intent.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK))
    return true
  }

  /** Runs the helper while clipboard sharing is on and Shizuku is authorised; stops it otherwise. */
  @Synchronized
  fun sync() {
    if (!::app.isInitialized) return
    val wanted = CoreState.clipboard && status() == "authorized"
    try {
      if (wanted && watcher == null && !binding) {
        binding = true
        Shizuku.bindUserService(args, connection)
      } else if (!wanted && (watcher != null || binding)) {
        try {
          watcher?.stop()
        } catch (_: Exception) {
        }
        watcher = null
        binding = false
        if (Shizuku.pingBinder()) Shizuku.unbindUserService(args, connection, true)
        changed()
      }
    } catch (t: Throwable) {
      binding = false
      lastError = t.message
      Log.w(Native.TAG, "Shizuku user service", t)
    }
  }
}

/**
 * Runs in a separate process started by Shizuku with the shell (or root) identity - not inside
 * the app. It talks to the system clipboard service directly; the methods used are not part
 * of the public SDK and differ between Android versions, hence the reflection.
 */
class ClipWatcherService : IClipWatcher.Stub() {
  companion object {
    const val MAX_TEXT_CHARS = 200_000
    private const val LISTENER_DESCRIPTOR = "android.content.IOnPrimaryClipChangedListener"
    private const val SHELL_PACKAGE = "com.android.shell"
  }

  private var clipboard: Any? = null
  private var listener: Any? = null
  private var sink: IClipSink? = null
  private var userId = 0
  private var ownLabel = ""

  /** `IOnPrimaryClipChangedListener` has a single one-way method, transaction 1. */
  private val listenerBinder = object : Binder() {
    override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
      if (code == IBinder.FIRST_CALL_TRANSACTION) {
        data.enforceInterface(LISTENER_DESCRIPTOR)
        clipChanged()
        return true
      }
      if (code == IBinder.INTERFACE_TRANSACTION) {
        reply?.writeString(LISTENER_DESCRIPTOR)
        return true
      }
      return super.onTransact(code, data, reply, flags)
    }
  }

  /**
   * Calls a clipboard service method whose parameter list varies by release:
   * `([listener,] String callingPackage, [String attributionTag,] int userId, [int deviceId])`.
   */
  private fun call(name: String, first: Any? = null): Any? {
    val target = clipboard ?: throw IllegalStateException("no clipboard service")
    val method: Method = target.javaClass.methods.firstOrNull { it.name == name }
      ?: throw NoSuchMethodException(name)
    var strings = 0
    var ints = 0
    val args = method.parameterTypes.map { type ->
      when {
        type == String::class.java -> if (strings++ == 0) SHELL_PACKAGE else null
        type == Int::class.javaPrimitiveType -> if (ints++ == 0) userId else 0
        first != null && type.isInstance(first) -> first
        else -> null
      }
    }
    return method.invoke(target, *args.toTypedArray())
  }

  override fun start(sink: IClipSink, userId: Int, ownLabel: String): String {
    return try {
      stop()
      this.sink = sink
      this.userId = userId
      this.ownLabel = ownLabel
      val binder = Class.forName("android.os.ServiceManager")
        .getMethod("getService", String::class.java)
        .invoke(null, Context.CLIPBOARD_SERVICE) as IBinder
      clipboard = Class.forName("android.content.IClipboard\$Stub")
        .getMethod("asInterface", IBinder::class.java)
        .invoke(null, binder)
      // A proxy around our raw binder: the service calls back into `listenerBinder.onTransact`.
      val proxy = Class.forName("$LISTENER_DESCRIPTOR\$Stub")
        .getMethod("asInterface", IBinder::class.java)
        .invoke(null, listenerBinder)
      call("addPrimaryClipChangedListener", proxy)
      listener = proxy
      ""
    } catch (t: Throwable) {
      val cause = (t as? java.lang.reflect.InvocationTargetException)?.targetException ?: t
      "${cause.javaClass.simpleName}: ${cause.message}"
    }
  }

  override fun stop() {
    val current = listener ?: return
    listener = null
    try {
      call("removePrimaryClipChangedListener", current)
    } catch (_: Throwable) {
    }
  }

  private fun clipChanged() {
    val target = sink ?: return
    try {
      val clip = call("getPrimaryClip") as? ClipData ?: return
      val description = clip.description
      if (description.label == ownLabel) return
      if (description.extras?.getBoolean("android.content.extra.IS_SENSITIVE", false) == true) {
        target.onClip(null, true)
        return
      }
      if (clip.itemCount == 0) return
      val text = clip.getItemAt(0).text?.toString() ?: return
      if (text.isEmpty() || text.length > MAX_TEXT_CHARS) return
      target.onClip(text, false)
    } catch (_: Throwable) {
      // The app went away or the service refused; the next change tries again.
    }
  }

  override fun destroy() {
    stop()
    exitProcess(0)
  }
}
