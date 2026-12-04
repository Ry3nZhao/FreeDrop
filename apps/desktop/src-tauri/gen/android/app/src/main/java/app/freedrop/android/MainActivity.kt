package app.freedrop.android

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import android.view.inputmethod.InputMethodManager
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.json.JSONObject
import java.lang.ref.WeakReference

class MainActivity : TauriActivity() {
  companion object {
    /** A page of the UI to open ("ime": the keyboard's settings). */
    const val EXTRA_OPEN = "app.freedrop.android.OPEN"
    /** [EXTRA_OPEN] value from the keyboard's voice button: ask for the microphone, show its settings. */
    const val OPEN_MICROPHONE = "ime-microphone"

    /** The UI is on screen: it shows requests and progress itself, so notifications stay quiet. */
    @Volatile var resumed = false
      private set

    @Volatile private var current = WeakReference<MainActivity>(null)

    fun get(): MainActivity? = current.get()
  }

  private var webView: WebView? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    current = WeakReference(this)
    handleShare(intent)
    handleOpen(intent)

    // Back: first inside the web UI (it pushes a history entry for sheets and tabs), then leave
    // the app to the background instead of destroying the window.
    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        val view = webView
        if (view != null && view.canGoBack()) view.goBack() else moveTaskToBack(true)
      }
    })

    // Edge to edge: tell the web UI how much room the system bars, the cutout and the keyboard
    // take, in CSS pixels (older WebViews do not report these as safe-area insets).
    ViewCompat.setOnApplyWindowInsetsListener(window.decorView) { view, insets ->
      val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
      val keyboard = insets.getInsets(WindowInsetsCompat.Type.ime())
      val density = resources.displayMetrics.density
      Ui.insets = JSONObject()
        .put("top", (bars.top / density).toDouble())
        .put("bottom", (bars.bottom / density).toDouble())
        .put("left", (bars.left / density).toDouble())
        .put("right", (bars.right / density).toDouble())
        .put("keyboard", (keyboard.bottom / density).toDouble())
      Native.uiEvent("android_insets", Ui.insets)
      ViewCompat.onApplyWindowInsets(view, insets)
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    this.webView = webView
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleShare(intent)
    handleOpen(intent)
  }

  /**
   * Opened to show one page: from the keyboard's settings tool, or from the system's input method
   * settings (the `.ImeSettings` alias of this activity).
   */
  private fun handleOpen(intent: Intent?) {
    if (intent == null || intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
    var page = intent.getStringExtra(EXTRA_OPEN)
      ?: if (intent.component?.className?.endsWith(".ImeSettings") == true) "ime" else null
    if (page == OPEN_MICROPHONE) {
      // The keyboard's voice input needs the microphone; only an activity can ask for it.
      page = "ime"
      if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
        requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 71)
      }
    }
    if (page != null) {
      Ui.open = page
      Native.uiEvent("android_open")
    }
    intent.removeExtra(EXTRA_OPEN)
  }

  /** FreeDrop was picked in another app's share sheet: remember what to send; the UI asks to whom. */
  private fun handleShare(intent: Intent?) {
    if (intent == null) return
    // Re-delivered after the activity was recreated: already handled.
    if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
    val uris = ArrayList<Uri>()
    when (intent.action) {
      Intent.ACTION_SEND -> IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)?.let { uris += it }
      Intent.ACTION_SEND_MULTIPLE -> IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)?.let { uris += it }
      else -> return
    }
    val text = if (uris.isEmpty()) intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString() else null
    ShareInbox.set(this, text, uris.filter { it.scheme == "content" })
    intent.action = Intent.ACTION_MAIN // do not handle it again on rotation
  }

  override fun onStart() {
    super.onStart()
    // Discovery has to work while the UI is visible even with visibility "off" (to send).
    NetState.acquire(this, "activity")
    ServiceController.sync(this)
  }

  override fun onStop() {
    NetState.release(this, "activity")
    super.onStop()
  }

  override fun onResume() {
    super.onResume()
    resumed = true
    Notifier.onForeground(this)
    Native.uiEvent("android_status") // permissions may have changed in system settings
  }

  override fun onPause() {
    resumed = false
    super.onPause()
  }

  override fun onWindowFocusChanged(hasFocus: Boolean) {
    super.onWindowFocusChanged(hasFocus)
    ClipboardBridge.appFocused = hasFocus
    // With focus the app may read the clipboard: pick up what was copied just before.
    if (hasFocus) {
      try {
        ClipboardBridge.readIfNew(ClipboardBridge.Source.FOCUS, force = false)
      } catch (t: Throwable) {
        Log.w(Native.TAG, "clipboard check failed", t)
      }
    }
  }

  override fun onDestroy() {
    if (current.get() === this) current = WeakReference(null)
    super.onDestroy()
  }
}

/** Requests from the web UI (`android_call` with a `ui.*` kind). */
object Ui {
  private const val PREFS = "freedrop"

  @Volatile var insets: JSONObject = JSONObject()

  private fun asked(context: Context, permission: String) =
    context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean("asked:$permission", false)

  /** "granted" | "denied" (can ask) | "blocked" (only system settings can change it) */
  private fun permissionState(context: Context, permission: String): String {
    if (ContextCompat.checkSelfPermission(context, permission) == PackageManager.PERMISSION_GRANTED) return "granted"
    val activity = MainActivity.get()
    val canAsk = !asked(context, permission) || (activity != null && ActivityCompat.shouldShowRequestPermissionRationale(activity, permission))
    return if (canAsk) "denied" else "blocked"
  }

  fun status(context: Context): JSONObject {
    val notifications = when {
      Build.VERSION.SDK_INT >= 33 -> permissionState(context, Manifest.permission.POST_NOTIFICATIONS)
      NotificationManagerCompat.from(context).areNotificationsEnabled() -> "granted"
      else -> "blocked"
    }
    val nearby = if (Build.VERSION.SDK_INT >= 33) permissionState(context, Manifest.permission.NEARBY_WIFI_DEVICES) else "not_needed"
    val power = context.getSystemService(Context.POWER_SERVICE) as PowerManager
    return JSONObject()
      .put("sdk", Build.VERSION.SDK_INT)
      .put("notifications", notifications)
      .put("nearbyWifi", nearby)
      .put("batteryExempt", power.isIgnoringBatteryOptimizations(context.packageName))
      .put("backgroundRunning", FreeDropService.running)
      .put("shizuku", ShizukuClip.status())
      .put("shizukuActive", ShizukuClip.active)
      .put("shizukuError", ShizukuClip.lastError ?: JSONObject.NULL)
      .put("coreError", Native.startError ?: JSONObject.NULL)
      .put("ble", BleRadio.status())
      .put("ime", imeStatus(context))
  }

  /** The FreeDrop keyboard: "default", "enabled" (but another one is in use) or "off". */
  private fun imeStatus(context: Context): String {
    val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
    val current = Settings.Secure.getString(context.contentResolver, Settings.Secure.DEFAULT_INPUT_METHOD) ?: ""
    return when {
      current.startsWith("${context.packageName}/") -> "default"
      imm.enabledInputMethodList.any { it.packageName == context.packageName } -> "enabled"
      else -> "off"
    }
  }

  /** A page the UI should open (see MainActivity.EXTRA_OPEN), taken once. */
  @Volatile var open: String? = null

  fun takeOpen(): String = synchronized(this) { (open ?: "").also { open = null } }

  private fun request(activity: MainActivity, permission: String) {
    activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putBoolean("asked:$permission", true).apply()
    activity.requestPermissions(arrayOf(permission)) {
      ServiceController.sync(activity) // the status notification can appear now
      Native.uiEvent("android_status")
    }
  }

  private fun appSettings(activity: MainActivity) {
    activity.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${activity.packageName}")))
  }

  fun action(name: String) {
    val activity = MainActivity.get() ?: throw IllegalStateException("no window")
    activity.runOnUiThread {
      try {
        when (name) {
          "notifications" -> when {
            Build.VERSION.SDK_INT >= 33 && permissionState(activity, Manifest.permission.POST_NOTIFICATIONS) == "denied" ->
              request(activity, Manifest.permission.POST_NOTIFICATIONS)
            else -> activity.startActivity(
              Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName),
            )
          }
          "nearby_wifi" -> when {
            Build.VERSION.SDK_INT >= 33 && permissionState(activity, Manifest.permission.NEARBY_WIFI_DEVICES) == "denied" ->
              request(activity, Manifest.permission.NEARBY_WIFI_DEVICES)
            else -> appSettings(activity)
          }
          // The system's own yes/no dialog for exempting this app from battery optimisation.
          "battery" -> {
            val power = activity.getSystemService(Context.POWER_SERVICE) as PowerManager
            val intent = if (power.isIgnoringBatteryOptimizations(activity.packageName)) {
              Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
            } else {
              Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${activity.packageName}"))
            }
            try {
              activity.startActivity(intent)
            } catch (_: Exception) {
              activity.startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
            }
          }
          "shizuku" -> when (ShizukuClip.status()) {
            "not_authorized" -> ShizukuClip.requestPermission()
            "not_running" -> ShizukuClip.openManager(activity)
            "authorized" -> ShizukuClip.sync()
            else -> Unit
          }
          "bluetooth" -> BleRadio.requestPermissions(activity)
          "app_settings" -> appSettings(activity)
          // Turning a keyboard on is the user's own step in system settings.
          "ime_enable" -> activity.startActivity(Intent(Settings.ACTION_INPUT_METHOD_SETTINGS))
          "ime_pick" -> (activity.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager).showInputMethodPicker()
        }
      } catch (e: Exception) {
        Log.w(Native.TAG, "action $name failed", e)
      }
    }
  }
}
