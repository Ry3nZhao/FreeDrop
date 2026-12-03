package app.freedrop.android

import android.app.Application
import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import java.io.File

/**
 * Starts the core once per process, before any activity or service: the process may be
 * (re)started by the system for the foreground service alone, and it must be able to receive
 * then, without a window.
 */
class FreeDropApp : Application() {
  override fun onCreate() {
    super.onCreate()
    L.init(this)
    // The keyboard's own process (docs/IME-BRIDGE.md) loads only its small library.
    if (Application.getProcessName().endsWith(":ime")) return
    Notifier.createChannels(this)
    // Staging area for received files; Media.publish moves them into the shared collections.
    val incoming = File(getExternalFilesDir(null) ?: filesDir, "incoming")
    incoming.mkdirs()
    // Before the core: it reports its state (and may write the clipboard) as soon as it runs.
    ClipboardBridge.init(this)
    ShizukuClip.init(this)
    Native.start(this, File(filesDir, "core").path, incoming.path, deviceName())
  }

  private fun deviceName(): String {
    val named = try {
      Settings.Global.getString(contentResolver, "device_name")
    } catch (_: Exception) {
      null
    }
    return named?.takeIf { it.isNotBlank() } ?: Build.MODEL ?: "Android"
  }
}

/**
 * What mDNS needs from the system while somebody wants discovery to work (the foreground
 * service, or the activity while it is on screen):
 *
 *  - a `WifiManager.MulticastLock`: without it most Wi-Fi chipsets drop incoming multicast
 *    frames to save power, so other devices' announcements and queries never arrive;
 *  - a connectivity callback, so that after a Wi-Fi reconnect or an address change the core
 *    announces again and re-checks the devices it knew.
 *
 * Both are released when nobody holds them, which is the state with visibility "off" and the
 * app in the background.
 */
object NetState {
  private val holders = HashSet<String>()
  private var lock: WifiManager.MulticastLock? = null
  private var callback: ConnectivityManager.NetworkCallback? = null
  private val handler = Handler(Looper.getMainLooper())
  private val notifyCore = Runnable {
    try {
      Native.toCore("network_changed", "")
    } catch (t: Throwable) {
      Log.w(Native.TAG, "network_changed failed", t)
    }
  }

  @Synchronized
  fun acquire(context: Context, who: String) {
    if (!holders.add(who) || holders.size > 1) return
    val app = context.applicationContext
    try {
      val wifi = app.getSystemService(Context.WIFI_SERVICE) as WifiManager
      lock = wifi.createMulticastLock("freedrop-mdns").apply {
        setReferenceCounted(false)
        acquire()
      }
    } catch (e: Exception) {
      Log.w(Native.TAG, "cannot take the multicast lock", e)
    }
    try {
      val cm = app.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
      val request = NetworkRequest.Builder()
        .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
        .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
        .build()
      val cb = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = changed()
        override fun onLost(network: Network) = changed()
        override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) = changed()
      }
      cm.registerNetworkCallback(request, cb)
      callback = cb
    } catch (e: Exception) {
      Log.w(Native.TAG, "cannot watch the network", e)
    }
  }

  @Synchronized
  fun release(context: Context, who: String) {
    if (!holders.remove(who) || holders.isNotEmpty()) return
    try {
      lock?.takeIf { it.isHeld }?.release()
    } catch (_: Exception) {
    }
    lock = null
    callback?.let {
      try {
        val cm = context.applicationContext.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        cm.unregisterNetworkCallback(it)
      } catch (_: Exception) {
      }
    }
    callback = null
    handler.removeCallbacks(notifyCore)
  }

  /** Several callbacks arrive for one change (available, link properties, ...): report once. */
  private fun changed() {
    handler.removeCallbacks(notifyCore)
    handler.postDelayed(notifyCore, 1500)
  }
}
