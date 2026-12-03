package app.freedrop.android.ime

import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.max

/**
 * Which key a touch meant ("dynamic touch areas"). Keys never change how they look; what changes
 * is where the border between two neighbours lies for one touch.
 *
 *  - Each key has a protected core: the inner 60 % of its width and height. A touch there is that
 *    key, whatever the prediction says.
 *  - Between two neighbours lies an ambiguous band (the outer 20 % of each, and any gap between
 *    them). A touch in a band goes to the neighbour with the best score
 *      log N(touch; centre + personal offset, σ) + λ · log P(letter | what was typed),
 *    so a likely next letter claims up to 20 % of a key width beyond its visible edge, and an
 *    unlikely one gives up as much.
 *  - P comes from the engine ([ImeEngine.decode] / [ImeEngine.nextLetters]); keys that are not
 *    letters get a neutral prior. No letter is ever unreachable: its core is always its own.
 *
 * The touch model also returns the runner-up letters with their probabilities, which the engine
 * uses to try corrected spellings.
 *
 * Personal offsets: for each key, a slowly moving average of where the user actually touches it
 * (two numbers per key, in key-size units, nothing about what was typed).
 */
class TouchModel {
  /** Weight of the prediction: 0 turns dynamic touch areas off. */
  var lambda = 1f
  var personal = true

  /** key text -> (dx, dy) in units of the key's width / height. */
  val offsets = HashMap<String, FloatArray>()

  data class Result(val key: Key, val alts: List<Pair<Char, Float>>, val core: Boolean)

  private fun prior(key: Key, letters: FloatArray?): Float {
    if (key.kind != KeyKind.LETTER || letters == null || lambda == 0f) return 0f
    val c = key.text[0]
    if (c !in 'a'..'z') return 0f
    // Relative to a uniform letter: positive for likely letters, negative for unlikely ones.
    return lambda * ln(max(letters[c - 'a'], 1e-4f) * 26f)
  }

  private fun logLikelihood(key: Key, x: Float, y: Float): Float {
    val o = if (personal) offsets[key.text] else null
    val cx = key.box.cx + (o?.get(0) ?: 0f) * key.box.width
    val cy = key.box.cy + (o?.get(1) ?: 0f) * key.box.height
    val sx = 0.35f * key.box.width
    val sy = 0.35f * key.box.height
    val dx = (x - cx) / sx
    val dy = (y - cy) / sy
    return -0.5f * (dx * dx + dy * dy)
  }

  /** Expands [b] by the band: 20 % of its size plus the gap, i.e. up to a neighbour's core. */
  private fun reach(b: Box, gapX: Float, gapY: Float) =
    Box(b.left - 0.2f * b.width - gapX, b.top - 0.2f * b.height - gapY, b.right + 0.2f * b.width + gapX, b.bottom + 0.2f * b.height + gapY)

  private fun core(b: Box) =
    Box(b.left + 0.2f * b.width, b.top + 0.2f * b.height, b.right - 0.2f * b.width, b.bottom - 0.2f * b.height)

  /**
   * Resolves a touch at ([x], [y]) among [keys]. [letters] is the probability of each next letter
   * a..z, or null for no prediction (English, symbols). Null when nothing is near.
   */
  fun resolve(x: Float, y: Float, keys: List<Key>, letters: FloatArray?, gapX: Float, gapY: Float): Result? {
    val near = keys.filter { reach(it.box, gapX, gapY).contains(x, y) }
    if (near.isEmpty()) return null
    val scored = near.map { it to logLikelihood(it, x, y) + prior(it, letters) }
    val inCore = near.firstOrNull { core(it.box).contains(x, y) }
    val best = inCore ?: run {
      // Outside every core: the touched key competes with its neighbours.
      scored.maxBy { it.second }.first
    }
    // Alternatives for correction: nearby letters (also around a core touch), by posterior.
    val around = keys.filter {
      it.kind == KeyKind.LETTER &&
        Box(it.box.left - 0.6f * it.box.width, it.box.top - 0.6f * it.box.height, it.box.right + 0.6f * it.box.width, it.box.bottom + 0.6f * it.box.height).contains(x, y)
    }
    val letterScores = around.map { it to logLikelihood(it, x, y) + prior(it, letters) }
    val alts = ArrayList<Pair<Char, Float>>()
    if (best.kind == KeyKind.LETTER) {
      val top = letterScores.maxOfOrNull { it.second } ?: 0f
      val norm = ln(letterScores.sumOf { exp((it.second - top).toDouble()) }.toFloat())
      val ordered = letterScores.sortedByDescending { it.second }
      // The chosen key first, even when it won through its core.
      val chosen = letterScores.firstOrNull { it.first === best } ?: (best to logLikelihood(best, x, y) + prior(best, letters))
      alts += best.text[0] to (chosen.second - top - norm)
      for ((k, s) in ordered) {
        if (k === best || alts.size >= 3) continue
        alts += k.text[0] to (s - top - norm)
      }
    }
    return Result(best, alts, inCore != null)
  }

  /** The user touched [key] at ([x], [y]) and kept it (no immediate delete). */
  fun learn(key: Key, x: Float, y: Float) {
    if (!personal || key.kind != KeyKind.LETTER) return
    val dx = ((x - key.box.cx) / key.box.width).coerceIn(-0.5f, 0.5f)
    val dy = ((y - key.box.cy) / key.box.height).coerceIn(-0.5f, 0.5f)
    val o = offsets.getOrPut(key.text) { FloatArray(2) }
    o[0] = (o[0] + ALPHA * (dx - o[0])).coerceIn(-MAX_OFFSET, MAX_OFFSET)
    o[1] = (o[1] + ALPHA * (dy - o[1])).coerceIn(-MAX_OFFSET, MAX_OFFSET)
  }

  fun encodeOffsets(): String = offsets.entries.joinToString(";") { (k, v) -> "$k:${v[0]}:${v[1]}" }

  fun decodeOffsets(s: String?) {
    offsets.clear()
    s?.split(';')?.forEach { part ->
      val f = part.split(':')
      if (f.size == 3) {
        val dx = f[1].toFloatOrNull() ?: return@forEach
        val dy = f[2].toFloatOrNull() ?: return@forEach
        if (abs(dx) <= MAX_OFFSET && abs(dy) <= MAX_OFFSET) offsets[f[0]] = floatArrayOf(dx, dy)
      }
    }
  }

  companion object {
    const val ALPHA = 0.05f
    const val MAX_OFFSET = 0.25f
  }
}
