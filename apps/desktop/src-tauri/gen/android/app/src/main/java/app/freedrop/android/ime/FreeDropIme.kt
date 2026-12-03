package app.freedrop.android.ime

import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.inputmethodservice.InputMethodService
import android.os.SystemClock
import android.text.InputType
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import androidx.core.util.Consumer
import androidx.window.java.layout.WindowInfoTrackerCallbackAdapter
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowLayoutInfo
import app.freedrop.android.L

/**
 * The FreeDrop keyboard (docs/IME-DESIGN.md).
 *
 * Typing model (Chinese): letters build up a composition shown in the text field; the engine
 * reads it as pinyin and lists candidates. Space takes the first candidate, a tap takes any;
 * a candidate that covers only the first syllables leaves the rest to choose next. Enter types
 * the letters themselves. Right after space took a candidate, delete brings the letters back.
 *
 * Copying: when this is the default keyboard, FreeDrop's own process may read the clipboard in
 * the background, so the existing clipboard bridge sees copies made in any app (it honours the
 * "hand copies to FreeDrop" switch of this keyboard, see ClipboardBridge).
 */
class FreeDropIme : InputMethodService(), KeyboardView.Listener {
  private var root: FrameLayout? = null
  private var kb: KeyboardView? = null

  private var page = Page.LETTERS
  private var chinese = true
  /** Password and number fields: no Chinese, no learning. */
  private var plainOnly = false
  private var learnHere = true
  private var enterAction = EditorInfo.IME_ACTION_NONE

  private data class Press(val c: Char, val alts: String)
  private val presses = ArrayList<Press>()
  private val committed = StringBuilder()
  private val pieces = ArrayList<Pair<String, String>>()
  private var decoded: ImeEngine.Decoded? = null
  private var predictions: List<String> = emptyList()
  private var lastText = ""
  private var undo: Pair<String, List<Press>>? = null
  private var pendingTouch: Triple<Key, Float, Float>? = null
  private var lastSpaceAt = 0L
  private var lastShiftAt = 0L

  private var hinge: Hinge? = null
  private var layoutAdapter: WindowInfoTrackerCallbackAdapter? = null
  private val layoutListener = Consumer<WindowLayoutInfo> { info -> onWindowLayout(info) }
  private var bottomInset = 0
  private var sideInsets = 0 to 0
  private var floatPos: Pair<Float, Float>? = null

  private val composing get() = presses.isNotEmpty() || committed.isNotEmpty()

  override fun onCreate() {
    super.onCreate()
    L.init(this)
    ImeEngine.start(this) { root?.post { if (composing) refresh() else showLetters() } }
    try {
      val adapter = WindowInfoTrackerCallbackAdapter(WindowInfoTracker.getOrCreate(this))
      adapter.addWindowLayoutInfoListener(this, mainExecutor, layoutListener)
      layoutAdapter = adapter
    } catch (t: Throwable) {
      // Not every device or Android version reports folding features to a keyboard.
      layoutAdapter = null
    }
  }

  override fun onDestroy() {
    try {
      layoutAdapter?.removeWindowLayoutInfoListener(layoutListener)
    } catch (_: Throwable) {}
    ImeEngine.saveLater()
    super.onDestroy()
  }

  private fun onWindowLayout(info: WindowLayoutInfo) {
    val f = info.displayFeatures.filterIsInstance<FoldingFeature>().firstOrNull()
    hinge = f?.let {
      Hinge(
        it.bounds.left.toFloat(), it.bounds.top.toFloat(), it.bounds.right.toFloat(), it.bounds.bottom.toFloat(),
        vertical = it.orientation == FoldingFeature.Orientation.VERTICAL,
        halfOpened = it.state == FoldingFeature.State.HALF_OPENED,
        separating = it.isSeparating || it.occlusionType == FoldingFeature.OcclusionType.FULL,
      )
    }
    replan()
  }

  override fun onCreateInputView(): View {
    val r = FrameLayout(this)
    val k = KeyboardView(this, this)
    r.addView(k, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.START))
    r.setOnApplyWindowInsetsListener { _, insets ->
      val nav = if (android.os.Build.VERSION.SDK_INT >= 30) {
        insets.getInsets(WindowInsets.Type.navigationBars() or WindowInsets.Type.displayCutout())
      } else null
      val newBottom = nav?.bottom ?: 0
      val newSides = (nav?.left ?: 0) to (nav?.right ?: 0)
      if (newBottom != bottomInset || newSides != sideInsets) {
        bottomInset = newBottom
        sideInsets = newSides
        r.post { replan() }
      }
      insets
    }
    root = r
    kb = k
    replan()
    return r
  }

  override fun onEvaluateFullscreenMode() = false

  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    replan()
  }

  // ------------------------------------------------------------------ input fields

  override fun onStartInputView(info: EditorInfo, restarting: Boolean) {
    super.onStartInputView(info, restarting)
    val cls = info.inputType and InputType.TYPE_MASK_CLASS
    val variation = info.inputType and InputType.TYPE_MASK_VARIATION
    val password = (cls == InputType.TYPE_CLASS_TEXT && (variation == InputType.TYPE_TEXT_VARIATION_PASSWORD ||
      variation == InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD || variation == InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD)) ||
      (cls == InputType.TYPE_CLASS_NUMBER && variation == InputType.TYPE_NUMBER_VARIATION_PASSWORD)
    val numeric = cls == InputType.TYPE_CLASS_NUMBER || cls == InputType.TYPE_CLASS_PHONE || cls == InputType.TYPE_CLASS_DATETIME
    val noLearn = (info.imeOptions and EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING) != 0
    plainOnly = password || numeric
    learnHere = !password && !noLearn && !numeric
    chinese = !plainOnly && ImePrefs.chinese(this)
    page = if (numeric) Page.SYMBOLS else Page.LETTERS
    val multiLine = (info.inputType and InputType.TYPE_TEXT_FLAG_MULTI_LINE) != 0
    val action = info.imeOptions and EditorInfo.IME_MASK_ACTION
    enterAction = if ((info.imeOptions and EditorInfo.IME_FLAG_NO_ENTER_ACTION) != 0 || multiLine) EditorInfo.IME_ACTION_NONE else action
    if (ImeEngine.ready) ImeEngine.setLearning(learnHere && ImePrefs.learning(this))
    resetComposition()
    lastText = ""
    undo = null
    pendingTouch = null
    val k = kb ?: return
    k.touch.lambda = when (ImePrefs.touchAreas(this)) { "off" -> 0f; "strong" -> 1.6f; else -> 1f }
    k.touch.personal = ImePrefs.personalTouch(this) && learnHere
    k.showZones = ImePrefs.showTouchAreas(this)
    k.cancelTouches()
    k.expanded = false
    k.shift = KeyboardView.Shift.OFF
    replan()
    updateAutoCap()
    showLetters()
  }

  override fun onFinishInputView(finishingInput: Boolean) {
    // An unfinished composition is dropped rather than typed as letters.
    if (composing) currentInputConnection?.setComposingText("", 1)
    resetComposition()
    kb?.cancelTouches()
    saveOffsets()
    ImeEngine.saveLater()
    super.onFinishInputView(finishingInput)
  }

  override fun onUpdateSelection(oldSelStart: Int, oldSelEnd: Int, newSelStart: Int, newSelEnd: Int, candidatesStart: Int, candidatesEnd: Int) {
    super.onUpdateSelection(oldSelStart, oldSelEnd, newSelStart, newSelEnd, candidatesStart, candidatesEnd)
    if (composing && (candidatesStart < 0 || newSelStart != candidatesEnd || newSelEnd != candidatesEnd)) {
      // The cursor moved away from the composition (tapped elsewhere): give it up.
      currentInputConnection?.setComposingText("", 1)
      resetComposition()
      showLetters()
    }
    if (!composing) updateAutoCap()
  }

  private fun enterLabel(): String? = when (enterAction) {
    EditorInfo.IME_ACTION_GO -> L.t("ime.go")
    EditorInfo.IME_ACTION_SEARCH -> L.t("ime.search")
    EditorInfo.IME_ACTION_SEND -> L.t("ime.send")
    EditorInfo.IME_ACTION_NEXT -> L.t("ime.next")
    EditorInfo.IME_ACTION_DONE -> L.t("ime.done")
    else -> null
  }

  // ------------------------------------------------------------------ layout

  private fun posture(): String {
    val c = resources.configuration
    return if (c.smallestScreenWidthDp >= 600) "large" else "phone"
  }

  private fun replan() {
    val k = kb ?: return
    val r = root ?: return
    val dm = resources.displayMetrics
    val floating = ImePrefs.floating(this, posture())
    val input = PlanInput(
      widthPx = dm.widthPixels,
      heightPx = dm.heightPixels,
      density = dm.density,
      hinge = hinge,
      page = page,
      chinese = chinese,
      floating = floating,
      split = ImePrefs.split(this),
      bottomInsetPx = bottomInset,
      leftInsetPx = sideInsets.first,
      rightInsetPx = sideInsets.second,
    )
    val plan = LayoutPlanner.plan(input)
    val oldForm = k.plan?.form
    k.plan = plan
    k.chinese = chinese
    k.enterLabel = enterLabel()
    k.tools = buildList {
      add(if (plan.form == Form.FLOATING) "dock" else "float")
      add("settings")
      add("hide")
    }
    if (oldForm != plan.form) loadOffsets(plan.form)
    val lp = k.layoutParams as FrameLayout.LayoutParams
    if (plan.form == Form.FLOATING) {
      // A transparent full-height window; only the keyboard itself takes touches (onComputeInsets).
      r.setBackgroundColor(Color.TRANSPARENT)
      r.layoutParams?.height = ViewGroup.LayoutParams.MATCH_PARENT
      window?.window?.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
      val pos = floatPos ?: ImePrefs.floatingPos(this, posture())
      val maxX = (dm.widthPixels - plan.width).toFloat().coerceAtLeast(0f)
      val maxY = (dm.heightPixels - plan.height - bottomInset).toFloat().coerceAtLeast(0f)
      val x = (pos?.first ?: plan.offsetX.toFloat()).coerceIn(0f, maxX)
      val y = (pos?.second ?: maxY).coerceIn(0f, maxY)
      floatPos = x to y
      lp.gravity = Gravity.TOP or Gravity.START
      lp.leftMargin = x.toInt()
      lp.topMargin = y.toInt()
      lp.bottomMargin = 0
    } else {
      r.setBackgroundColor(paperColor())
      r.layoutParams?.height = ViewGroup.LayoutParams.WRAP_CONTENT
      window?.window?.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
      lp.gravity = Gravity.BOTTOM or Gravity.START
      lp.leftMargin = plan.offsetX
      lp.topMargin = 0
      lp.bottomMargin = 0
    }
    k.layoutParams = lp
    r.requestLayout()
  }

  private fun paperColor(): Int {
    val night = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
    return if (night) 0xFF141413.toInt() else 0xFFFBFAF7.toInt()
  }

  override fun onComputeInsets(outInsets: InputMethodService.Insets) {
    super.onComputeInsets(outInsets)
    val k = kb ?: return
    val r = root ?: return
    if (k.plan?.form == Form.FLOATING && r.height > 0) {
      // The app keeps its whole window; touches outside the keyboard go through to it.
      outInsets.contentTopInsets = r.height
      outInsets.visibleTopInsets = r.height
      outInsets.touchableInsets = InputMethodService.Insets.TOUCHABLE_INSETS_REGION
      outInsets.touchableRegion.set(k.left, k.top, k.right, k.bottom)
    }
  }

  override fun onFloatMove(dx: Float, dy: Float, done: Boolean) {
    val k = kb ?: return
    val p = k.plan ?: return
    val dm = resources.displayMetrics
    val (x0, y0) = floatPos ?: return
    val x = (x0 + dx).coerceIn(0f, (dm.widthPixels - p.width).toFloat().coerceAtLeast(0f))
    val y = (y0 + dy).coerceIn(0f, (dm.heightPixels - p.height - bottomInset).toFloat().coerceAtLeast(0f))
    floatPos = x to y
    val lp = k.layoutParams as FrameLayout.LayoutParams
    lp.leftMargin = x.toInt()
    lp.topMargin = y.toInt()
    k.layoutParams = lp
    if (done) ImePrefs.setFloatingPos(this, posture(), x, y)
  }

  private fun loadOffsets(form: Form) {
    kb?.touch?.decodeOffsets(ImePrefs.offsets(this, form.name))
  }

  private fun saveOffsets() {
    val k = kb ?: return
    val form = k.plan?.form ?: return
    if (k.touch.personal) ImePrefs.setOffsets(this, form.name, k.touch.encodeOffsets())
  }

  // ------------------------------------------------------------------ composition

  private fun resetComposition() {
    presses.clear()
    committed.setLength(0)
    pieces.clear()
    decoded = null
  }

  private fun letterString() = presses.joinToString("") { it.c.toString() }

  /** Shows the state of an idle keyboard: predictions if any, otherwise the tools. */
  private fun showLetters() {
    val k = kb ?: return
    if (!composing) {
      k.letters = if (chinese && page == Page.LETTERS) ImeEngine.letters("") else null
      if (predictions.isNotEmpty()) k.setBar(KeyboardView.BarMode.PREDICTIONS, predictions, false)
      else k.setBar(KeyboardView.BarMode.EMPTY, emptyList(), false)
    }
  }

  private fun refresh() {
    val k = kb ?: return
    val ic = currentInputConnection
    if (!composing) {
      ic?.setComposingText("", 1)
      showLetters()
      return
    }
    val letters = letterString()
    val d = if (letters.isEmpty()) null else ImeEngine.decodeKeys(letters, presses.joinToString(";") { it.alts })
    decoded = d
    val shown = committed.toString() + (d?.preedit?.takeIf { it.isNotEmpty() } ?: letters)
    ic?.setComposingText(shown, 1)
    val cands = d?.candidates.orEmpty()
    k.setBar(KeyboardView.BarMode.CANDIDATES, cands.map { it.text }, cands.firstOrNull()?.corrected == true)
    k.letters = d?.next ?: ImeEngine.letters(letters)
  }

  private fun addLetter(c: Char, alts: List<Pair<Char, Float>>) {
    predictions = emptyList()
    val spec = if (alts.isEmpty()) "$c:0" else alts.joinToString(",") { "${it.first}:${"%.3f".format(java.util.Locale.ROOT, it.second)}" }
    presses += Press(c, spec)
    refresh()
  }

  /** Takes candidate [i]; the rest of the letters stay for the next choice. */
  private fun pick(i: Int) {
    val d = decoded ?: return
    val cand = d.candidates.getOrNull(i) ?: return
    committed.append(cand.text)
    pieces += cand.text to cand.reading
    val n = cand.consumed.coerceIn(0, presses.size)
    val used = presses.subList(0, n).toList()
    repeat(n) { presses.removeAt(0) }
    // Letters left are only apostrophes: nothing more to choose.
    if (presses.all { it.c == '\'' }) presses.clear()
    kb?.expanded = false
    if (presses.isEmpty()) finishComposition(used) else refresh()
  }

  private fun finishComposition(lastUsed: List<Press> = emptyList()) {
    val text = committed.toString()
    val ic = currentInputConnection
    if (text.isNotEmpty()) {
      ic?.commitText(text, 1)
      if (learnHere && ImePrefs.learning(this)) {
        val ps = pieces.filter { it.second.isNotEmpty() }
        for ((t, r) in ps) ImeEngine.learn(t, r)
        if (ps.size > 1) ImeEngine.learn(ps.joinToString("") { it.first }, ps.joinToString(" ") { it.second })
        if (lastText.isNotEmpty()) ImeEngine.learnPair(lastText, text)
      }
      lastText = text
    }
    resetComposition()
    predictions = ImeEngine.predictions(text).take(24)
    showLetters()
  }

  /** Ends a composition by taking the first candidate (before punctuation etc.). */
  private fun takeFirst() {
    while (presses.isNotEmpty()) {
      val before = presses.size
      if (decoded?.candidates.isNullOrEmpty()) {
        committed.append(letterString())
        presses.clear()
        break
      }
      pick(0)
      if (presses.size == before) break
      if (presses.isEmpty()) return
    }
    if (composing) finishComposition()
  }

  private fun commitPlain(s: String) {
    currentInputConnection?.commitText(s, 1)
  }

  // ------------------------------------------------------------------ keys

  override fun onKey(key: Key, alts: List<Pair<Char, Float>>, x: Float, y: Float) {
    // A touch counts for personal offsets once the next key is not a delete.
    pendingTouch?.let { (k, px, py) -> if (key.kind != KeyKind.DELETE) kb?.touch?.learn(k, px, py) }
    pendingTouch = if (key.kind == KeyKind.LETTER) Triple(key, x, y) else null
    if (key.kind != KeyKind.DELETE) undo = null
    val k = kb ?: return
    when (key.kind) {
      KeyKind.LETTER -> {
        val c = key.text[0]
        if (chinese && page == Page.LETTERS && k.shift == KeyboardView.Shift.OFF) {
          addLetter(c, alts)
        } else {
          if (composing) takeFirst()
          predictions = emptyList()
          commitPlain(if (k.shift != KeyboardView.Shift.OFF) c.uppercaseChar().toString() else c.toString())
          if (k.shift == KeyboardView.Shift.ONCE) k.shift = KeyboardView.Shift.OFF
          showLetters()
        }
      }
      KeyKind.CHAR -> {
        if (composing && key.text == "'" && presses.isNotEmpty()) {
          presses += Press('\'', "':0")
          refresh()
          return
        }
        if (composing) takeFirst()
        predictions = emptyList()
        commitPlain(key.text)
        showLetters()
        updateAutoCap()
      }
      KeyKind.SPACE -> {
        if (composing) {
          val before = presses.toList()
          val first = decoded?.candidates?.firstOrNull()
          if (first == null) {
            committed.append(letterString())
            presses.clear()
            finishComposition()
          } else {
            val startCommitted = committed.length
            takeFirst()
            val typed = lastText.takeIf { startCommitted == 0 }
            if (typed != null) undo = typed to before
          }
          return
        }
        val now = SystemClock.uptimeMillis()
        val ic = currentInputConnection
        if (ImePrefs.doubleSpacePeriod(this) && now - lastSpaceAt < 450 && ic?.getTextBeforeCursor(2, 0)?.let { it.length == 2 && it[1] == ' ' && it[0] != ' ' } == true) {
          ic.deleteSurroundingText(1, 0)
          commitPlain(if (chinese) "。" else ". ")
          lastSpaceAt = 0
          updateAutoCap()
        } else {
          commitPlain(" ")
          lastSpaceAt = now
        }
        predictions = emptyList()
        showLetters()
      }
      KeyKind.ENTER -> {
        if (composing) {
          committed.append(letterString().replace("'", ""))
          presses.clear()
          pieces.clear()
          finishComposition()
          return
        }
        predictions = emptyList()
        showLetters()
        if (enterAction != EditorInfo.IME_ACTION_NONE) {
          currentInputConnection?.performEditorAction(enterAction)
        } else {
          sendDownUpKeyEvents(KeyEvent.KEYCODE_ENTER)
        }
      }
      KeyKind.SHIFT -> {
        val now = SystemClock.uptimeMillis()
        k.shift = when {
          now - lastShiftAt < 350 && k.shift == KeyboardView.Shift.ONCE -> KeyboardView.Shift.LOCK
          k.shift == KeyboardView.Shift.OFF -> KeyboardView.Shift.ONCE
          else -> KeyboardView.Shift.OFF
        }
        lastShiftAt = now
      }
      KeyKind.PAGE -> {
        page = Page.valueOf(key.text)
        replan()
        showLetters()
      }
      KeyKind.GLOBE -> {
        if (plainOnly) return
        if (composing) {
          committed.append(letterString().replace("'", ""))
          presses.clear()
          pieces.clear()
          finishComposition()
        }
        chinese = !chinese
        ImePrefs.setChinese(this, chinese)
        predictions = emptyList()
        replan()
        updateAutoCap()
        showLetters()
      }
      KeyKind.DELETE -> {}
    }
  }

  override fun onAlt(key: Key, text: String) {
    pendingTouch = null
    undo = null
    if (composing) takeFirst()
    commitPlain(text)
  }

  override fun onDelete(repeat: Int) {
    pendingTouch = null
    val ic = currentInputConnection ?: return
    if (presses.isNotEmpty()) {
      presses.removeAt(presses.size - 1)
      if (presses.isEmpty() && committed.isEmpty()) {
        ic.setComposingText("", 1)
        resetComposition()
        showLetters()
      } else {
        refresh()
      }
      return
    }
    if (committed.isNotEmpty()) {
      committed.setLength(committed.length - 1)
      pieces.clear()
      refresh()
      return
    }
    val u = undo
    if (u != null && repeat == 0) {
      undo = null
      val before = ic.getTextBeforeCursor(u.first.length, 0)?.toString()
      if (before == u.first) {
        ic.deleteSurroundingText(u.first.length, 0)
        presses.addAll(u.second)
        predictions = emptyList()
        refresh()
        return
      }
    }
    undo = null
    predictions = emptyList()
    val selected = ic.getSelectedText(0)
    if (!selected.isNullOrEmpty()) {
      ic.commitText("", 1)
    } else {
      sendDownUpKeyEvents(KeyEvent.KEYCODE_DEL)
    }
    showLetters()
    if (repeat == 0) updateAutoCap()
  }

  override fun onCursor(dx: Int, dy: Int) {
    if (composing) return
    val code = if (dx > 0) KeyEvent.KEYCODE_DPAD_RIGHT else KeyEvent.KEYCODE_DPAD_LEFT
    repeat(kotlin.math.abs(dx)) { sendDownUpKeyEvents(code) }
    val vcode = if (dy > 0) KeyEvent.KEYCODE_DPAD_DOWN else KeyEvent.KEYCODE_DPAD_UP
    repeat(kotlin.math.abs(dy)) { sendDownUpKeyEvents(vcode) }
  }

  override fun onGlobeLong() {
    (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).showInputMethodPicker()
  }

  override fun onCandidate(index: Int) {
    val k = kb ?: return
    pendingTouch = null
    undo = null
    when (k.barMode) {
      KeyboardView.BarMode.CANDIDATES -> pick(index)
      KeyboardView.BarMode.PREDICTIONS -> {
        val w = predictions.getOrNull(index) ?: return
        commitPlain(w)
        if (learnHere && ImePrefs.learning(this) && lastText.isNotEmpty()) ImeEngine.learnPair(lastText, w)
        lastText = w
        predictions = ImeEngine.predictions(w).take(24)
        showLetters()
      }
      KeyboardView.BarMode.EMPTY -> {}
    }
  }

  override fun onTool(name: String) {
    val k = kb ?: return
    when (name) {
      "expand" -> k.expanded = !k.expanded
      "float", "dock" -> {
        ImePrefs.setFloating(this, posture(), name == "float")
        floatPos = null
        replan()
      }
      "settings" -> startActivity(Intent(this, ImeSettingsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
      "hide" -> requestHideSelf(0)
    }
  }

  private fun updateAutoCap() {
    val k = kb ?: return
    if (chinese || page != Page.LETTERS || k.shift == KeyboardView.Shift.LOCK) return
    val info = currentInputEditorInfo ?: return
    val caps = info.inputType != InputType.TYPE_NULL && (currentInputConnection?.getCursorCapsMode(info.inputType) ?: 0) != 0
    k.shift = if (caps) KeyboardView.Shift.ONCE else KeyboardView.Shift.OFF
  }
}
