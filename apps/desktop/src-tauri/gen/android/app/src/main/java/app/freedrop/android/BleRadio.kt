package app.freedrop.android

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.Application
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.bluetooth.le.AdvertiseCallback
import android.bluetooth.le.AdvertiseData
import android.bluetooth.le.AdvertiseSettings
import android.bluetooth.le.BluetoothLeScanner
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelUuid
import android.os.SystemClock
import android.util.Log
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import org.json.JSONObject

/**
 * The Bluetooth LE radio of the core's "ble" discovery backend (crate `freedrop-ble`, module
 * `bridge`): it advertises the payload the core hands over and reports FreeDrop advertisements
 * of other devices back. What the bytes mean is the core's business; see docs/PROTOCOL.md §11.
 *
 * The core only says what it wants ([advertise], [scan]). Whether that is possible changes
 * underneath it - Bluetooth is switched off and on, the permission is granted later, the window
 * comes and goes - so the wishes are remembered and [reconcile] makes the radio match
 * them whenever something changed. All state is confined to the main thread, which is also
 * where the system delivers the advertising and scan callbacks.
 *
 * While it advertises it also accepts connections, if it may ([BleGatt]): that is how another
 * device asks this one for its network address. Without the permission to connect the
 * advertisement goes out as before, not connectable.
 *
 * Off unless enabled (see [enabled]): the core is then started without this backend and nothing
 * here touches the radio.
 */
@SuppressLint("MissingPermission") // checked in blocker(); calls are wrapped for the races that remain
object BleRadio {
  /** Bluetooth SIG test company identifier and first payload byte; see `freedrop-ble::advert`. */
  private const val COMPANY_ID = 0xFFFF
  private const val MAGIC = 0xFD.toByte()

  private const val PREFS = "freedrop"
  private const val KEY_ENABLED = "ble"
  /** `adb shell am start -n app.freedrop.android/.MainActivity --es freedrop.ble on|off|status` */
  private const val DEBUG_EXTRA = "freedrop.ble"
  private const val PERMISSION_REQUEST = 0xB1E

  /** After a failure the system reported, try again this much later. */
  private const val RETRY_MS = 60_000L
  /**
   * Nothing is started for this long after Bluetooth came on. A scan started in the same
   * instant registers fine and then never reports anything (seen on HyperOS, Android 16).
   */
  private const val SETTLE_MS = 3_000L
  /** While Bluetooth is off and something is wanted, look again this often (see [reconcile]). */
  private const val RECHECK_MS = 15_000L
  /**
   * Android downgrades a scan that has been running for a long time (after about half an hour
   * it only listens in on other apps' scans). A window that stays open that long gets a fresh
   * scan well before.
   */
  private const val SCAN_REFRESH_MS = 20 * 60_000L
  /** The system ignores an app that starts more than 5 scans in 30 seconds. Stay below. */
  private const val SCAN_BUDGET = 4
  private const val SCAN_BUDGET_MS = 30_000L

  private val main = Handler(Looper.getMainLooper())
  private lateinit var app: Context

  // What the core wants.
  private var engaged = false
  private var payload: ByteArray? = null
  private var scanWanted = false

  // What the radio does.
  private var advert: Advert? = null
  private var advertFailure: Failure? = null
  private var advertBlocker: String? = null
  private var scan: Scan? = null
  private var scanBlocker: String? = null
  private var scanRetryAt = 0L
  private var settleUntil = 0L
  private val scanStarts = ArrayDeque<Long>()
  /**
   * Callbacks nothing here uses any more but which the Bluetooth stack may still know, because
   * they could not be stopped while Bluetooth was "off". On some devices (seen on HyperOS,
   * Android 16) switching Bluetooth off leaves Low Energy running: an advertisement stays on
   * air, and starting a new one afterwards would put the same payload out twice, from two
   * addresses. They are stopped for good as soon as Bluetooth is usable again.
   */
  private val leftoverAdverts = ArrayList<Advert>()
  private val leftoverScans = ArrayList<Scan>()
  private var startedActivities = 0
  private var reported = ""

  private class Failure(val payload: ByteArray, val reason: String, val retryAt: Long)

  private class Advert(val payload: ByteArray, val connectable: Boolean) : AdvertiseCallback() {
    var onAir = false

    override fun onStartSuccess(settingsInEffect: AdvertiseSettings) {
      if (advert !== this) return
      onAir = true
      report()
    }

    override fun onStartFailure(errorCode: Int) {
      if (advert !== this) return
      advert = null
      val (reason, permanent) = when (errorCode) {
        ADVERTISE_FAILED_DATA_TOO_LARGE -> "the advertisement is too large" to true
        ADVERTISE_FAILED_TOO_MANY_ADVERTISERS -> "too many apps are advertising" to false
        ADVERTISE_FAILED_FEATURE_UNSUPPORTED -> "this device cannot advertise" to true
        ADVERTISE_FAILED_ALREADY_STARTED -> "the advertisement was already started" to false
        else -> "the Bluetooth stack reported error $errorCode" to false
      }
      Log.w(Native.TAG, "ble: advertising failed: $reason")
      val retryAt = if (permanent) Long.MAX_VALUE else SystemClock.elapsedRealtime() + RETRY_MS
      advertFailure = Failure(payload, reason, retryAt)
      reconcile()
    }
  }

  private class Scan(val scanner: BluetoothLeScanner, val startedAt: Long) : ScanCallback() {
    override fun onScanResult(callbackType: Int, result: ScanResult) {
      if (scan === this) deliver(result)
    }

    override fun onBatchScanResults(results: MutableList<ScanResult>) {
      if (scan === this) results.forEach(::deliver)
    }

    override fun onScanFailed(errorCode: Int) {
      if (scan !== this) return
      scan = null
      Log.w(Native.TAG, "ble: scanning failed with error $errorCode")
      scanRetryAt = SystemClock.elapsedRealtime() + RETRY_MS
      reconcile()
    }
  }

  // -------------------------------------------------------------------------- set-up

  /** Whether the core is started with Bluetooth discovery. Read once per process start. */
  fun enabled(context: Context): Boolean =
    context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean(KEY_ENABLED, false)

  /** Before the core is started. Cheap: the radio is not touched until the core asks. */
  fun init(context: Context) {
    if (::app.isInitialized) return
    app = context.applicationContext
    (app as Application).registerActivityLifecycleCallbacks(object : Application.ActivityLifecycleCallbacks {
      override fun onActivityCreated(activity: Activity, state: Bundle?) = Unit
      override fun onActivityStarted(activity: Activity) {
        if (startedActivities++ == 0) windowOpen(true)
        if (engaged) reconcile()
      }
      override fun onActivityResumed(activity: Activity) {
        debugIntent(activity)
        // Back from a permission dialog or from the system settings.
        if (engaged) reconcile()
      }
      override fun onActivityPaused(activity: Activity) = Unit
      override fun onActivityStopped(activity: Activity) {
        startedActivities = maxOf(0, startedActivities - 1)
        if (startedActivities == 0) windowOpen(false)
        if (engaged) reconcile()
      }
      override fun onActivitySaveInstanceState(activity: Activity, state: Bundle) = Unit
      override fun onActivityDestroyed(activity: Activity) = Unit
    })
  }

  /** Bluetooth discovery can be set to follow the window (Settings); the core decides. */
  private fun windowOpen(open: Boolean) {
    try {
      Native.toCore("window", if (open) "1" else "0")
    } catch (t: Throwable) {
      Log.w(Native.TAG, "ble: reporting the window failed", t)
    }
  }

  /** The first command of the core: from now on Bluetooth being switched on or off matters. */
  private fun engage() {
    if (engaged) return
    engaged = true
    val receiver = object : BroadcastReceiver() {
      override fun onReceive(context: Context, intent: Intent) {
        val state = intent.getIntExtra(BluetoothAdapter.EXTRA_STATE, BluetoothAdapter.ERROR)
        if (state == BluetoothAdapter.STATE_ON || state == BluetoothAdapter.STATE_OFF) {
          Log.i(Native.TAG, "ble: Bluetooth is ${if (state == BluetoothAdapter.STATE_ON) "on" else "off"}")
          // Normally the system has stopped whatever was running and the old callbacks are
          // dead - but see leftoverAdverts.
          advert?.let { leftoverAdverts += it }
          advert = null
          BleGatt.forget()
          scan?.let { leftoverScans += it }
          scan = null
          advertFailure = null
          scanRetryAt = 0
          if (state == BluetoothAdapter.STATE_ON) settleUntil = SystemClock.elapsedRealtime() + SETTLE_MS
          reconcile()
        }
      }
    }
    // Exported: the broadcast comes from the Bluetooth stack, which is not the "system" a
    // non-exported receiver would still hear (it never arrived that way on Android 16). The
    // action is a protected one, so no other app can send it.
    ContextCompat.registerReceiver(
      app, receiver, IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED), ContextCompat.RECEIVER_EXPORTED,
    )
  }

  // -------------------------------------------------------------------------- from the core

  /** `ble.advertise`: the payload as hex digits, or empty to stop. Any thread. */
  fun advertise(hex: String) {
    val bytes = if (hex.isEmpty()) null else ByteArray(hex.length / 2) { hex.substring(it * 2, it * 2 + 2).toInt(16).toByte() }
    main.post {
      engage()
      payload = bytes
      reconcile()
    }
  }

  /** `ble.scan`: "1" to scan, anything else to stop. Any thread. */
  fun scan(on: Boolean) {
    main.post {
      engage()
      scanWanted = on
      reconcile()
    }
  }

  /** Something the radio depends on may have changed (permissions, the core's state). Any thread. */
  fun sync() {
    main.post { if (engaged) reconcile() }
  }

  // -------------------------------------------------------------------------- reconciliation

  private val reconcileTask = Runnable { reconcile() }

  private fun adapter(): BluetoothAdapter? =
    (app.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager)?.adapter

  private fun granted(permission: String) =
    ContextCompat.checkSelfPermission(app, permission) == PackageManager.PERMISSION_GRANTED

  /** Why the radio cannot be used for this right now, or null. */
  private fun blocker(adapter: BluetoothAdapter?, on: Boolean, permission: String): String? = when {
    adapter == null -> "this device has no Bluetooth"
    Build.VERSION.SDK_INT >= 31 && !granted(permission) -> "the Nearby devices permission is missing"
    !on -> "Bluetooth is off"
    else -> null
  }

  private fun reconcile() {
    main.removeCallbacks(reconcileTask)
    val now = SystemClock.elapsedRealtime()
    val adapter = adapter()
    val enabled = try {
      adapter?.isEnabled == true
    } catch (_: Exception) {
      false
    }
    // Until it has settled, Bluetooth counts as still off for everything that starts something.
    val on = enabled && now >= settleUntil
    var wakeAt = Long.MAX_VALUE
    if (enabled && !on) wakeAt = settleUntil
    if (enabled) {
      leftoverAdverts.forEach { stopAdvertising(adapter, it) }
      leftoverAdverts.clear()
      leftoverScans.forEach(::stopScanning)
      leftoverScans.clear()
    }

    // ---- advertising
    val wanted = payload
    advertBlocker = if (wanted == null) null else blocker(adapter, on, Manifest.permission.BLUETOOTH_ADVERTISE)
    val target = if (advertBlocker == null) wanted else null
    // Connections are accepted while advertising, if the permission for it is there.
    val connectable = BleGatt.serve(app, target != null && (Build.VERSION.SDK_INT < 31 || granted(Manifest.permission.BLUETOOTH_CONNECT)))
    advert?.let { current ->
      if (target == null || !current.payload.contentEquals(target) || current.connectable != connectable) {
        stopAdvertising(adapter, current)
        if (!enabled) leftoverAdverts += current
        advert = null
      }
    }
    advertFailure?.let { if (target == null || !it.payload.contentEquals(target)) advertFailure = null }
    if (target != null && advert == null) {
      val failure = advertFailure
      if (failure == null || failure.retryAt <= now) {
        advertFailure = null
        startAdvertising(adapter!!, target, connectable, now)
      }
      advertFailure?.let { wakeAt = minOf(wakeAt, it.retryAt) }
    }

    // ---- scanning
    // Only while a window is on screen. With the screen off Android delivers the results of a
    // filtered scan for a few seconds and then falls silent for minutes (measured on Android 16,
    // in both scan modes), which would make every device come and go. And nothing is lost: in
    // the background this device is found through its advertisement, and when the user opens
    // the window to send something the scan is back within a second.
    val watching = scanWanted && startedActivities > 0
    scanBlocker = when {
      !watching -> null
      // Before Android 12 scanning takes the location permission, which FreeDrop never asks for.
      Build.VERSION.SDK_INT < 31 -> "scanning needs Android 12 or later"
      else -> blocker(adapter, on, Manifest.permission.BLUETOOTH_SCAN)
    }
    val wantScan = watching && scanBlocker == null
    while (scanStarts.isNotEmpty() && now - scanStarts.first() >= SCAN_BUDGET_MS) scanStarts.removeFirst()
    val mayStart = scanStarts.size < SCAN_BUDGET
    scan?.let { current ->
      val stale = now - current.startedAt >= SCAN_REFRESH_MS
      // Rather keep an old scan for a moment than have none.
      if (!wantScan || (stale && mayStart)) {
        stopScanning(current)
        if (!enabled) leftoverScans += current
        scan = null
      } else if (stale) {
        wakeAt = minOf(wakeAt, scanStarts.first() + SCAN_BUDGET_MS)
      }
    }
    if (wantScan && scan == null) {
      when {
        scanRetryAt > now -> wakeAt = minOf(wakeAt, scanRetryAt)
        !mayStart -> wakeAt = minOf(wakeAt, scanStarts.first() + SCAN_BUDGET_MS)
        else -> startScanning(adapter!!, now)
      }
    }
    scan?.let { wakeAt = minOf(wakeAt, it.startedAt + SCAN_REFRESH_MS) }

    // Bluetooth coming back is announced by a broadcast; should it get lost, this notices.
    // Costs nothing while the device sleeps: the timer only runs while the processor does.
    if (!enabled && adapter != null && (wanted != null || watching)) wakeAt = minOf(wakeAt, now + RECHECK_MS)

    if (wakeAt != Long.MAX_VALUE) main.postDelayed(reconcileTask, maxOf(1_000L, wakeAt - now))
    report()
  }

  private fun startAdvertising(adapter: BluetoothAdapter, payload: ByteArray, connectable: Boolean, now: Long) {
    try {
      val advertiser = adapter.bluetoothLeAdvertiser
      if (advertiser == null) {
        advertFailure = Failure(payload, "this device cannot advertise", now + RETRY_MS)
        return
      }
      // Connectable when the GATT server is open. No timeout: it runs until stopped.
      // Every 100 ms ("low latency"): a Windows scanner hears only a few percent of what is
      // sent, in bursts, and at 250 ms it lost sight of this device for more than 15 s.
      val settings = AdvertiseSettings.Builder()
        .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY)
        .setTxPowerLevel(AdvertiseSettings.ADVERTISE_TX_POWER_MEDIUM)
        .setConnectable(connectable)
        .setTimeout(0)
        .build()
      // The payload fills a legacy advertisement; no room for the device name or the TX power.
      val data = AdvertiseData.Builder()
        .setIncludeDeviceName(false)
        .setIncludeTxPowerLevel(false)
        .addManufacturerData(COMPANY_ID, payload)
        .build()
      val callback = Advert(payload, connectable)
      advert = callback
      advertiser.startAdvertising(settings, data, callback)
      Log.i(Native.TAG, "ble: advertising ${payload.size} bytes${if (connectable) " (connectable)" else ""}: ${payload.joinToString("") { "%02x".format(it) }}")
    } catch (e: Exception) {
      // Bluetooth went off or the permission was revoked between the check and the call.
      Log.w(Native.TAG, "ble: cannot advertise", e)
      advert = null
      advertFailure = Failure(payload, e.message ?: e.javaClass.simpleName, now + RETRY_MS)
    }
  }

  private fun stopAdvertising(adapter: BluetoothAdapter?, callback: Advert) {
    try {
      val advertiser = adapter?.bluetoothLeAdvertiser ?: return
      advertiser.stopAdvertising(callback)
      Log.i(Native.TAG, "ble: advertising stopped")
    } catch (e: Exception) {
      Log.d(Native.TAG, "ble: stopping the advertisement: $e")
    }
  }

  private fun startScanning(adapter: BluetoothAdapter, now: Long) {
    try {
      val scanner = adapter.bluetoothLeScanner
      if (scanner == null) {
        scanRetryAt = now + RETRY_MS
        return
      }
      // Manufacturer data of our company ID starting with the magic byte: the controller drops
      // everybody else's advertisements. "Balanced" listens about a quarter of the time, which
      // hears a device advertising every 250 ms within a second or two.
      val filter = ScanFilter.Builder()
        .setManufacturerData(COMPANY_ID, byteArrayOf(MAGIC), byteArrayOf(0xFF.toByte()))
        .build()
      // And whoever advertises the FreeDrop GATT service: a device may accept connections at
      // another address than the one its payload comes from (Windows does).
      val servers = ScanFilter.Builder().setServiceUuid(ParcelUuid(BleGatt.SERVICE)).build()
      val settings = ScanSettings.Builder()
        .setScanMode(ScanSettings.SCAN_MODE_BALANCED)
        .setCallbackType(ScanSettings.CALLBACK_TYPE_ALL_MATCHES)
        .setReportDelay(0)
        .build()
      val callback = Scan(scanner, now)
      scan = callback
      scanStarts.addLast(now)
      scanner.startScan(listOf(filter, servers), settings, callback)
      Log.i(Native.TAG, "ble: scanning")
    } catch (e: Exception) {
      Log.w(Native.TAG, "ble: cannot scan", e)
      scan = null
      scanRetryAt = now + RETRY_MS
    }
  }

  private fun stopScanning(callback: Scan) {
    try {
      callback.scanner.stopScan(callback)
      Log.i(Native.TAG, "ble: scanning stopped")
    } catch (e: Exception) {
      Log.d(Native.TAG, "ble: stopping the scan: $e")
    }
  }

  private fun deliver(result: ScanResult) {
    val address = try {
      result.device.address.replace(":", "").toLong(16)
    } catch (_: Exception) {
      return
    }
    val record = result.scanRecord ?: return
    val data = record.getManufacturerSpecificData(COMPANY_ID)?.takeIf { it.isNotEmpty() && it[0] == MAGIC }
    val server = record.serviceUuids?.any { it.uuid == BleGatt.SERVICE } == true
    if (data == null && !server) return
    BleGatt.heard(address, result.device, result.isConnectable, server, result.rssi)
    if (data == null) return
    // Several lines a second per device: only with `adb shell setprop log.tag.FreeDrop VERBOSE`.
    if (Log.isLoggable(Native.TAG, Log.VERBOSE)) {
      Log.v(Native.TAG, "ble: heard ${data.size} bytes from ${result.device.address} at ${result.rssi} dBm")
    }
    try {
      Native.bleReceived(data, address)
    } catch (t: Throwable) {
      Log.w(Native.TAG, "ble: delivering an advertisement failed", t)
    }
  }

  /** `ble.exchange`: "<address as hex>:<bytes to write as hex>"; returns what was read, as hex. Core thread; blocks. */
  fun exchange(request: String): String {
    val (address, hex) = request.split(':', limit = 2).let { it[0] to it.getOrElse(1) { "" } }
    if (Build.VERSION.SDK_INT >= 31 && !granted(Manifest.permission.BLUETOOTH_CONNECT)) {
      throw IllegalStateException("the Nearby devices permission is missing")
    }
    val written = ByteArray(hex.length / 2) { hex.substring(it * 2, it * 2 + 2).toInt(16).toByte() }
    val answer = BleGatt.exchange(app, address.toLong(16), written)
    return answer.joinToString("") { "%02x".format(it) }
  }

  // -------------------------------------------------------------------------- reporting

  /** "off" | "starting" | "on" | "failed: <reason>" - mirrors `freedrop_ble::AdvertisingStatus`. */
  private fun advertising(): String {
    val current = advert
    return when {
      payload == null -> "off"
      advertBlocker != null -> "failed: $advertBlocker"
      current != null -> if (current.onAir) "on" else "starting"
      else -> "failed: ${advertFailure?.reason ?: "not started"}"
    }
  }

  private fun report() {
    val advertising = advertising()
    val scanning = scan != null
    val summary = "$advertising/$scanning/${scanBlocker ?: ""}"
    if (summary == reported) return
    reported = summary
    Log.i(Native.TAG, "ble: advertising=$advertising scanning=$scanning" + (scanBlocker?.let { " (not scanning: $it)" } ?: ""))
    try {
      Native.bleStatus(advertising, scanning)
    } catch (t: Throwable) {
      Log.w(Native.TAG, "ble: reporting the status failed", t)
    }
  }

  // -------------------------------------------------------------------------- permission, UI, debugging

  private fun missingPermissions(): Array<String> {
    if (Build.VERSION.SDK_INT < 31) return emptyArray()
    return arrayOf(Manifest.permission.BLUETOOTH_ADVERTISE, Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.BLUETOOTH_CONNECT)
      .filter { !granted(it) }
      .toTypedArray()
  }

  /** Ask for the Bluetooth half of "Nearby devices". The answer is picked up when the window resumes. */
  fun requestPermissions(activity: Activity) {
    val missing = missingPermissions()
    if (missing.isNotEmpty()) ActivityCompat.requestPermissions(activity, missing, PERMISSION_REQUEST)
  }

  /** For the UI's status request and for `--es freedrop.ble status`. Main thread. */
  fun status(): JSONObject {
    val adapter = adapter()
    val bluetooth = when {
      adapter == null -> "none"
      try { adapter.isEnabled } catch (_: Exception) { false } -> "on"
      else -> "off"
    }
    return JSONObject()
      .put("enabled", enabled(app))
      // Enabling takes effect when the process starts the core the next time.
      .put("running", engaged)
      .put("bluetooth", bluetooth)
      .put("permission", if (missingPermissions().isEmpty()) "granted" else "denied")
      .put("advertising", if (engaged) advertising() else "off")
      .put("scanning", scan != null)
      .put("connectable", advert?.connectable == true)
      .put("scanBlocker", scanBlocker ?: JSONObject.NULL)
  }

  /**
   * The switch, for now a debugging entry of debuggable builds only:
   *
   *     adb shell am start -n app.freedrop.android/.MainActivity --es freedrop.ble on
   *     adb shell am force-stop app.freedrop.android     (then start the app again)
   *
   * "on" / "off" store the setting (and "on" asks for the permission); "status" only logs.
   */
  private fun debugIntent(activity: Activity) {
    val intent = activity.intent ?: return
    val command = intent.getStringExtra(DEBUG_EXTRA) ?: return
    intent.removeExtra(DEBUG_EXTRA)
    if (app.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE == 0) return
    if (command == "on" || command == "off") {
      app.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putBoolean(KEY_ENABLED, command == "on").apply()
      if (command == "on") requestPermissions(activity)
      if ((command == "on") != engaged) Log.i(Native.TAG, "ble: switched $command; takes effect when the app is restarted")
    }
    Log.i(Native.TAG, "ble: status ${status()}")
  }
}
