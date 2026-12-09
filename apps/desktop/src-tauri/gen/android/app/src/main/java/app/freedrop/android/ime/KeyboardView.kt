package app.freedrop.android.ime

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.graphics.Typeface
import android.view.MotionEvent
import android.view.View
import java.nio.ByteBuffer
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

/**
 * The keyboard surface. The key area is whatever the Rust core's draw list says (keys, previews,
 * touch areas, the floating handle); this view only replays it. The candidate bar and the expanded
 * candidate panel are laid out, scrolled and hit-tested here (docs/IME-BRIDGE.md, sections 4.4
 * and 5); every other touch goes to the core as it is.
 */
@SuppressLint("ViewConstructor")
class KeyboardView(context: Context, private val listener: Listener) : View(context) {
  interface Listener {
    fun onKeyTouch(action: Int, pointer: Int, x: Float, y: Float, rawX: Float, rawY: Float, time: Long)
    fun onBar(kind: Int, index: Int)
  }

  var layout: KbLayout? = null
    set(v) {
      val resized = v?.width != field?.width || v?.height != field?.height
      field = v
      if (resized) requestLayout()
      invalidate()
    }
  var bar: Bar? = null
    set(v) {
      if (v?.items != field?.items || v?.mode != field?.mode) barScroll = 0f
      if (v?.expanded != true || v.items != field?.items) panelScroll = 0f
      field = v
      invalidate()
    }
  private var palette = IntArray(10) { if (it == 0 || it == 9) 0xFFD2D5DB.toInt() else 0xFF111113.toInt() }
  private var ops: ByteBuffer? = null

  fun setDrawList(p: IntArray, list: ByteBuffer) {
    if (p.size >= 9) palette = p
    ops = list
    invalidate()
  }

  private val bg get() = palette[0]
  private val ink get() = palette[4]
  private val faint get() = palette[5]
  private val keyColor get() = palette[1]
  /** The candidate bar's own background (palette entry 9). */
  private val barBg get() = palette.getOrElse(9) { bg }
  private val accent get() = palette[7]

  private val d = resources.displayMetrics.density
  private val sp get() = d * resources.configuration.fontScale

  private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
  private val line = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
  private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply { textAlign = Paint.Align.CENTER }
  private val rect = RectF()
  private val path = Path()

  override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
    val l = layout
    if (l == null) setMeasuredDimension(0, 0) else setMeasuredDimension(l.width.toInt(), l.height.toInt())
  }

  // ------------------------------------------------------------------ drawing

  override fun onDraw(canvas: Canvas) {
    val l = layout ?: return
    // The draw list paints over the bar and the panel: key previews of the top row rise into the
    // bar. It has no background of its own.
    canvas.drawColor(bg)
    drawBar(canvas, l)
    if (bar?.expanded == true) drawPanel(canvas, l)
    ops?.let { replay(canvas, it) }
  }

  /** Replays the draw list (section 4.5). */
  private fun replay(canvas: Canvas, src: ByteBuffer) {
    val b = src.duplicate().order(src.order())
    b.position(0)
    var n = b.int
    var clips = 0
    while (n-- > 0) {
      when (b.u8()) {
        1 -> {
          rect.set(b.float, b.float, b.float, b.float)
          val r = b.float
          fill.color = b.int
          canvas.drawRoundRect(rect, r, r, fill)
        }
        2 -> {
          rect.set(b.float, b.float, b.float, b.float)
          val r = b.float
          line.strokeWidth = b.float
          line.color = b.int
          line.strokeCap = Paint.Cap.BUTT
          canvas.drawRoundRect(rect, r, r, line)
        }
        3 -> {
          val cx = b.float
          val cy = b.float
          val size = b.float
          val maxW = b.float
          text.color = b.int
          val style = b.u8()
          text.typeface = if (style and 1 != 0) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
          text.textAlign = if (style and 2 != 0) Paint.Align.LEFT else Paint.Align.CENTER
          val s = b.str()
          text.textSize = size
          if (maxW > 0) {
            val w = text.measureText(s)
            if (w > maxW) text.textSize = size * maxW / w
          }
          canvas.drawText(s, cx, cy - (text.descent() + text.ascent()) / 2, text)
          text.textAlign = Paint.Align.CENTER
        }
        4 -> {
          val color = b.int
          val width = b.float
          val round = b.u8() == 1
          path.reset()
          repeat(b.u16()) {
            when (b.u8()) {
              0 -> path.moveTo(b.float, b.float)
              1 -> path.lineTo(b.float, b.float)
              else -> path.close()
            }
          }
          val p = if (width > 0) line else fill
          p.color = color
          if (width > 0) {
            line.strokeWidth = width
            line.strokeCap = if (round) Paint.Cap.ROUND else Paint.Cap.BUTT
            line.strokeJoin = if (round) Paint.Join.ROUND else Paint.Join.MITER
          }
          canvas.drawPath(path, p)
        }
        5 -> {
          val cx = b.float
          val cy = b.float
          val r = b.float
          val width = b.float
          val p = if (width > 0) line.apply { strokeWidth = width } else fill
          p.color = b.int
          canvas.drawCircle(cx, cy, r, p)
        }
        6 -> {
          val x1 = b.float
          val y1 = b.float
          val x2 = b.float
          val y2 = b.float
          line.strokeWidth = b.float
          line.color = b.int
          line.strokeCap = Paint.Cap.ROUND
          canvas.drawLine(x1, y1, x2, y2, line)
        }
        7 -> {
          canvas.save()
          canvas.clipRect(b.float, b.float, b.float, b.float)
          clips++
        }
        8 -> if (clips > 0) {
          canvas.restore()
          clips--
        }
        else -> break
      }
    }
    while (clips-- > 0) canvas.restore()
  }

  private var barScroll = 0f
  private var barContentWidth = 0f
  private var panelScroll = 0f
  private var panelContentHeight = 0f
  private val barHits = ArrayList<Pair<RectF, Int>>()
  private val toolHits = ArrayList<Pair<RectF, Int>>()
  private var expandHit: RectF? = null
  private val panelHits = ArrayList<Pair<RectF, Int>>()

  private fun barSpans(l: KbLayout) = l.barSpans.ifEmpty { listOf(0f to l.width) }

  private fun drawBar(canvas: Canvas, l: KbLayout) {
    barHits.clear()
    toolHits.clear()
    expandHit = null
    val top = l.barTop
    val h = l.barHeight
    val bottom = top + h
    // The core's draw list leaves the bar empty; paint its background (no rules or separators:
    // the bar and the keys differ only in their background colour).
    fill.color = barBg
    canvas.drawRect(0f, top, l.width, bottom, fill)
    val b = bar ?: return
    val spans = barSpans(l)
    if (b.mode == Bar.IDLE || b.mode == Bar.EMOJI || b.items.isEmpty()) {
      // The clipboard (or, on the emoji panel, back to the keys) at the left end, the rest at the
      // right end; nothing else while nobody types (docs/IME-DESIGN.md 12.7).
      // On large screens undo, redo and paste follow the clipboard, a little apart from it
      // (docs/IME-IOS-PARITY.md, C3).
      val start = spans.first().first + 4 * d
      var left = start
      var x = spans.last().second - 4 * d
      for (t in b.tools.filter { Bar.onLeft(it) } + b.tools.reversed().filter { !Bar.onLeft(it) }) {
        val r = if (Bar.onLeft(t)) {
          if (t == Bar.TOOL_UNDO && left > start) left += 12 * d
          RectF(left, top, left + 48 * d, bottom).also { left += 48 * d }
        } else {
          RectF(x - 48 * d, top, x, bottom).also { x -= 48 * d }
        }
        drawTool(canvas, t, r)
        toolHits += r to t
      }
      return
    }
    // Candidates flow through the spans in order (two spans around a separating hinge).
    val (spanL, _) = spans.first()
    val spanR = spans.last().second
    val right = if (b.expandable) spanR - 44 * d else spanR
    text.textSize = 18 * sp
    text.typeface = Typeface.DEFAULT
    val ty = top + h / 2 - (text.descent() + text.ascent()) / 2
    var x = spanL + 8 * d - barScroll
    canvas.save()
    canvas.clipRect(spanL, top, right, bottom)
    for ((i, s) in b.items.withIndex()) {
      val w = max(text.measureText(s) + 24 * d, 44 * d)
      // Skip a hinge gap.
      for (k in 0 until spans.size - 1) {
        val gapL = spans[k].second
        val gapR = spans[k + 1].first
        if (x + w > gapL && x < gapR) x = gapR + 4 * d
      }
      if (x <= right && x + w >= spanL) {
        if (i == 0 && b.mode == Bar.CANDIDATES) {
          // What Space types sits on a key-coloured pill; a correction gets a small faint dot.
          fill.color = keyColor
          rect.set(x + 2 * d, top + 6 * d, x + w - 2 * d, bottom - 6 * d)
          canvas.drawRoundRect(rect, 6 * d, 6 * d, fill)
          if (b.corrected) {
            fill.color = faint
            canvas.drawCircle(x + w - 9 * d, top + 11 * d, 2f * d, fill)
          }
        }
        text.color = ink
        canvas.drawText(s, x + w / 2, ty, text)
        barHits += RectF(x, top, x + w, bottom) to i
      }
      x += w
    }
    barContentWidth = x + barScroll - spanL
    canvas.restore()
    if (b.expandable) {
      val r = RectF(right, top, spanR, bottom)
      expandHit = r
      chevron(canvas, r.centerX(), r.centerY(), b.expanded)
    }
  }

  private fun chevron(canvas: Canvas, cx: Float, cy: Float, up: Boolean) {
    val s = 5 * d
    line.color = ink
    line.strokeWidth = 1.6f * d
    line.strokeCap = Paint.Cap.ROUND
    path.reset()
    val dir = if (up) -1 else 1
    path.moveTo(cx - s, cy - dir * s / 2)
    path.lineTo(cx, cy + dir * s / 2)
    path.lineTo(cx + s, cy - dir * s / 2)
    canvas.drawPath(path, line)
    line.strokeWidth = d
  }

  private fun drawTool(canvas: Canvas, t: Int, r: RectF) {
    val active = (t == Bar.TOOL_CLIPBOARD && bar?.clipboard == true) || (t == Bar.TOOL_MORE && bar?.menu == true)
    line.color = if (active) accent else faint
    line.strokeWidth = 1.6f * d
    line.strokeCap = Paint.Cap.ROUND
    val cx = r.centerX()
    val cy = r.centerY()
    val s = 8 * d
    when (t) {
      Bar.TOOL_FLOAT -> {
        // A small keyboard lifted off the bottom edge.
        rect.set(cx - s, cy - s * 0.8f, cx + s, cy + s * 0.4f)
        canvas.drawRoundRect(rect, 2 * d, 2 * d, line)
        canvas.drawLine(cx - s, cy + s, cx + s, cy + s, line)
      }
      Bar.TOOL_DOCK -> {
        rect.set(cx - s, cy - s * 0.2f, cx + s, cy + s)
        canvas.drawRoundRect(rect, 2 * d, 2 * d, line)
      }
      Bar.TOOL_SETTINGS -> {
        canvas.drawCircle(cx, cy, s * 0.45f, line)
        for (i in 0 until 6) {
          val a = Math.PI / 3 * i
          val c = Math.cos(a).toFloat()
          val sn = Math.sin(a).toFloat()
          canvas.drawLine(cx + c * s * 0.7f, cy + sn * s * 0.7f, cx + c * s, cy + sn * s, line)
        }
      }
      Bar.TOOL_CLIPBOARD -> {
        // A clipboard: a board with a clip at the top and two lines of text.
        rect.set(cx - s * 0.75f, cy - s * 0.8f, cx + s * 0.75f, cy + s)
        canvas.drawRoundRect(rect, 2 * d, 2 * d, line)
        rect.set(cx - s * 0.35f, cy - s, cx + s * 0.35f, cy - s * 0.55f)
        canvas.drawRoundRect(rect, d, d, line)
        canvas.drawLine(cx - s * 0.4f, cy, cx + s * 0.4f, cy, line)
        canvas.drawLine(cx - s * 0.4f, cy + s * 0.45f, cx + s * 0.2f, cy + s * 0.45f, line)
      }
      Bar.TOOL_MORE -> {
        fill.color = line.color
        for (i in -1..1) canvas.drawCircle(cx + i * 6 * d, cy, 1.9f * d, fill)
      }
      Bar.TOOL_KEYBOARD -> {
        // A small keyboard: outline, two rows of dots, a space bar.
        rect.set(cx - s * 1.1f, cy - s * 0.7f, cx + s * 1.1f, cy + s * 0.7f)
        canvas.drawRoundRect(rect, 2 * d, 2 * d, line)
        fill.color = line.color
        for (row in 0..1) for (col in 0..3) {
          canvas.drawCircle(cx - s * 0.66f + col * s * 0.44f, cy - s * 0.3f + row * s * 0.32f, 0.9f * d, fill)
        }
        canvas.drawLine(cx - s * 0.45f, cy + s * 0.38f, cx + s * 0.45f, cy + s * 0.38f, line)
      }
      Bar.TOOL_DELETE -> {
        path.reset()
        path.moveTo(cx - s * 1.1f, cy)
        path.lineTo(cx - s * 0.5f, cy - s * 0.6f)
        path.lineTo(cx + s * 1.0f, cy - s * 0.6f)
        path.lineTo(cx + s * 1.0f, cy + s * 0.6f)
        path.lineTo(cx - s * 0.5f, cy + s * 0.6f)
        path.close()
        canvas.drawPath(path, line)
        canvas.drawLine(cx - s * 0.05f, cy - s * 0.25f, cx + s * 0.45f, cy + s * 0.25f, line)
        canvas.drawLine(cx - s * 0.05f, cy + s * 0.25f, cx + s * 0.45f, cy - s * 0.25f, line)
      }
      Bar.TOOL_UNDO, Bar.TOOL_REDO -> {
        // A hooked arrow: pointing left along the top, turning down and back on the right.
        // Redo is its mirror image.
        canvas.save()
        if (t == Bar.TOOL_REDO) canvas.scale(-1f, 1f, cx, cy)
        val y1 = cy - s * 0.35f
        val y2 = cy + s * 0.65f
        val rr = (y2 - y1) / 2
        val ax = cx + s * 0.25f
        path.reset()
        path.moveTo(cx - s * 0.85f, y1)
        path.lineTo(ax, y1)
        rect.set(ax - rr, y1, ax + rr, y2)
        path.arcTo(rect, -90f, 180f)
        path.lineTo(cx - s * 0.25f, y2)
        canvas.drawPath(path, line)
        canvas.drawLine(cx - s * 0.85f, y1, cx - s * 0.5f, y1 - s * 0.35f, line)
        canvas.drawLine(cx - s * 0.85f, y1, cx - s * 0.5f, y1 + s * 0.35f, line)
        canvas.restore()
      }
      Bar.TOOL_PASTE -> {
        // A tray with an arrow coming down into it.
        path.reset()
        path.moveTo(cx - s, cy + s * 0.1f)
        path.lineTo(cx - s, cy + s)
        path.lineTo(cx + s, cy + s)
        path.lineTo(cx + s, cy + s * 0.1f)
        canvas.drawPath(path, line)
        canvas.drawLine(cx, cy - s, cx, cy + s * 0.45f, line)
        canvas.drawLine(cx - s * 0.4f, cy + s * 0.05f, cx, cy + s * 0.45f, line)
        canvas.drawLine(cx + s * 0.4f, cy + s * 0.05f, cx, cy + s * 0.45f, line)
      }
      Bar.TOOL_HIDE -> {
        path.reset()
        path.moveTo(cx - s, cy - s / 3); path.lineTo(cx, cy + s / 2); path.lineTo(cx + s, cy - s / 3)
        canvas.drawPath(path, line)
      }
    }
    line.strokeWidth = d
  }

  private fun drawPanel(canvas: Canvas, l: KbLayout) {
    panelHits.clear()
    val b = bar ?: return
    val top = l.keysTop
    val bottom = l.keysBottom
    canvas.save()
    canvas.clipRect(0f, top, l.width, bottom)
    canvas.drawColor(bg)
    val emoji = b.mode == Bar.EMOJI
    text.textSize = (if (emoji) 26 else 19) * sp
    text.typeface = Typeface.DEFAULT
    text.color = ink
    line.strokeWidth = d
    val cellH = (if (emoji) 52 else 48) * d
    // Emoji: a regular grid, about 8 columns on a phone.
    val minW = if (emoji) max(44 * d, (l.width - 12 * d) / max(1, ((l.width - 12 * d) / (48 * d)).toInt())) else 56 * d
    val left = 6 * d
    val maxX = l.width - 6 * d
    var x = left
    var y = top + 4 * d - panelScroll
    for ((i, s) in b.items.withIndex()) {
      var w = if (emoji) minW else max(text.measureText(s) + 28 * d, minW)
      if (x + w > maxX && x > left) {
        x = left
        y += cellH
      }
      w = min(w, maxX - x)
      if (y + cellH >= top && y <= bottom) {
        if (i == 0 && !emoji) {
          fill.color = keyColor
          rect.set(x + 2 * d, y + 5 * d, x + w - 2 * d, y + cellH - 5 * d)
          canvas.drawRoundRect(rect, 6 * d, 6 * d, fill)
        }
        canvas.drawText(s, x + w / 2, y + cellH / 2 - (text.descent() + text.ascent()) / 2, text)
        panelHits += RectF(x, y, x + w, y + cellH) to i
      }
      x += w
    }
    panelContentHeight = y + cellH + panelScroll - top
    canvas.restore()
  }

  // ------------------------------------------------------------------ touch

  /** The current gesture belongs to the bar or the panel (not the core). */
  private enum class Local { NONE, BAR, PANEL }

  private var local = Local.NONE
  private var downX = 0f
  private var downY = 0f
  private var scroll0 = 0f
  private var dragged = false
  /** Pointers whose down went to the core. */
  private val forwarded = HashSet<Int>()

  @SuppressLint("ClickableViewAccessibility")
  override fun onTouchEvent(e: MotionEvent): Boolean {
    val l = layout ?: return false
    val i = e.actionIndex
    val id = e.getPointerId(i)
    when (e.actionMasked) {
      MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
        val x = e.getX(i)
        val y = e.getY(i)
        if (e.actionMasked == MotionEvent.ACTION_DOWN) {
          local = when {
            y >= l.barTop && y < l.barTop + l.barHeight -> Local.BAR
            bar?.expanded == true && y >= l.keysTop && y < l.keysBottom -> Local.PANEL
            else -> Local.NONE
          }
          if (local != Local.NONE) {
            downX = x
            downY = y
            scroll0 = if (local == Local.BAR) barScroll else panelScroll
            dragged = false
            return true
          }
        }
        if (local != Local.NONE) return true
        forwarded += id
        send(e, i, ImeCore.TOUCH_DOWN)
      }
      MotionEvent.ACTION_MOVE -> {
        when (local) {
          Local.BAR -> {
            if (abs(e.x - downX) > 8 * d) dragged = true
            val spans = barSpans(l)
            val visible = spans.last().second - spans.first().first - (if (bar?.expandable == true) 44 * d else 0f)
            barScroll = (scroll0 + downX - e.x).coerceIn(0f, max(0f, barContentWidth - visible + 8 * d))
            invalidate()
          }
          Local.PANEL -> {
            if (abs(e.y - downY) > 8 * d) dragged = true
            panelScroll = (scroll0 + downY - e.y).coerceIn(0f, max(0f, panelContentHeight - (l.keysBottom - l.keysTop)))
            invalidate()
          }
          Local.NONE -> for (k in 0 until e.pointerCount) {
            if (e.getPointerId(k) in forwarded) send(e, k, ImeCore.TOUCH_MOVE)
          }
        }
      }
      MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
        if (local != Local.NONE) {
          if (e.actionMasked == MotionEvent.ACTION_UP) {
            if (!dragged) tapLocal(e.x, e.y)
            local = Local.NONE
          }
          return true
        }
        if (forwarded.remove(id)) send(e, i, ImeCore.TOUCH_UP)
      }
      MotionEvent.ACTION_CANCEL -> {
        if (local == Local.NONE) {
          for (k in 0 until e.pointerCount) {
            if (forwarded.remove(e.getPointerId(k))) send(e, k, ImeCore.TOUCH_CANCEL)
          }
        }
        forwarded.clear()
        local = Local.NONE
      }
    }
    return true
  }

  private fun send(e: MotionEvent, index: Int, action: Int) {
    val x = e.getX(index)
    val y = e.getY(index)
    // Screen coordinates of this pointer (drags the floating keyboard).
    val rawX = x + (e.rawX - e.x)
    val rawY = y + (e.rawY - e.y)
    listener.onKeyTouch(action, e.getPointerId(index), x, y, rawX, rawY, e.eventTime)
  }

  private fun tapLocal(x: Float, y: Float) {
    if (local == Local.PANEL) {
      panelHits.firstOrNull { it.first.contains(x, y) }?.let { listener.onBar(ImeCore.BAR_PICK, it.second) }
      return
    }
    expandHit?.let {
      if (it.contains(x, y)) {
        listener.onBar(ImeCore.BAR_EXPAND, 0)
        return
      }
    }
    toolHits.firstOrNull { it.first.contains(x, y) }?.let {
      listener.onBar(ImeCore.BAR_TOOL, it.second)
      return
    }
    barHits.firstOrNull { it.first.contains(x, y) }?.let { listener.onBar(ImeCore.BAR_PICK, it.second) }
  }

  /** A bar target chosen without touch (accessibility). */
  fun barClick(kind: Int, index: Int) = listener.onBar(kind, index)

  /** Forgets a gesture in progress (the keyboard was hidden or the field changed). */
  fun cancelTouches() {
    forwarded.clear()
    local = Local.NONE
  }

  // ------------------------------------------------------------------ accessibility

  var access: ImeAccess? = null

  override fun dispatchHoverEvent(event: MotionEvent): Boolean =
    access?.dispatchHoverEvent(event) == true || super.dispatchHoverEvent(event)

  /** Spoken names of the candidate bar's targets, for [ImeAccess]. */
  fun barTargets(): List<Triple<RectF, Int, Int>> {
    val out = ArrayList<Triple<RectF, Int, Int>>()
    for ((r, i) in barHits) out += Triple(RectF(r), ImeCore.BAR_PICK, i)
    expandHit?.let { out += Triple(RectF(it), ImeCore.BAR_EXPAND, 0) }
    for ((r, t) in toolHits) out += Triple(RectF(r), ImeCore.BAR_TOOL, t)
    if (bar?.expanded == true) for ((r, i) in panelHits) out += Triple(RectF(r), ImeCore.BAR_PICK, i)
    return out
  }
}
