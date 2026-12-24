package app.freedrop.android.ime

import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * The keyboard core in Rust (`libfreedrop_ime.so`, crates/freedrop-ime-android). The contract is
 * docs/IME-BRIDGE.md; this file is its Kotlin half. Loaded only in the `:ime` process.
 *
 * A returned [ByteBuffer] points into Rust memory and is valid until the next call: [Frame.read]
 * copies what has to outlive it.
 */
object ImeCore {
  const val VERSION = 6

  const val TOUCH_DOWN = 0
  const val TOUCH_MOVE = 1
  const val TOUCH_UP = 2
  const val TOUCH_CANCEL = 3

  const val BAR_PICK = 0
  const val BAR_EXPAND = 1
  const val BAR_TOOL = 2

  const val VOICE_LISTENING = 0
  const val VOICE_PARTIAL = 1
  const val VOICE_FINAL = 2
  const val VOICE_END = 3

  /** Null when the library could not be loaded (the shell then shows nothing). */
  val loadError: Throwable? = try {
    System.loadLibrary("freedrop_ime")
    null
  } catch (t: Throwable) {
    t
  }

  @JvmStatic external fun version(): Int
  @JvmStatic external fun init(configDir: String, dataDir: String, lang: String): String
  @JvmStatic external fun layers(): String
  @JvmStatic external fun openDictionary(paths: String): String
  @JvmStatic external fun refresh(): ByteBuffer?
  @JvmStatic external fun window(
    w: Int, h: Int, density: Float, fontScale: Float, insetLeft: Int, insetRight: Int, insetBottom: Int,
    hingeLeft: Int, hingeTop: Int, hingeRight: Int, hingeBottom: Int, hingeFlags: Int, night: Boolean,
    cornerRadius: Int,
  ): ByteBuffer?
  @JvmStatic external fun startInput(inputType: Int, imeOptions: Int, restarting: Boolean): ByteBuffer?
  @JvmStatic external fun finishInput(): ByteBuffer?
  @JvmStatic external fun selection(oldStart: Int, oldEnd: Int, newStart: Int, newEnd: Int, candStart: Int, candEnd: Int): ByteBuffer?
  @JvmStatic external fun touch(action: Int, pointer: Int, x: Float, y: Float, rawX: Float, rawY: Float, time: Long): ByteBuffer?
  @JvmStatic external fun tick(time: Long): ByteBuffer?
  @JvmStatic external fun bar(kind: Int, index: Int): ByteBuffer?
  @JvmStatic external fun answer(query: Int, text: String?, flag: Boolean): ByteBuffer?
  @JvmStatic external fun nodes(): ByteBuffer?
  @JvmStatic external fun nodeClick(id: Int): ByteBuffer?
  /** A text from another device that FreeDrop put on the clipboard (kept in memory only). */
  @JvmStatic external fun clipSynced(text: String, time: Long): ByteBuffer?
  /** Voice input progress: [VOICE_LISTENING], [VOICE_PARTIAL] / [VOICE_FINAL] with text, [VOICE_END]. */
  @JvmStatic external fun voice(state: Int, text: String?): ByteBuffer?
  @JvmStatic external fun save()
}

/** One action of a frame (section 4.1). */
sealed class Action {
  data class Commit(val text: String) : Action()
  data class Composing(val text: String) : Action()
  object FinishComposing : Action()
  data class DeleteBefore(val n: Int) : Action()
  data class Key(val code: Int) : Action()
  data class EditorAction(val action: Int) : Action()
  object Backspace : Action()
  data class Haptic(val kind: Int) : Action()
  object ImePicker : Action()
  object OpenSettings : Action()
  object Hide : Action()
  object LoadDictionary : Action()
  object Save : Action()
  data class QueryTextBefore(val id: Int, val n: Int) : Action()
  data class QueryCaps(val id: Int) : Action()
  data class QueryClipboard(val id: Int) : Action()
  object VoiceStart : Action()
  object VoiceStop : Action()
  /** [code] pressed with shift held: arrows extend the selection. */
  data class KeyShift(val code: Int) : Action()
  /** A key click: 0 standard, 1 delete, 2 space, 3 return. */
  data class Sound(val kind: Int) : Action()
  /** An editing command: 0 undo, 1 redo, 2 paste. */
  data class Edit(val kind: Int) : Action()
}

/** Layout section (4.3). Coordinates in pixels. */
data class KbLayout(
  val form: Int,
  val width: Float,
  val height: Float,
  val x: Float,
  val y: Float,
  val fullWindow: Boolean,
  val touch: FloatArray,
  val barTop: Float,
  val barHeight: Float,
  val barSpans: List<Pair<Float, Float>>,
  val keysTop: Float,
  val keysBottom: Float,
  val background: Int,
) {
  companion object {
    const val FLOATING = 3
  }
}

/** Candidate bar section (4.4). */
data class Bar(
  val mode: Int,
  val corrected: Boolean,
  val expandable: Boolean,
  val expanded: Boolean,
  /** The clipboard panel is open. */
  val clipboard: Boolean,
  /** The "⋯" menu is open. */
  val menu: Boolean,
  val items: List<String>,
  val tools: List<Int>,
) {
  companion object {
    const val IDLE = 0
    const val CANDIDATES = 1
    const val PREDICTIONS = 2
    /** The emoji panel: items fill the panel over the keys, the bar shows the tools. */
    const val EMOJI = 3
    const val TOOL_FLOAT = 1
    const val TOOL_DOCK = 2
    const val TOOL_SETTINGS = 3
    const val TOOL_HIDE = 4
    const val TOOL_CLIPBOARD = 5
    const val TOOL_MORE = 6
    const val TOOL_KEYBOARD = 7
    const val TOOL_DELETE = 8
    const val TOOL_UNDO = 9
    const val TOOL_REDO = 10
    const val TOOL_PASTE = 11

    /** Tools drawn from the bar's left end, in order; the rest go to the right end. */
    fun onLeft(t: Int) = t == TOOL_CLIPBOARD || t == TOOL_KEYBOARD || t == TOOL_UNDO || t == TOOL_REDO || t == TOOL_PASTE
  }
}

class Frame(
  val flags: Int,
  val wakeAt: Long,
  val actions: List<Action>,
  val layout: KbLayout?,
  val bar: Bar?,
  /** Palette (4.5): bg, key, function key, pressed, ink, faint, shadow, accent, on accent, bar. */
  val palette: IntArray?,
  /** The draw list, copied out of Rust memory, positioned at its first operation. */
  val ops: ByteBuffer?,
) {
  val degraded get() = flags and DEGRADED != 0
  val nodesChanged get() = flags and NODES != 0

  companion object {
    const val MAGIC = 0x424B4446
    const val REDRAW = 1
    const val LAYOUT = 2
    const val BAR = 4
    const val NODES = 8
    const val DEGRADED = 16

    fun read(src: ByteBuffer?): Frame? {
      val b = src?.order(ByteOrder.LITTLE_ENDIAN) ?: return null
      if (b.int != MAGIC) return null
      if (b.short.toInt() and 0xffff != ImeCore.VERSION) return null
      val flags = b.short.toInt() and 0xffff
      val wakeAt = b.long
      val n = b.u16()
      val actions = ArrayList<Action>(n)
      repeat(n) {
        actions += when (val op = b.u8()) {
          1 -> Action.Commit(b.str())
          2 -> Action.Composing(b.str())
          3 -> Action.FinishComposing
          4 -> Action.DeleteBefore(b.u16())
          5 -> Action.Key(b.u16())
          6 -> Action.EditorAction(b.u16())
          7 -> Action.Backspace
          8 -> Action.Haptic(b.u8())
          9 -> Action.ImePicker
          10 -> Action.OpenSettings
          11 -> Action.Hide
          12 -> Action.LoadDictionary
          13 -> Action.Save
          20 -> Action.QueryTextBefore(b.u8(), b.u16())
          21 -> Action.QueryCaps(b.u8())
          22 -> Action.QueryClipboard(b.u8())
          23 -> Action.VoiceStart
          24 -> Action.VoiceStop
          25 -> Action.KeyShift(b.u16())
          26 -> Action.Sound(b.u8())
          27 -> Action.Edit(b.u8())
          else -> error("unknown action $op")
        }
      }
      val layout = if (flags and LAYOUT != 0) {
        val form = b.u8()
        val w = b.float
        val h = b.float
        val x = b.float
        val y = b.float
        val full = b.u8() != 0
        val touch = floatArrayOf(b.float, b.float, b.float, b.float)
        val barTop = b.float
        val barH = b.float
        val spans = List(b.u8()) { b.float to b.float }
        KbLayout(form, w, h, x, y, full, touch, barTop, barH, spans, b.float, b.float, b.int)
      } else null
      val bar = if (flags and BAR != 0) {
        val mode = b.u8()
        val f = b.u8()
        val items = List(b.u16()) { b.str() }
        val tools = List(b.u8()) { b.u8() }
        Bar(mode, f and 1 != 0, f and 2 != 0, f and 4 != 0, f and 8 != 0, f and 16 != 0, items, tools)
      } else null
      var palette: IntArray? = null
      var ops: ByteBuffer? = null
      if (flags and REDRAW != 0) {
        palette = IntArray(b.u8()) { b.int }
        val copy = ByteArray(b.remaining())
        b.get(copy)
        ops = ByteBuffer.wrap(copy).order(ByteOrder.LITTLE_ENDIAN)
      }
      return Frame(flags, wakeAt, actions, layout, bar, palette, ops)
    }
  }
}

/** Accessibility node (4.6). */
class Node(val id: Int, val l: Float, val t: Float, val r: Float, val b: Float, val label: String)

fun readNodes(src: ByteBuffer?): List<Node> {
  val b = src?.order(ByteOrder.LITTLE_ENDIAN) ?: return emptyList()
  return List(b.u16()) { Node(b.int, b.float, b.float, b.float, b.float, b.str()) }
}

internal fun ByteBuffer.u8() = get().toInt() and 0xff
internal fun ByteBuffer.u16() = short.toInt() and 0xffff
internal fun ByteBuffer.str(): String {
  val n = u16()
  val bytes = ByteArray(n)
  get(bytes)
  return String(bytes, Charsets.UTF_8)
}
