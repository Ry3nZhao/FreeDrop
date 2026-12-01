package app.freedrop.android

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.net.wifi.p2p.WifiP2pConfig
import android.net.wifi.p2p.WifiP2pGroup
import android.net.wifi.p2p.WifiP2pInfo
import android.net.wifi.p2p.WifiP2pManager
import android.os.Build
import android.os.Looper
import android.util.Log
import androidx.core.content.ContextCompat
import org.json.JSONObject
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Direct links (S2b-2, docs/PROTOCOL.md 11.6): a Wi-Fi Direct group between this phone and a
 * device that shares no network with it. The core decides when (crates/freedrop-core/src/node/link.rs)
 * and calls in through `Native.fromCore`:
 *
 *   wifi.host     {ssid, passphrase}                -> {ssid, passphrase, address, prefix, frequency}
 *   wifi.join     {ssid, passphrase, frequency, host} -> ""   once this phone has an address on it
 *   wifi.release  ""                                -> ""
 *
 * Every call blocks its (Rust-side) thread until done; the Wi-Fi Direct callbacks arrive on the
 * main looper, so these must never be called from it.
 */
@SuppressLint("MissingPermission") // checked in [check]
object WifiLink {
  private const val STEP_TIMEOUT_S = 10L
  private const val UP_TIMEOUT_MS = 25_000L
  private const val POLL_MS = 250L

  private var manager: WifiP2pManager? = null
  private var channel: WifiP2pManager.Channel? = null

  @Synchronized
  private fun channel(): Pair<WifiP2pManager, WifiP2pManager.Channel> {
    val app = Native.app
    val m = manager ?: (app.getSystemService(Context.WIFI_P2P_SERVICE) as? WifiP2pManager
      ?: throw IllegalStateException("this phone has no Wi-Fi Direct"))
    val c = channel ?: m.initialize(app, Looper.getMainLooper()) { synchronized(this) { channel = null } }
      ?: throw IllegalStateException("Wi-Fi Direct is not available")
    manager = m
    channel = c
    return m to c
  }

  private fun check() {
    check(Looper.myLooper() != Looper.getMainLooper()) { "WifiLink called on the main thread" }
    val permission = if (Build.VERSION.SDK_INT >= 33) Manifest.permission.NEARBY_WIFI_DEVICES
    else Manifest.permission.ACCESS_FINE_LOCATION
    if (ContextCompat.checkSelfPermission(Native.app, permission) != PackageManager.PERMISSION_GRANTED) {
      throw IllegalStateException(
        if (Build.VERSION.SDK_INT >= 33) "the Nearby devices permission is missing"
        else "Wi-Fi Direct needs the location permission on this Android version",
      )
    }
  }

  private fun reasonText(reason: Int) = when (reason) {
    WifiP2pManager.P2P_UNSUPPORTED -> "Wi-Fi Direct is not supported"
    WifiP2pManager.BUSY -> "Wi-Fi Direct is busy"
    WifiP2pManager.ERROR -> "Wi-Fi Direct failed (is Wi-Fi on?)"
    else -> "Wi-Fi Direct failed ($reason)"
  }

  /** Run one Wi-Fi Direct action and wait for its listener. */
  private fun action(what: String, start: (WifiP2pManager, WifiP2pManager.Channel, WifiP2pManager.ActionListener) -> Unit) {
    val (m, c) = channel()
    val done = CountDownLatch(1)
    var failure: Int? = null
    start(m, c, object : WifiP2pManager.ActionListener {
      override fun onSuccess() = done.countDown()
      override fun onFailure(reason: Int) {
        failure = reason
        done.countDown()
      }
    })
    if (!done.await(STEP_TIMEOUT_S, TimeUnit.SECONDS)) throw IllegalStateException("$what timed out")
    failure?.let { throw IllegalStateException("$what: ${reasonText(it)}") }
  }

  private fun group(): WifiP2pGroup? {
    val (m, c) = channel()
    val done = CountDownLatch(1)
    var result: WifiP2pGroup? = null
    m.requestGroupInfo(c) { group ->
      result = group
      done.countDown()
    }
    done.await(STEP_TIMEOUT_S, TimeUnit.SECONDS)
    return result
  }

  private fun info(): WifiP2pInfo? {
    val (m, c) = channel()
    val done = CountDownLatch(1)
    var result: WifiP2pInfo? = null
    m.requestConnectionInfo(c) { info ->
      result = info
      done.countDown()
    }
    done.await(STEP_TIMEOUT_S, TimeUnit.SECONDS)
    return result
  }

  /** This phone's IPv4 address on the interface of `group`, with its prefix length. */
  private fun localAddress(group: WifiP2pGroup): Pair<Inet4Address, Int>? {
    val name = group.`interface` ?: return null
    val nif = NetworkInterface.getByName(name) ?: return null
    return nif.interfaceAddresses
      .firstOrNull { it.address is Inet4Address }
      ?.let { it.address as Inet4Address to it.networkPrefixLength.toInt() }
  }

  private fun leave() {
    if (group() != null) {
      try {
        action("leaving the Wi-Fi Direct group") { m, c, l -> m.removeGroup(c, l) }
      } catch (e: Exception) {
        Log.w(Native.TAG, "leaving the Wi-Fi Direct group failed", e)
      }
    }
  }

  @Synchronized
  fun host(payload: String): String {
    check()
    val request = JSONObject(payload)
    val ssid = request.getString("ssid")
    val passphrase = request.getString("passphrase")
    // Our own group from before is reused as it is; anything else goes first.
    val existing = group()
    if (existing != null && !(existing.isGroupOwner && existing.networkName == ssid)) leave()
    if (existing == null || !existing.isGroupOwner || existing.networkName != ssid) {
      val config = WifiP2pConfig.Builder()
        .setNetworkName(ssid)
        .setPassphrase(passphrase)
        .setGroupOperatingBand(WifiP2pConfig.GROUP_OWNER_BAND_AUTO)
        .build()
      action("starting a Wi-Fi Direct group") { m, c, l -> m.createGroup(c, config, l) }
    }
    val deadline = System.currentTimeMillis() + UP_TIMEOUT_MS
    while (true) {
      val group = group()
      val address = group?.takeIf { it.isGroupOwner }?.let { localAddress(it) }
      if (group != null && address != null) {
        Log.i(Native.TAG, "hosting Wi-Fi Direct group ${group.networkName} at ${address.first.hostAddress}")
        return JSONObject()
          .put("ssid", group.networkName)
          .put("passphrase", group.passphrase)
          .put("address", address.first.hostAddress)
          .put("prefix", address.second)
          .put("frequency", group.frequency)
          .toString()
      }
      if (System.currentTimeMillis() > deadline) {
        leave()
        throw IllegalStateException("the Wi-Fi Direct group did not come up in time")
      }
      Thread.sleep(POLL_MS)
    }
  }

  @Synchronized
  fun join(payload: String): String {
    check()
    val request = JSONObject(payload)
    val ssid = request.getString("ssid")
    val host = InetAddress.getByName(request.getString("host")) as? Inet4Address
      ?: throw IllegalArgumentException("the host address is not IPv4")
    val frequency = request.optInt("frequency", 0)
    val existing = group()
    if (existing != null && !existing.isGroupOwner && existing.networkName == ssid && localAddress(existing) != null) {
      return ""
    }
    if (existing != null) leave()
    val config = WifiP2pConfig.Builder()
      .setNetworkName(ssid)
      .setPassphrase(request.getString("passphrase"))
      .apply { if (frequency > 0) setGroupOperatingFrequency(frequency) else setGroupOperatingBand(WifiP2pConfig.GROUP_OWNER_BAND_AUTO) }
      .build()
    action("joining the Wi-Fi Direct group") { m, c, l -> m.connect(c, config, l) }
    // Joined once the group shows up with an address of ours next to the host's.
    val deadline = System.currentTimeMillis() + UP_TIMEOUT_MS
    while (true) {
      val group = group()
      val address = group?.takeIf { !it.isGroupOwner && it.networkName == ssid }?.let { localAddress(it) }
      if (address != null && sameSubnet(address.first, host, address.second)) {
        Log.i(Native.TAG, "joined Wi-Fi Direct group $ssid as ${address.first.hostAddress}")
        return ""
      }
      if (System.currentTimeMillis() > deadline) {
        val formed = info()?.groupFormed == true
        try {
          action("cancelling the Wi-Fi Direct connection") { m, c, l -> m.cancelConnect(c, l) }
        } catch (_: Exception) {}
        leave()
        throw IllegalStateException(
          if (formed) "joined the Wi-Fi Direct group but got no address on it" else "could not join the Wi-Fi Direct group",
        )
      }
      Thread.sleep(POLL_MS)
    }
  }

  private fun sameSubnet(a: Inet4Address, b: Inet4Address, prefix: Int): Boolean {
    val bits = prefix.coerceIn(0, 32)
    val mask = if (bits == 0) 0 else -1 shl (32 - bits)
    fun Inet4Address.int() = address.fold(0) { acc, byte -> (acc shl 8) or (byte.toInt() and 0xff) }
    return a.int() and mask == b.int() and mask
  }

  @Synchronized
  fun release(): String {
    try {
      check()
    } catch (_: Exception) {
      return "" // nothing can have been set up without the permission
    }
    leave()
    return ""
  }
}
