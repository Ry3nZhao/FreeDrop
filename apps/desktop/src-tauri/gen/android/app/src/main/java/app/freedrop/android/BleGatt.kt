package app.freedrop.android

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattServer
import android.bluetooth.BluetoothGattServerCallback
import android.bluetooth.BluetoothGattService
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.content.Context
import android.os.Build
import android.os.SystemClock
import android.util.Log
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * The connection half of the Bluetooth radio: the GATT exchange through which a device seen in
 * an advertisement is asked how to reach it over a network (crate `freedrop-ble`, module `gatt`;
 * docs/PROTOCOL.md §11.3). One service with one characteristic; a client writes a request to it
 * and reads the answer back. What the bytes mean is the core's business - the server passes
 * every write and read on to it, the client carries one write and one read.
 *
 * Nothing here is trusted with anything and nothing is paired.
 */
@SuppressLint("MissingPermission") // BleRadio only gets here with BLUETOOTH_CONNECT granted
object BleGatt {
  val SERVICE: UUID = UUID.fromString("6f3d1f00-8c1e-4b6a-9d3e-2a7c5e41fd01")
  private val CHARACTERISTIC: UUID = UUID.fromString("6f3d1f00-8c1e-4b6a-9d3e-2a7c5e41fd02")

  /** One exchange as a client takes this long at most, attempts included. */
  private const val EXCHANGE_MS = 8_000L
  /** Large enough for a request and an answer in one packet each. */
  private const val MTU = 247
  /** Advertisers are forgotten this long after they were last heard. */
  private const val PEER_MEMORY_MS = 30_000L

  // ------------------------------------------------------------------------ advertisers heard

  private class Peer(val device: BluetoothDevice, var connectable: Boolean, var server: Boolean, var rssi: Int, var heardAt: Long)

  private val peers = HashMap<Long, Peer>()

  /** From the scan: `address` sent a FreeDrop advertisement or one carrying [SERVICE]. */
  fun heard(address: Long, device: BluetoothDevice, connectable: Boolean, server: Boolean, rssi: Int) {
    val now = SystemClock.elapsedRealtime()
    synchronized(peers) {
      peers.values.removeAll { now - it.heardAt >= PEER_MEMORY_MS }
      val peer = peers.getOrPut(address) { Peer(device, connectable, server, rssi, now) }
      peer.connectable = peer.connectable || connectable
      peer.server = peer.server || server
      peer.rssi = rssi
      peer.heardAt = now
    }
  }

  /** `ble.connectable`: "1", "0", or "" if nothing is known about the address. */
  fun connectable(address: Long): String =
    synchronized(peers) { peers[address]?.let { if (it.connectable) "1" else "0" } ?: "" }

  /** `ble.servers`: addresses advertising [SERVICE], nearest first, as hex separated by commas. */
  fun servers(): String {
    val now = SystemClock.elapsedRealtime()
    return synchronized(peers) {
      peers.entries
        .filter { it.value.server && it.value.connectable && now - it.value.heardAt < PEER_MEMORY_MS }
        .sortedByDescending { it.value.rssi }
        .joinToString(",") { "%012x".format(it.key) }
    }
  }

  // ------------------------------------------------------------------------ server

  private var server: BluetoothGattServer? = null

  val serving: Boolean
    get() = server != null

  private val serverCallback = object : BluetoothGattServerCallback() {
    override fun onConnectionStateChange(device: BluetoothDevice, status: Int, newState: Int) {
      if (newState == BluetoothProfile.STATE_DISCONNECTED) {
        try {
          Native.bleGone(device.address)
        } catch (t: Throwable) {
          Log.w(Native.TAG, "ble: gatt: reporting a disconnect failed", t)
        }
      }
    }

    override fun onCharacteristicWriteRequest(
      device: BluetoothDevice, requestId: Int, characteristic: BluetoothGattCharacteristic,
      preparedWrite: Boolean, responseNeeded: Boolean, offset: Int, value: ByteArray?,
    ) {
      // The pieces of a long ("prepared") write are taken as they come; the core checks that
      // they arrive in order and only looks at the whole when the client reads.
      val accepted = characteristic.uuid == CHARACTERISTIC && try {
        Native.bleWritten(device.address, offset, value ?: ByteArray(0))
      } catch (t: Throwable) {
        Log.w(Native.TAG, "ble: gatt: handling a write failed", t)
        false
      }
      if (responseNeeded) {
        val status = if (accepted) BluetoothGatt.GATT_SUCCESS else BluetoothGatt.GATT_INVALID_ATTRIBUTE_LENGTH
        respond(device, requestId, status, offset, value)
      }
    }

    override fun onExecuteWrite(device: BluetoothDevice, requestId: Int, execute: Boolean) {
      respond(device, requestId, BluetoothGatt.GATT_SUCCESS, 0, null)
    }

    override fun onCharacteristicReadRequest(
      device: BluetoothDevice, requestId: Int, offset: Int, characteristic: BluetoothGattCharacteristic,
    ) {
      val value = if (characteristic.uuid != CHARACTERISTIC) null else try {
        Native.bleRead(device.address, offset)
      } catch (t: Throwable) {
        Log.w(Native.TAG, "ble: gatt: handling a read failed", t)
        null
      }
      if (value == null) respond(device, requestId, BluetoothGatt.GATT_FAILURE, offset, null)
      else respond(device, requestId, BluetoothGatt.GATT_SUCCESS, offset, value)
    }
  }

  private fun respond(device: BluetoothDevice, requestId: Int, status: Int, offset: Int, value: ByteArray?) {
    try {
      server?.sendResponse(device, requestId, status, offset, value)
    } catch (e: Exception) {
      Log.d(Native.TAG, "ble: gatt: answering ${device.address}: $e")
    }
  }

  /** Open the server (true) or close it. Main thread. Returns whether it is open afterwards. */
  fun serve(context: Context, on: Boolean): Boolean {
    if (!on) {
      server?.let {
        try {
          it.close()
        } catch (e: Exception) {
          Log.d(Native.TAG, "ble: gatt: closing the server: $e")
        }
        Log.i(Native.TAG, "ble: gatt: server closed")
      }
      server = null
      return false
    }
    if (server != null) return true
    try {
      val manager = context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager ?: return false
      val opened = manager.openGattServer(context, serverCallback) ?: return false
      val service = BluetoothGattService(SERVICE, BluetoothGattService.SERVICE_TYPE_PRIMARY)
      service.addCharacteristic(
        BluetoothGattCharacteristic(
          CHARACTERISTIC,
          BluetoothGattCharacteristic.PROPERTY_READ or BluetoothGattCharacteristic.PROPERTY_WRITE,
          BluetoothGattCharacteristic.PERMISSION_READ or BluetoothGattCharacteristic.PERMISSION_WRITE,
        ),
      )
      if (!opened.addService(service)) {
        opened.close()
        Log.w(Native.TAG, "ble: gatt: the service was refused")
        return false
      }
      server = opened
      Log.i(Native.TAG, "ble: gatt: server open")
    } catch (e: Exception) {
      Log.w(Native.TAG, "ble: gatt: cannot open the server", e)
    }
    return server != null
  }

  /** Bluetooth went off: the server object is dead. Main thread. */
  fun forget() {
    server = null
  }

  // ------------------------------------------------------------------------ client

  private class Attempt(val written: ByteArray) : BluetoothGattCallback() {
    val done = CountDownLatch(1)
    @Volatile var answer: ByteArray? = null
    @Volatile var error: String? = null

    private fun fail(reason: String) {
      if (answer == null && error == null) error = reason
      done.countDown()
    }

    override fun onConnectionStateChange(gatt: BluetoothGatt, status: Int, newState: Int) {
      when {
        newState == BluetoothProfile.STATE_CONNECTED && status == BluetoothGatt.GATT_SUCCESS ->
          if (!gatt.requestMtu(MTU) && !gatt.discoverServices()) fail("service discovery could not be started")
        newState == BluetoothProfile.STATE_DISCONNECTED -> fail("the connection failed (status $status)")
      }
    }

    override fun onMtuChanged(gatt: BluetoothGatt, mtu: Int, status: Int) {
      // Whatever came of it: long values still get through in pieces.
      if (!gatt.discoverServices()) fail("service discovery could not be started")
    }

    @Suppress("DEPRECATION") // the replacements exist from Android 13 only
    override fun onServicesDiscovered(gatt: BluetoothGatt, status: Int) {
      val characteristic = gatt.getService(SERVICE)?.getCharacteristic(CHARACTERISTIC)
      if (status != BluetoothGatt.GATT_SUCCESS || characteristic == null) {
        return fail("the device does not offer the FreeDrop service")
      }
      characteristic.writeType = BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
      characteristic.value = written
      if (!gatt.writeCharacteristic(characteristic)) fail("the request could not be sent")
    }

    override fun onCharacteristicWrite(gatt: BluetoothGatt, characteristic: BluetoothGattCharacteristic, status: Int) {
      if (status != BluetoothGatt.GATT_SUCCESS) return fail("the request was not accepted (status $status)")
      if (!gatt.readCharacteristic(characteristic)) fail("the answer could not be asked for")
    }

    // On Android 13+ the framework calls the four-argument variant, whose default passes the
    // call on to this one after storing the value in the characteristic.
    @Deprecated("Deprecated in Java")
    @Suppress("DEPRECATION")
    override fun onCharacteristicRead(gatt: BluetoothGatt, characteristic: BluetoothGattCharacteristic, status: Int) {
      val value = characteristic.value
      if (status != BluetoothGatt.GATT_SUCCESS || value == null) return fail("the answer could not be read (status $status)")
      answer = value
      done.countDown()
    }
  }

  private fun device(adapter: BluetoothAdapter, address: Long): BluetoothDevice {
    synchronized(peers) { peers[address]?.let { return it.device } }
    val text = "%012X".format(address).chunked(2).joinToString(":")
    // Advertisers use random addresses; without the type the stack would assume a public one.
    return if (Build.VERSION.SDK_INT >= 33) adapter.getRemoteLeDevice(text, BluetoothDevice.ADDRESS_TYPE_RANDOM)
    else adapter.getRemoteDevice(text)
  }

  /**
   * `ble.exchange`: connect to `address`, write `written`, read the answer, disconnect. Blocks
   * the calling (core) thread; throws with the reason when it does not work out.
   */
  fun exchange(context: Context, address: Long, written: ByteArray): ByteArray {
    val adapter = (context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager)?.adapter
      ?: throw IllegalStateException("this device has no Bluetooth")
    val device = device(adapter, address)
    val deadline = SystemClock.elapsedRealtime() + EXCHANGE_MS
    var error = "the device did not answer in time"
    // A first connection attempt to a device the stack has not seen before fails now and then
    // (the notorious status 133); a second one right away usually works.
    repeat(2) {
      val left = deadline - SystemClock.elapsedRealtime()
      if (left <= 500) return@repeat
      val attempt = Attempt(written)
      val gatt = device.connectGatt(context, false, attempt, BluetoothDevice.TRANSPORT_LE)
        ?: throw IllegalStateException("Bluetooth is off")
      try {
        if (!attempt.done.await(left, TimeUnit.MILLISECONDS)) attempt.error = "the device did not answer in time"
      } finally {
        try {
          gatt.disconnect()
          gatt.close()
        } catch (e: Exception) {
          Log.d(Native.TAG, "ble: gatt: closing the connection: $e")
        }
      }
      attempt.answer?.let { return it }
      error = attempt.error ?: error
      Log.i(Native.TAG, "ble: gatt: exchange with ${device.address} failed: $error")
    }
    throw IllegalStateException(error)
  }
}
