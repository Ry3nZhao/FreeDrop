package app.freedrop.android.ime

import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/*
 * Keyboard geometry, free of Android types so that it can be unit tested on the JVM.
 *
 * The planner turns "how big is the window, is there a hinge, what did the user choose" into a
 * [Plan]: a form (standard, split, centred, floating) and the rectangle of every key, in pixels
 * relative to the keyboard's own top left corner. The view only draws a plan; any change of size,
 * posture or page produces a new one.
 */

/** A rectangle in pixels. */
data class Box(val left: Float, val top: Float, val right: Float, val bottom: Float) {
  val width get() = right - left
  val height get() = bottom - top
  val cx get() = (left + right) / 2
  val cy get() = (top + bottom) / 2
  fun contains(x: Float, y: Float) = x >= left && x < right && y >= top && y < bottom
  fun offset(dx: Float, dy: Float) = Box(left + dx, top + dy, right + dx, bottom + dy)
}

enum class KeyKind { LETTER, CHAR, SHIFT, DELETE, SPACE, ENTER, PAGE, GLOBE }

/** What a key is: [text] is what it types (LETTER / CHAR) or which page it opens (PAGE). */
data class KeySpec(
  val kind: KeyKind,
  val text: String = "",
  /** Relative width in units of a letter key. */
  val weight: Float = 1f,
  /** Typed on long press (top row digits). */
  val alt: String? = null,
)

data class Key(val spec: KeySpec, val box: Box) {
  val kind get() = spec.kind
  val text get() = spec.text
}

enum class Page { LETTERS, SYMBOLS, MORE }

enum class Form { STANDARD, SPLIT, CENTERED, FLOATING }

/** A fold or hinge, in pixels of the keyboard's window. */
data class Hinge(
  val left: Float,
  val top: Float,
  val right: Float,
  val bottom: Float,
  val vertical: Boolean,
  /** Half opened (book or tabletop posture) rather than flat. */
  val halfOpened: Boolean,
  /** Content cannot cross it (a physical gap, or an occluding hinge). */
  val separating: Boolean,
)

data class PlanInput(
  val widthPx: Int,
  val heightPx: Int,
  val density: Float,
  val hinge: Hinge? = null,
  val page: Page = Page.LETTERS,
  val chinese: Boolean = true,
  /** The user asked for the floating keyboard in this posture. */
  val floating: Boolean = false,
  /** "auto" (split on large screens), "on", "off". */
  val split: String = "auto",
  /** Bottom inset the keyboard must leave free (gesture bar), px. */
  val bottomInsetPx: Int = 0,
  /** Left / right insets (cutouts in landscape), px. */
  val leftInsetPx: Int = 0,
  val rightInsetPx: Int = 0,
)

data class Plan(
  val form: Form,
  /** Size of the whole keyboard area (candidate bar included), px. */
  val width: Int,
  val height: Int,
  /** Candidate bar height, px. Keys start below it. */
  val barHeight: Int,
  /** Where the keyboard area sits in the window (floating, centred). */
  val offsetX: Int,
  val keys: List<Key>,
  /** Horizontal ranges of the candidate bar that are usable (it never crosses a vertical hinge). */
  val barSpans: List<Pair<Float, Float>>,
  val keyHeight: Float,
)

object LayoutPlanner {
  private const val LARGE_DP = 600f
  private const val FLOATING_WIDTH_DP = 360f
  private const val CENTERED_MAX_DP = 640f
  private const val SPLIT_KEY_DP = 48f

  fun letterRows(chinese: Boolean): List<List<KeySpec>> {
    val digits = "1234567890"
    val top = "qwertyuiop".mapIndexed { i, c -> KeySpec(KeyKind.LETTER, c.toString(), alt = digits[i].toString()) }
    val mid = "asdfghjkl".map { KeySpec(KeyKind.LETTER, it.toString()) }
    val low = listOf(KeySpec(KeyKind.SHIFT, weight = 1.4f)) +
      "zxcvbnm".map { KeySpec(KeyKind.LETTER, it.toString()) } +
      listOf(KeySpec(KeyKind.DELETE, weight = 1.4f))
    val bottom = listOf(
      KeySpec(KeyKind.PAGE, Page.SYMBOLS.name, weight = 1.4f),
      KeySpec(KeyKind.GLOBE, weight = 1.2f),
      KeySpec(KeyKind.CHAR, if (chinese) "，" else ",", weight = 1f),
      KeySpec(KeyKind.SPACE, weight = 4.2f),
      KeySpec(KeyKind.ENTER, weight = 2.2f),
    )
    return listOf(top, mid, low, bottom)
  }

  fun symbolRows(page: Page, chinese: Boolean): List<List<KeySpec>> {
    fun chars(s: String) = s.map { KeySpec(KeyKind.CHAR, it.toString()) }
    val (r1, r2, r3) = when {
      page == Page.SYMBOLS && chinese -> Triple("1234567890", "-/：；（）¥@“”", "。，、？！.")
      page == Page.SYMBOLS -> Triple("1234567890", "-/:;()$&@\"", ".,?!'")
      chinese -> Triple("【】｛｝#%^*+=", "_\\|～《》€$£·", "…，、？！‘")
      else -> Triple("[]{}#%^*+=", "_\\|~<>€£¥•", ".,?!'")
    }
    val other = if (page == Page.SYMBOLS) Page.MORE else Page.SYMBOLS
    val low = listOf(KeySpec(KeyKind.PAGE, other.name, weight = 1.4f)) + chars(r3).map { it.copy(weight = 1.2f) } +
      listOf(KeySpec(KeyKind.DELETE, weight = 1.4f))
    val bottom = listOf(
      KeySpec(KeyKind.PAGE, Page.LETTERS.name, weight = 1.4f),
      KeySpec(KeyKind.GLOBE, weight = 1.2f),
      KeySpec(KeyKind.CHAR, if (chinese) "。" else ".", weight = 1f),
      KeySpec(KeyKind.SPACE, weight = 4.2f),
      KeySpec(KeyKind.ENTER, weight = 2.2f),
    )
    return listOf(chars(r1), chars(r2), low, bottom)
  }

  fun rows(input: PlanInput) =
    if (input.page == Page.LETTERS) letterRows(input.chinese) else symbolRows(input.page, input.chinese)

  fun chooseForm(input: PlanInput): Form {
    if (input.floating) return Form.FLOATING
    val wDp = input.widthPx / input.density
    val hDp = input.heightPx / input.density
    if (wDp < LARGE_DP) return Form.STANDARD
    val verticalHinge = input.hinge?.vertical == true
    return when {
      input.split == "on" -> Form.SPLIT
      input.split == "off" -> if (wDp > CENTERED_MAX_DP + 40) Form.CENTERED else Form.STANDARD
      verticalHinge -> Form.SPLIT
      wDp / hDp < 1.4f -> Form.SPLIT
      else -> Form.CENTERED
    }
  }

  fun plan(input: PlanInput): Plan {
    val d = input.density
    val form = chooseForm(input)
    val landscape = input.widthPx > input.heightPx
    var keyH = (if (landscape && input.heightPx / d < 500) 40f else 52f) * d
    val gap = 6f * d
    val rowGap = 10f * d
    val barH = ((if (landscape) 38f else 44f) * d).roundToInt()
    val pad = 3f * d
    val rows = rows(input)

    // A horizontal fold in tabletop posture: the keyboard stays below it.
    val hinge = input.hinge
    var maxHeight = Float.MAX_VALUE
    if (hinge != null && !hinge.vertical && (hinge.halfOpened || hinge.separating)) {
      maxHeight = input.heightPx - hinge.bottom - input.bottomInsetPx
    }
    fun total(kh: Float) = barH + rows.size * kh + (rows.size - 1) * rowGap + 2 * pad + rowGap / 2
    if (total(keyH) > maxHeight) {
      keyH = max(30f * d, (maxHeight - barH - 2 * pad - rowGap / 2 - (rows.size - 1) * rowGap) / rows.size)
    }
    val keysHeight = rows.size * keyH + (rows.size - 1) * rowGap + 2 * pad + rowGap / 2
    val height = barH + keysHeight.roundToInt() + input.bottomInsetPx
    val usableLeft = input.leftInsetPx.toFloat()
    val usableRight = (input.widthPx - input.rightInsetPx).toFloat()

    return when (form) {
      Form.STANDARD, Form.CENTERED, Form.FLOATING -> {
        val width = when (form) {
          Form.STANDARD -> input.widthPx
          Form.CENTERED -> min(input.widthPx.toFloat(), CENTERED_MAX_DP * d).roundToInt()
          else -> min(input.widthPx.toFloat(), FLOATING_WIDTH_DP * d).roundToInt()
        }
        val offsetX = when (form) {
          Form.CENTERED -> (input.widthPx - width) / 2
          Form.FLOATING -> (input.widthPx - width) / 2
          else -> 0
        }
        // Keys avoid side insets only when the keyboard spans the whole width.
        val l = if (form == Form.STANDARD) usableLeft else 0f
        val r = if (form == Form.STANDARD) usableRight else width.toFloat()
        val keys = ArrayList<Key>()
        rows.forEachIndexed { i, row ->
          val top = barH + pad + i * (keyH + rowGap) + rowGap / 2
          keys += layoutRow(row, l + pad, r - pad, top, keyH, gap, indentFor(i, row))
        }
        Plan(form, width, if (form == Form.FLOATING) height - input.bottomInsetPx + (8 * d).roundToInt() else height,
          barH, offsetX, keys, listOf(l to r), keyH)
      }
      Form.SPLIT -> {
        // Two halves against the edges; the gap in the middle follows a vertical hinge.
        val width = input.widthPx
        var gapL: Float
        var gapR: Float
        if (hinge != null && hinge.vertical) {
          gapL = hinge.left - 12f * d
          gapR = hinge.right + 12f * d
        } else {
          val mid = width / 2f
          gapL = mid
          gapR = mid
        }
        // Each half holds 5.5 letter keys at a thumb-friendly width.
        val halfKeys = 5.6f
        val keyW = SPLIT_KEY_DP * d
        val halfWidth = halfKeys * (keyW + gap) + pad
        gapL = max(min(gapL, usableLeft + halfWidth), usableLeft + halfWidth * 0.8f)
        gapR = min(max(gapR, usableRight - halfWidth), usableRight - halfWidth * 0.8f)
        val keys = ArrayList<Key>()
        val split = splitRows(rows)
        split.forEachIndexed { i, (left, right) ->
          val top = barH + pad + i * (keyH + rowGap) + rowGap / 2
          keys += layoutRow(left, usableLeft + pad, gapL, top, keyH, gap, 0f, alignEnd = false, unit = keyW)
          keys += layoutRow(right, gapR, usableRight - pad, top, keyH, gap, 0f, alignEnd = true, unit = keyW)
        }
        val spans = if (hinge != null && hinge.vertical && hinge.separating) {
          listOf(usableLeft to hinge.left, hinge.right to usableRight)
        } else {
          listOf(usableLeft to usableRight)
        }
        Plan(Form.SPLIT, width, height, barH, 0, keys, spans, keyH)
      }
    }
  }

  /** The middle row of letters is indented by half a key, as on a typewriter. */
  private fun indentFor(row: Int, specs: List<KeySpec>) =
    if (row == 1 && specs.size == 9 && specs.all { it.kind == KeyKind.LETTER }) 0.5f else 0f

  /** Splits each row between the two halves. */
  fun splitRows(rows: List<List<KeySpec>>): List<Pair<List<KeySpec>, List<KeySpec>>> = rows.map { row ->
    val space = row.indexOfFirst { it.kind == KeyKind.SPACE }
    if (space >= 0) {
      // Bottom row: a space bar on each side.
      val left = row.subList(0, space) + row[space].copy(weight = 2.4f)
      val right = listOf(row[space].copy(weight = 2.4f)) + row.subList(space + 1, row.size)
      left to right
    } else {
      val total = row.sumOf { it.weight.toDouble() }
      var acc = 0.0
      var cut = 0
      for ((i, k) in row.withIndex()) {
        if (acc + k.weight / 2 > total / 2) break
        acc += k.weight
        cut = i + 1
      }
      row.subList(0, cut) to row.subList(cut, row.size)
    }
  }

  /**
   * Lays out one row between [left] and [right]. Without [unit] the keys share the width by
   * weight; with it, each letter is [unit] wide and the row is packed against one side.
   */
  fun layoutRow(
    row: List<KeySpec>,
    left: Float,
    right: Float,
    top: Float,
    keyH: Float,
    gap: Float,
    indent: Float,
    alignEnd: Boolean = false,
    unit: Float? = null,
  ): List<Key> {
    if (row.isEmpty()) return emptyList()
    val weights = row.sumOf { it.weight.toDouble() }.toFloat() + 2 * indent
    val available = right - left
    val u = unit?.let { min(it + gap, available / weights) } ?: (available / weights)
    val used = u * (weights - 2 * indent)
    var x = when {
      unit == null -> left + indent * u
      alignEnd -> right - used
      else -> left
    }
    return row.map { spec ->
      val w = spec.weight * u
      val box = Box(x + gap / 2, top, x + w - gap / 2, top + keyH)
      x += w
      Key(spec, box)
    }
  }
}
