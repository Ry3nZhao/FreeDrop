package app.freedrop.android

import android.content.Context
import android.util.Log
import org.json.JSONObject

/**
 * The bridge to the Rust side (src-tauri/src/android.rs).
 *
 *   Kotlin -> Rust   [start], [toCore], [clipboardCopied], [clipboardImage], [bleReceived], [bleStatus],
 *                    [bleWritten], [bleRead], [bleGone]
 *   Rust -> Kotlin   [fromCore]
 *
 * Payloads are JSON or plain strings. The core runs in this process for as long as the process
 * lives, with or without an activity.
 */
object Native {
  const val TAG = "FreeDrop"

  init {
    System.loadLibrary("freedrop_desktop_lib")
  }

  lateinit var app: Context
    private set

  /** Why the core is not running, or null. */
  @Volatile var startError: String? = null
    private set

  @JvmStatic private external fun start(config: String): String
  @JvmStatic external fun toCore(kind: String, payload: String): String
  @JvmStatic external fun clipboardCopied(text: String?, png: ByteArray?, sensitive: Boolean)
  @JvmStatic external fun clipboardImage(token: String): ByteArray?
  /** A FreeDrop advertisement was received: its manufacturer data and the sender's Bluetooth address. */
  @JvmStatic external fun bleReceived(payload: ByteArray, address: Long)
  /** What the radio does: "off" | "starting" | "on" | "failed: reason", and whether it scans. */
  @JvmStatic external fun bleStatus(advertising: String, scanning: Boolean)
  /** GATT server: `client` wrote `value` at `offset` of the characteristic. False: reject the write. */
  @JvmStatic external fun bleWritten(client: String, offset: Int, value: ByteArray): Boolean
  /** GATT server: what `client` gets when it reads the characteristic from `offset`. */
  @JvmStatic external fun bleRead(client: String, offset: Int): ByteArray?
  /** GATT server: `client` disconnected. */
  @JvmStatic external fun bleGone(client: String)

  fun start(context: Context, dataDir: String, incomingDir: String, deviceName: String) {
    app = context.applicationContext
    // Before the core: with Bluetooth discovery enabled it commands the radio while starting.
    BleRadio.init(app)
    val config = JSONObject()
      .put("dataDir", dataDir)
      .put("incomingDir", incomingDir)
      .put("deviceName", deviceName)
      .put("ble", BleRadio.enabled(app))
    val error = start(config.toString())
    startError = error.ifEmpty { null }
    if (error.isNotEmpty()) Log.e(TAG, "core did not start: $error")
  }

  /** Sends an event to the web UI, if one is open. */
  fun uiEvent(event: String, payload: Any? = null) {
    toCore("ui_event", JSONObject().put("event", event).put("payload", payload ?: JSONObject.NULL).toString())
  }

  /**
   * Called from Rust on arbitrary threads. Event kinds never throw; request kinds may, and the
   * exception becomes an error on the Rust side.
   */
  @JvmStatic
  fun fromCore(kind: String, payload: String): String {
    if (kind.startsWith("event.") || kind == "log" || kind == "locale") {
      try {
        when (kind) {
          "log" -> Log.i(TAG, payload)
          "locale" -> {
            L.setLocale(app, payload)
            ServiceController.sync(app)
          }
          "event.state" -> {
            CoreState.update(JSONObject(payload))
            ServiceController.sync(app)
            ShizukuClip.sync()
            BleRadio.sync()
          }
          "event.transfer" -> Notifier.onTransfer(app, JSONObject(payload))
          "event.incoming" -> Notifier.onIncoming(app, JSONObject(payload))
        }
      } catch (t: Throwable) {
        Log.w(TAG, "handling $kind failed", t)
      }
      return ""
    }
    return when (kind) {
      "publish" -> Media.publish(app, JSONObject(payload))
      "open_uris" -> Media.openForSend(app, payload)
      "clip.set_text" -> ClipboardBridge.setText(payload).let { "" }
      "clip.set_image" -> ClipboardBridge.setImage(payload).let { "" }
      "clip.clear" -> ClipboardBridge.clearOwn().let { "" }
      "ble.advertise" -> BleRadio.advertise(payload).let { "" }
      "ble.scan" -> BleRadio.scan(payload == "1").let { "" }
      "ble.exchange" -> BleRadio.exchange(payload)
      "ble.connectable" -> BleGatt.connectable(payload.toLong(16))
      "ble.servers" -> BleGatt.servers()
      "wifi.host" -> WifiLink.host(payload)
      "wifi.join" -> WifiLink.join(payload)
      "wifi.release" -> WifiLink.release()
      "update.device" -> Updater.device(app)
      "update.fetch" -> Updater.fetch(app, payload)
      "update.download" -> Updater.download(app, payload)
      "update.inspect" -> Updater.inspect(app, payload)
      "update.install" -> Updater.install(app, payload)
      "update.discard" -> Updater.discard(app, payload).let { "" }
      "update.notify" -> Updater.notify(app, payload).let { "" }
      "open_url" -> Updater.openUrl(app, payload).let { "" }
      "diag.device" -> Updater.deviceLine()
      "diag.log" -> Updater.recentLog()
      "ui.status" -> Ui.status(app).toString()
      "ui.action" -> Ui.action(payload).let { "" }
      "ui.take_share" -> ShareInbox.take()
      "ui.take_open" -> Ui.takeOpen()
      "ui.insets" -> Ui.insets.toString()
      "ui.open_received" -> Media.openReceived(app, payload).let { "" }
      else -> throw IllegalArgumentException("unknown request: $kind")
    }
  }
}

/** The last state the core reported; decides whether the foreground service runs and what it shows. */
object CoreState {
  @Volatile var visibility = "mine"
  @Volatile var expiresAt = 0L
  @Volatile var deviceName = ""
  @Volatile var myDevices = 0
  @Volatile var onlineMine = 0
  @Volatile var activeTransfers = 0
  @Volatile var pairing = false
  @Volatile var clipboard = false

  fun update(json: JSONObject) {
    visibility = json.optString("visibility", "mine")
    expiresAt = json.optLong("expiresAt", 0L)
    deviceName = json.optString("deviceName")
    myDevices = json.optInt("myDevices")
    onlineMine = json.optInt("onlineMine")
    activeTransfers = json.optInt("activeTransfers")
    pairing = json.optBoolean("pairing")
    clipboard = json.optBoolean("clipboard")
  }

  /**
   * The process must stay alive in the background while this device can be found (visibility
   * is not "off"), while a transfer is running and while pairing. With visibility "off" and
   * nothing in flight there is no service, no multicast lock and no notification.
   */
  val wantsService: Boolean
    get() = Native.startError == null && (visibility != "off" || activeTransfers > 0 || pairing)
}
