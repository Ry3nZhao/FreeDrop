package app.freedrop.android.ime

import android.content.Context

/** The keyboard's settings (and per-key touch offsets). */
object ImePrefs {
  private const val FILE = "freedrop_ime"

  private fun p(c: Context) = c.getSharedPreferences(FILE, Context.MODE_PRIVATE)

  /** Learn word frequencies on this device. */
  fun learning(c: Context) = p(c).getBoolean("learning", true)
  fun setLearning(c: Context, on: Boolean) = p(c).edit().putBoolean("learning", on).apply()

  /** Hand what is copied to FreeDrop's shared clipboard (still subject to its own switch). */
  fun relayClipboard(c: Context) = p(c).getBoolean("relay_clipboard", true)
  fun setRelayClipboard(c: Context, on: Boolean) = p(c).edit().putBoolean("relay_clipboard", on).apply()

  /** Dynamic touch areas: "off", "standard", "strong". */
  fun touchAreas(c: Context) = p(c).getString("touch_areas", "standard") ?: "standard"
  fun setTouchAreas(c: Context, v: String) = p(c).edit().putString("touch_areas", v).apply()

  /** Learn where this user touches each key. */
  fun personalTouch(c: Context) = p(c).getBoolean("personal_touch", true)
  fun setPersonalTouch(c: Context, on: Boolean) = p(c).edit().putBoolean("personal_touch", on).apply()

  /** Draw the effective touch areas (developer aid). */
  fun showTouchAreas(c: Context) = p(c).getBoolean("show_touch_areas", false)
  fun setShowTouchAreas(c: Context, on: Boolean) = p(c).edit().putBoolean("show_touch_areas", on).apply()

  fun doubleSpacePeriod(c: Context) = p(c).getBoolean("double_space", true)
  fun setDoubleSpacePeriod(c: Context, on: Boolean) = p(c).edit().putBoolean("double_space", on).apply()

  /** "auto", "on", "off": split keyboard on large screens. */
  fun split(c: Context) = p(c).getString("split", "auto") ?: "auto"
  fun setSplit(c: Context, v: String) = p(c).edit().putString("split", v).apply()

  /** Floating keyboard, remembered per posture (e.g. "phone", "unfolded"). */
  fun floating(c: Context, posture: String) = p(c).getBoolean("floating_$posture", false)
  fun setFloating(c: Context, posture: String, on: Boolean) = p(c).edit().putBoolean("floating_$posture", on).apply()
  fun floatingPos(c: Context, posture: String): Pair<Float, Float>? {
    val x = p(c).getFloat("float_x_$posture", Float.NaN)
    val y = p(c).getFloat("float_y_$posture", Float.NaN)
    return if (x.isNaN() || y.isNaN()) null else x to y
  }
  fun setFloatingPos(c: Context, posture: String, x: Float, y: Float) =
    p(c).edit().putFloat("float_x_$posture", x).putFloat("float_y_$posture", y).apply()

  /** Chinese (true) or English input when the keyboard last closed. */
  fun chinese(c: Context) = p(c).getBoolean("chinese", true)
  fun setChinese(c: Context, on: Boolean) = p(c).edit().putBoolean("chinese", on).apply()

  fun offsets(c: Context, form: String): String? = p(c).getString("offsets_$form", null)
  fun setOffsets(c: Context, form: String, v: String) = p(c).edit().putString("offsets_$form", v).apply()
  fun clearOffsets(c: Context) {
    val e = p(c).edit()
    p(c).all.keys.filter { it.startsWith("offsets_") }.forEach { e.remove(it) }
    e.apply()
  }
}
