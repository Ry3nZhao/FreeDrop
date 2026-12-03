package app.freedrop.android.ime

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.graphics.Typeface
import android.os.Handler
import android.os.Looper
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.view.View
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

/**
 * The whole keyboard surface in one view: candidate bar, keys, key previews, the expanded
 * candidate panel and (floating form) the drag handle. It draws a [Plan] and reports what was
 * touched to its [Listener]; all typing logic lives in [FreeDropIme].
 *
 * Look: the FreeDrop paper-and-teal palette, 1 dp strokes, no shadows or gradients; function keys
 * are drawn shapes rather than words.
 */
@SuppressLint("ViewConstructor")
class KeyboardView(context: Context, private val listener: Listener) : View(context) {
  interface Listener {
    fun onKey(key: Key, alts: List<Pair<Char, Float>>, x: Float, y: Float)
    fun onAlt(key: Key, text: String)
    fun onDelete(repeat: Int)
    fun onCursor(dx: Int, dy: Int)
    fun onGlobeLong()
    fun onCandidate(index: Int)
    fun onTool(name: String)
    fun onFloatMove(dx: Float, dy: Float, done: Boolean)
  }

  enum class Shift { OFF, ONCE, LOCK }
  enum class BarMode { EMPTY, CANDIDATES, PREDICTIONS }

  var plan: Plan? = null
    set(v) { field = v; zonesDirty = true; requestLayout(); invalidate() }
  var shift = Shift.OFF
    set(v) { field = v; invalidate() }
  var chinese = true
    set(v) { field = v; invalidate() }
  var enterLabel: String? = null
    set(v) { field = v; invalidate() }
  var barMode = BarMode.EMPTY
  var barItems: List<String> = emptyList()
  var firstCorrected = false
  var expanded = false
    set(v) { field = v; panelScroll = 0f; invalidate() }
  var letters: FloatArray? = null
    set(v) { field = v; zonesDirty = true; if (showZones) invalidate() }
  var showZones = false
  var tools: List<String> = emptyList()
  val touch = TouchModel()

  private val d = resources.displayMetrics.density
  private val sp = resources.displayMetrics.scaledDensity
  private val handler = Handler(Looper.getMainLooper())

  // ------------------------------------------------------------------ palette

  private class Palette(val bg: Int, val key: Int, val func: Int, val pressed: Int, val ink: Int, val faint: Int, val stroke: Int, val acc: Int, val accFg: Int)

  private fun palette(): Palette {
    val night = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
    return if (night) {
      Palette(0xFF141413.toInt(), 0xFF22211F.toInt(), 0xFF1B1A18.toInt(), 0xFF2E2D2A.toInt(), 0xFFEEECE6.toInt(), 0x99EEECE6.toInt(), 0x33EEECE6, 0xFF2DD4BF.toInt(), 0xFF0B1F1D.toInt())
    } else {
      Palette(0xFFFBFAF7.toInt(), 0xFFFFFFFF.toInt(), 0xFFF3F1EB.toInt(), 0xFFE6E3DA.toInt(), 0xFF1C1B18.toInt(), 0x991C1B18.toInt(), 0x261C1B18, 0xFF0F766E.toInt(), 0xFFFFFFFF.toInt())
    }
  }

  private var pal = palette()
  private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
  private val line = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE; strokeWidth = d }
  private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply { textAlign = Paint.Align.CENTER }
  private val glyph = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE; strokeWidth = 1.6f * d; strokeCap = Paint.Cap.ROUND; strokeJoin = Paint.Join.ROUND }
  private val rect = RectF()
  private val path = Path()

  override fun onConfigurationChanged(newConfig: Configuration?) {
    super.onConfigurationChanged(newConfig)
    pal = palette()
    invalidate()
  }

  override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
    val p = plan
    if (p == null) super.onMeasure(widthMeasureSpec, heightMeasureSpec) else setMeasuredDimension(p.width, p.height)
  }

  // ------------------------------------------------------------------ drawing

  private var pressed: Key? = null
  private var previewText: String? = null
  private var previewKey: Key? = null
  private var cursorMode = false
  private var barScroll = 0f
  private var panelScroll = 0f
  private val barHits = ArrayList<Pair<RectF, Int>>()
  private val toolHits = ArrayList<Pair<RectF, String>>()
  private var expandHit: RectF? = null
  private val panelHits = ArrayList<Pair<RectF, Int>>()

  override fun onDraw(canvas: Canvas) {
    val p = plan ?: return
    canvas.drawColor(pal.bg)
    if (p.form == Form.FLOATING || p.form == Form.CENTERED) {
      line.color = pal.stroke
      rect.set(0.5f * d, 0.5f * d, width - 0.5f * d, height - 0.5f * d)
      canvas.drawRoundRect(rect, 10 * d, 10 * d, line)
    }
    drawBar(canvas, p)
    if (expanded) {
      drawPanel(canvas, p)
    } else {
      for (k in p.keys) drawKey(canvas, k)
      if (showZones) drawZones(canvas, p)
    }
    if (p.form == Form.FLOATING) {
      fill.color = pal.faint
      val y = height - 5 * d
      rect.set(width / 2f - 18 * d, y - 2 * d, width / 2f + 18 * d, y + 2 * d)
      canvas.drawRoundRect(rect, 2 * d, 2 * d, fill)
    }
    drawPreview(canvas)
  }

  private fun isFunc(k: Key) = k.kind != KeyKind.LETTER && k.kind != KeyKind.CHAR && k.kind != KeyKind.SPACE

  private fun drawKey(canvas: Canvas, k: Key) {
    val b = k.box
    rect.set(b.left, b.top, b.right, b.bottom)
    val isEnterAction = k.kind == KeyKind.ENTER && enterLabel != null
    fill.color = when {
      k === pressed -> pal.pressed
      isEnterAction -> pal.acc
      k.kind == KeyKind.SHIFT && shift != Shift.OFF -> pal.key
      isFunc(k) -> pal.func
      else -> pal.key
    }
    canvas.drawRoundRect(rect, 5 * d, 5 * d, fill)
    line.color = if (isEnterAction) pal.acc else pal.stroke
    canvas.drawRoundRect(rect, 5 * d, 5 * d, line)
    if (cursorMode) return
    val ink = if (isEnterAction) pal.accFg else pal.ink
    when (k.kind) {
      KeyKind.LETTER -> {
        val upper = shift != Shift.OFF
        label(canvas, b, if (upper) k.text.uppercase() else k.text, 23f, ink)
      }
      KeyKind.CHAR -> label(canvas, b, k.text, 20f, ink)
      KeyKind.SPACE -> label(canvas, b, if (chinese) "空格" else "space", 13f, pal.faint)
      KeyKind.PAGE -> label(canvas, b, when (Page.valueOf(k.text)) {
        Page.SYMBOLS -> "123"
        Page.MORE -> "#+="
        Page.LETTERS -> if (chinese) "拼" else "ABC"
      }, 15f, ink)
      KeyKind.SHIFT -> drawShift(canvas, b)
      KeyKind.DELETE -> drawDelete(canvas, b, ink)
      KeyKind.ENTER -> {
        val l = enterLabel
        if (l != null) label(canvas, b, l, 15f, ink) else drawReturn(canvas, b, ink)
      }
      KeyKind.GLOBE -> drawGlobe(canvas, b, ink)
    }
    if (k.spec.alt != null && k.kind == KeyKind.LETTER) {
      text.textSize = 9 * sp
      text.color = pal.faint
      canvas.drawText(k.spec.alt, b.right - 7 * d, b.top + 11 * d, text)
    }
  }

  private fun label(canvas: Canvas, b: Box, s: String, size: Float, color: Int) {
    text.textSize = size * sp
    text.color = color
    text.typeface = Typeface.DEFAULT
    val y = b.cy - (text.descent() + text.ascent()) / 2
    canvas.drawText(s, b.cx, y, text)
  }

  private fun drawShift(canvas: Canvas, b: Box) {
    val s = min(b.width, b.height) * 0.32f
    val cx = b.cx
    val cy = b.cy + s * 0.1f
    path.reset()
    path.moveTo(cx, cy - s)
    path.lineTo(cx + s, cy)
    path.lineTo(cx + s * 0.45f, cy)
    path.lineTo(cx + s * 0.45f, cy + s * 0.7f)
    path.lineTo(cx - s * 0.45f, cy + s * 0.7f)
    path.lineTo(cx - s * 0.45f, cy)
    path.lineTo(cx - s, cy)
    path.close()
    if (shift != Shift.OFF) {
      fill.color = pal.acc
      canvas.drawPath(path, fill)
    } else {
      glyph.color = pal.ink
      canvas.drawPath(path, glyph)
    }
    if (shift == Shift.LOCK) {
      glyph.color = pal.acc
      canvas.drawLine(cx - s * 0.6f, cy + s * 1.05f, cx + s * 0.6f, cy + s * 1.05f, glyph)
    }
  }

  private fun drawDelete(canvas: Canvas, b: Box, ink: Int) {
    val h = min(b.height * 0.34f, b.width * 0.3f)
    val w = h * 1.5f
    val l = b.cx - w / 2
    path.reset()
    path.moveTo(l, b.cy)
    path.lineTo(l + h * 0.55f, b.cy - h / 2)
    path.lineTo(l + w, b.cy - h / 2)
    path.lineTo(l + w, b.cy + h / 2)
    path.lineTo(l + h * 0.55f, b.cy + h / 2)
    path.close()
    glyph.color = ink
    canvas.drawPath(path, glyph)
    val xc = l + w * 0.62f
    val r = h * 0.18f
    canvas.drawLine(xc - r, b.cy - r, xc + r, b.cy + r, glyph)
    canvas.drawLine(xc - r, b.cy + r, xc + r, b.cy - r, glyph)
  }

  private fun drawReturn(canvas: Canvas, b: Box, ink: Int) {
    val s = min(b.height, b.width) * 0.22f
    glyph.color = ink
    path.reset()
    path.moveTo(b.cx + s * 1.2f, b.cy - s)
    path.lineTo(b.cx + s * 1.2f, b.cy + s * 0.3f)
    path.lineTo(b.cx - s * 1.2f, b.cy + s * 0.3f)
    canvas.drawPath(path, glyph)
    path.reset()
    path.moveTo(b.cx - s * 0.6f, b.cy - s * 0.3f)
    path.lineTo(b.cx - s * 1.2f, b.cy + s * 0.3f)
    path.lineTo(b.cx - s * 0.6f, b.cy + s * 0.9f)
    canvas.drawPath(path, glyph)
  }

  private fun drawGlobe(canvas: Canvas, b: Box, ink: Int) {
    // A circle split by the language currently typed: 中 or A, the other one faint.
    val r = min(b.width, b.height) * 0.26f
    glyph.color = ink
    canvas.drawCircle(b.cx - r * 0.55f, b.cy, r * 0.95f, glyph)
    text.typeface = Typeface.DEFAULT_BOLD
    text.textSize = r * 1.15f
    text.color = ink
    val y = b.cy - (text.descent() + text.ascent()) / 2
    canvas.drawText(if (chinese) "中" else "A", b.cx - r * 0.55f, y, text)
    text.typeface = Typeface.DEFAULT
    text.textSize = r * 0.9f
    text.color = pal.faint
    canvas.drawText(if (chinese) "A" else "中", b.cx + r * 0.95f, y, text)
  }

  private fun drawBar(canvas: Canvas, p: Plan) {
    barHits.clear()
    toolHits.clear()
    expandHit = null
    val barH = p.barHeight.toFloat()
    line.color = pal.stroke
    canvas.drawLine(0f, barH - 0.5f * d, width.toFloat(), barH - 0.5f * d, line)
    val (spanL, spanR) = p.barSpans.firstOrNull() ?: (0f to width.toFloat())
    if (barMode == BarMode.EMPTY || barItems.isEmpty()) {
      // Tools on the right: floating keyboard, settings.
      var x = spanR - 6 * d
      for (t in tools.reversed()) {
        val r = RectF(x - 40 * d, 0f, x, barH)
        drawTool(canvas, t, r)
        toolHits += r to t
        x -= 44 * d
      }
      return
    }
    val canExpand = barMode == BarMode.CANDIDATES && barItems.size > 1
    val right = if (canExpand) spanR - 44 * d else spanR
    canvas.save()
    canvas.clipRect(spanL, 0f, right, barH)
    text.textSize = 18 * sp
    text.typeface = Typeface.DEFAULT
    var x = spanL + 8 * d - barScroll
    val y = barH / 2 - (text.descent() + text.ascent()) / 2
    for ((i, s) in barItems.withIndex()) {
      val w = max(text.measureText(s) + 24 * d, 44 * d)
      if (x > right) break
      if (x + w >= spanL) {
        text.color = pal.ink
        canvas.drawText(s, x + w / 2, y, text)
        if (i == 0 && barMode == BarMode.CANDIDATES) {
          fill.color = pal.acc
          val tw = text.measureText(s)
          rect.set(x + w / 2 - tw / 2, barH - 7 * d, x + w / 2 + tw / 2, barH - 5 * d)
          canvas.drawRoundRect(rect, d, d, fill)
          if (firstCorrected) canvas.drawCircle(x + w / 2 + tw / 2 + 5 * d, 9 * d, 2.5f * d, fill)
        }
        barHits += RectF(x, 0f, x + w, barH) to i
        line.color = pal.stroke
        canvas.drawLine(x + w, barH * 0.3f, x + w, barH * 0.7f, line)
      }
      x += w
    }
    canvas.restore()
    if (canExpand) {
      val r = RectF(right, 0f, spanR, barH)
      expandHit = r
      line.color = pal.stroke
      canvas.drawLine(right, barH * 0.25f, right, barH * 0.75f, line)
      glyph.color = pal.ink
      val cx = r.centerX()
      val cy = r.centerY()
      val s = 5 * d
      path.reset()
      if (expanded) {
        path.moveTo(cx - s, cy + s / 2); path.lineTo(cx, cy - s / 2); path.lineTo(cx + s, cy + s / 2)
      } else {
        path.moveTo(cx - s, cy - s / 2); path.lineTo(cx, cy + s / 2); path.lineTo(cx + s, cy - s / 2)
      }
      canvas.drawPath(path, glyph)
    }
  }

  private fun drawTool(canvas: Canvas, t: String, r: RectF) {
    glyph.color = pal.faint
    val cx = r.centerX()
    val cy = r.centerY()
    val s = 8 * d
    when (t) {
      "float" -> {
        // A small keyboard lifted off the bottom edge.
        rect.set(cx - s, cy - s * 0.8f, cx + s, cy + s * 0.4f)
        canvas.drawRoundRect(rect, 2 * d, 2 * d, glyph)
        canvas.drawLine(cx - s, cy + s, cx + s, cy + s, glyph)
      }
      "dock" -> {
        rect.set(cx - s, cy - s * 0.2f, cx + s, cy + s)
        canvas.drawRoundRect(rect, 2 * d, 2 * d, glyph)
      }
      "settings" -> {
        canvas.drawCircle(cx, cy, s * 0.45f, glyph)
        for (i in 0 until 6) {
          val a = Math.PI / 3 * i
          val c = Math.cos(a).toFloat()
          val sn = Math.sin(a).toFloat()
          canvas.drawLine(cx + c * s * 0.7f, cy + sn * s * 0.7f, cx + c * s, cy + sn * s, glyph)
        }
      }
      "hide" -> {
        path.reset()
        path.moveTo(cx - s, cy - s / 3); path.lineTo(cx, cy + s / 2); path.lineTo(cx + s, cy - s / 3)
        canvas.drawPath(path, glyph)
      }
    }
  }

  private fun drawPanel(canvas: Canvas, p: Plan) {
    panelHits.clear()
    val top = p.barHeight.toFloat()
    val bottom = height.toFloat()
    canvas.save()
    canvas.clipRect(0f, top, width.toFloat(), bottom)
    text.textSize = 19 * sp
    text.color = pal.ink
    val cellH = 48 * d
    val minW = 56 * d
    var x = 6 * d
    var y = top + 4 * d - panelScroll
    val maxX = width - 6 * d
    for ((i, s) in barItems.withIndex()) {
      var w = max(text.measureText(s) + 28 * d, minW)
      if (x + w > maxX) {
        x = 6 * d
        y += cellH
      }
      w = min(w, maxX - x)
      if (y + cellH >= top && y <= bottom) {
        rect.set(x, y, x + w, y + cellH)
        line.color = pal.stroke
        canvas.drawLine(x + w, y + cellH * 0.3f, x + w, y + cellH * 0.7f, line)
        canvas.drawText(s, x + w / 2, y + cellH / 2 - (text.descent() + text.ascent()) / 2, text)
        if (i == 0) {
          fill.color = pal.acc
          val tw = text.measureText(s)
          rect.set(x + w / 2 - tw / 2, y + cellH - 8 * d, x + w / 2 + tw / 2, y + cellH - 6 * d)
          canvas.drawRoundRect(rect, d, d, fill)
        }
        panelHits += RectF(x, y, x + w, y + cellH) to i
      }
      x += w
    }
    panelContentHeight = y + cellH + panelScroll - top
    canvas.restore()
  }

  private var panelContentHeight = 0f

  private fun drawPreview(canvas: Canvas) {
    val k = previewKey ?: return
    val s = previewText ?: return
    val b = k.box
    val w = max(b.width * 1.5f, 44 * d)
    val h = b.height * 1.25f
    val bottom = b.top - 4 * d
    val l = (b.cx - w / 2).coerceIn(2 * d, width - w - 2 * d)
    rect.set(l, bottom - h, l + w, bottom)
    fill.color = pal.key
    canvas.drawRoundRect(rect, 8 * d, 8 * d, fill)
    line.color = pal.stroke
    canvas.drawRoundRect(rect, 8 * d, 8 * d, line)
    text.textSize = 30 * sp
    text.typeface = Typeface.DEFAULT
    text.color = if (s != k.text && k.kind == KeyKind.LETTER && !s.equals(k.text, true)) pal.acc else pal.ink
    canvas.drawText(s, rect.centerX(), rect.centerY() - (text.descent() + text.ascent()) / 2, text)
  }

  // Effective touch areas: along each letter key's centre line, the span that resolves to it.
  private var zonesDirty = true
  private val zones = ArrayList<Pair<Key, Pair<Float, Float>>>()

  private fun drawZones(canvas: Canvas, p: Plan) {
    if (zonesDirty) {
      zones.clear()
      val step = 2 * d
      for (k in p.keys) {
        if (k.kind != KeyKind.LETTER) continue
        var lo = Float.NaN
        var hi = Float.NaN
        var x = k.box.left - 0.5f * k.box.width
        while (x < k.box.right + 0.5f * k.box.width) {
          if (touch.resolve(x, k.box.cy, p.keys, letters, 6 * d, 10 * d)?.key === k) {
            if (lo.isNaN()) lo = x
            hi = x
          }
          x += step
        }
        if (!lo.isNaN()) zones += k to (lo to hi)
      }
      zonesDirty = false
    }
    fill.color = pal.acc
    fill.alpha = 110
    for ((k, span) in zones) {
      rect.set(span.first, k.box.bottom + 1.5f * d, span.second, k.box.bottom + 3.5f * d)
      canvas.drawRect(rect, fill)
    }
    fill.alpha = 255
  }

  // ------------------------------------------------------------------ touch

  private class Pointer(val id: Int, val x: Float, val y: Float, val key: Key?, val result: TouchModel.Result?) {
    var longFired = false
    var lastX = x
    var lastY = y
    var moved = false
  }

  private val pointers = HashMap<Int, Pointer>()
  private var barDrag: Pair<Float, Float>? = null // (start x, start scroll)
  private var panelDrag: Pair<Float, Float>? = null
  private var floatDrag: Pair<Float, Float>? = null
  private var barDownX = 0f
  private var barDownY = 0f
  private var deleteRepeats = 0
  private var cursorAccX = 0f
  private var cursorAccY = 0f

  private val longPress = Runnable { onLongPress() }
  private val repeatDelete = object : Runnable {
    override fun run() {
      deleteRepeats++
      listener.onDelete(deleteRepeats)
      handler.postDelayed(this, if (deleteRepeats > 15) 35L else 70L)
    }
  }

  private fun gapX() = 6 * d
  private fun gapY() = 10 * d

  @SuppressLint("ClickableViewAccessibility")
  override fun onTouchEvent(e: MotionEvent): Boolean {
    val p = plan ?: return false
    val i = e.actionIndex
    val id = e.getPointerId(i)
    when (e.actionMasked) {
      MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
        val x = e.getX(i)
        val y = e.getY(i)
        if (p.form == Form.FLOATING && y > height - 14 * d) {
          floatDrag = e.rawX to e.rawY
          return true
        }
        if (y < p.barHeight) {
          barDownX = x; barDownY = y
          barDrag = x to barScroll
          return true
        }
        if (expanded) {
          panelDrag = y to panelScroll
          barDownX = x; barDownY = y
          return true
        }
        // Rollover: a new finger completes the key still held by the previous one.
        for (other in pointers.values.toList()) {
          if (!other.longFired && other.key != null && (other.key.kind == KeyKind.LETTER || other.key.kind == KeyKind.CHAR)) {
            fire(other)
            pointers.remove(other.id)
          }
        }
        val r = touch.resolve(x, y, p.keys, letters, gapX(), gapY())
        val ptr = Pointer(id, x, y, r?.key, r)
        pointers[id] = ptr
        pressed = r?.key
        if (r != null) {
          performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
          when (r.key.kind) {
            KeyKind.LETTER, KeyKind.CHAR -> {
              previewKey = r.key
              previewText = if (r.key.kind == KeyKind.LETTER && shift != Shift.OFF) r.key.text.uppercase() else r.key.text
            }
            KeyKind.DELETE -> {
              deleteRepeats = 0
              listener.onDelete(0)
              ptr.longFired = true
              handler.postDelayed(repeatDelete, 400)
            }
            else -> {}
          }
          handler.removeCallbacks(longPress)
          handler.postDelayed(longPress, 380)
        }
        invalidate()
      }
      MotionEvent.ACTION_MOVE -> {
        floatDrag?.let { (sx, sy) ->
          listener.onFloatMove(e.rawX - sx, e.rawY - sy, false)
          floatDrag = e.rawX to e.rawY
          return true
        }
        barDrag?.let { (sx, s0) ->
          barScroll = max(0f, s0 + (sx - e.x))
          invalidate()
          return true
        }
        panelDrag?.let { (sy, s0) ->
          panelScroll = (s0 + (sy - e.y)).coerceIn(0f, max(0f, panelContentHeight - (height - p.barHeight)))
          invalidate()
          return true
        }
        for (k in 0 until e.pointerCount) {
          val ptr = pointers[e.getPointerId(k)] ?: continue
          val x = e.getX(k)
          val y = e.getY(k)
          if (cursorMode && ptr.key?.kind == KeyKind.SPACE) {
            cursorAccX += x - ptr.lastX
            cursorAccY += y - ptr.lastY
            val stepX = 10 * d
            val stepY = 26 * d
            val dx = (cursorAccX / stepX).toInt()
            val dy = (cursorAccY / stepY).toInt()
            if (dx != 0 || dy != 0) {
              listener.onCursor(dx, dy)
              cursorAccX -= dx * stepX
              cursorAccY -= dy * stepY
            }
          } else if (abs(x - ptr.x) > 12 * d || abs(y - ptr.y) > 12 * d) {
            ptr.moved = true
          }
          ptr.lastX = x
          ptr.lastY = y
        }
      }
      MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> {
        val cancel = e.actionMasked == MotionEvent.ACTION_CANCEL
        floatDrag?.let {
          floatDrag = null
          listener.onFloatMove(0f, 0f, true)
          return true
        }
        barDrag?.let {
          barDrag = null
          if (!cancel && abs(e.x - barDownX) < 10 * d && abs(e.y - barDownY) < 20 * d) tapBar(e.x, e.y)
          return true
        }
        panelDrag?.let {
          panelDrag = null
          if (!cancel && abs(e.getX(i) - barDownX) < 10 * d && abs(e.getY(i) - barDownY) < 10 * d) {
            panelHits.firstOrNull { it.first.contains(e.getX(i), e.getY(i)) }?.let { listener.onCandidate(it.second) }
          }
          return true
        }
        handler.removeCallbacks(longPress)
        handler.removeCallbacks(repeatDelete)
        val ptr = pointers.remove(id)
        if (ptr != null && !cancel && !ptr.longFired) fire(ptr)
        if (ptr?.key?.kind == KeyKind.SPACE && cursorMode) {
          cursorMode = false
        }
        if (pointers.isEmpty() || cancel) {
          pointers.clear()
          pressed = null
          previewKey = null
          previewText = null
          cursorMode = false
        }
        invalidate()
      }
    }
    return true
  }

  private fun fire(ptr: Pointer) {
    val r = ptr.result ?: return
    if (r.key.kind == KeyKind.SPACE && ptr.moved) return
    listener.onKey(r.key, r.alts, ptr.x, ptr.y)
  }

  private fun onLongPress() {
    val ptr = pointers.values.lastOrNull() ?: return
    val k = ptr.key ?: return
    when (k.kind) {
      KeyKind.SPACE -> {
        ptr.longFired = true
        cursorMode = true
        cursorAccX = 0f
        cursorAccY = 0f
        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        invalidate()
      }
      KeyKind.GLOBE -> {
        ptr.longFired = true
        listener.onGlobeLong()
      }
      KeyKind.LETTER -> {
        val alt = k.spec.alt ?: return
        ptr.longFired = true
        previewText = alt
        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        listener.onAlt(k, alt)
        invalidate()
      }
      else -> {}
    }
  }

  private fun tapBar(x: Float, y: Float) {
    expandHit?.let {
      if (it.contains(x, y)) {
        listener.onTool("expand")
        return
      }
    }
    toolHits.firstOrNull { it.first.contains(x, y) }?.let {
      listener.onTool(it.second)
      return
    }
    barHits.firstOrNull { it.first.contains(x, y) }?.let { listener.onCandidate(it.second) }
  }

  fun setBar(mode: BarMode, items: List<String>, corrected: Boolean) {
    barMode = mode
    barItems = items
    firstCorrected = corrected
    barScroll = 0f
    if (items.isEmpty()) expanded = false
    invalidate()
  }

  fun cancelTouches() {
    handler.removeCallbacks(longPress)
    handler.removeCallbacks(repeatDelete)
    pointers.clear()
    pressed = null
    previewKey = null
    cursorMode = false
  }
}
