package app.freedrop.android.ime

import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.inputmethodservice.InputMethodService
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.RoundedCorner
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import androidx.core.util.Consumer
import androidx.core.view.ViewCompat
import androidx.window.java.layout.WindowInfoTrackerCallbackAdapter
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowLayoutInfo
import app.freedrop.android.ClipboardBridge
import app.freedrop.android.L
import app.freedrop.android.MainActivity
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.Executors

/**
 * The FreeDrop keyboard: a thin shell around the Rust keyboard core (docs/IME-BRIDGE.md). It
 * forwards Android's callbacks and touches to [ImeCore] and carries out the frames it gets back:
 * edits, timers, layout and the draw list. All typing logic is in Rust.
 *
 * Runs in its own `:ime` process, which loads only `libfreedrop_ime.so`. Copies made while this is
 * the default keyboard reach FreeDrop's clipboard sync through the main process (ClipboardBridge),
 * not through this service.
 */
class FreeDropIme : InputMethodService(), KeyboardView.Listener {
  private val main = Handler(Looper.getMainLooper())
  /** Unpacking, opening and saving the dictionary: never on the typing path. */
  private val worker = Executors.newSingleThreadExecutor()

  private var root: FrameLayout? = null
  private var view: KeyboardView? = null
  private var access: ImeAccess? = null
  private var ready = false

  private var layout: KbLayout? = null
  private var hinge: IntArray? = null
  private var hingeFlags = 0
  private var insets = Triple(0, 0, 0) // left, right, bottom
  /** The larger of the screen's two bottom corner radii, px (0 when square or unknown). */
  private var corner = 0
  private var clipboard: ClipboardManager? = null
  private val clipListener = ClipboardManager.OnPrimaryClipChangedListener { onClipChanged() }

  private var adapter: WindowInfoTrackerCallbackAdapter? = null
  private val foldListener = Consumer<WindowLayoutInfo> { onFold(it) }
  private val tick = Runnable { apply(ImeCore.tick(android.os.SystemClock.uptimeMillis())) }

  override fun onCreate() {
    super.onCreate()
    L.init(this)
    ready = startCore()
    try {
      adapter = WindowInfoTrackerCallbackAdapter(WindowInfoTracker.getOrCreate(this)).also {
        it.addWindowLayoutInfoListener(this, mainExecutor, foldListener)
      }
    } catch (_: Throwable) {
      // Not every device reports folding features to a keyboard.
      adapter = null
    }
    if (ready) {
      clipboard = (getSystemService(CLIPBOARD_SERVICE) as? ClipboardManager)?.also {
        it.addPrimaryClipChangedListener(clipListener)
      }
    }
  }

  private fun startCore(): Boolean {
    ImeCore.loadError?.let {
      Log.e(TAG, "libfreedrop_ime.so could not be loaded", it)
      return false
    }
    val v = ImeCore.version()
    if (v != ImeCore.VERSION) {
      Log.e(TAG, "keyboard core speaks version $v, the shell ${ImeCore.VERSION}")
      return false
    }
    val err = ImeCore.init(configDir(this).path, dataDir(this).path, L.lang)
    if (err.isNotEmpty()) Log.e(TAG, "keyboard core: $err")
    return err.isEmpty()
  }

  override fun onDestroy() {
    try {
      adapter?.removeWindowLayoutInfoListener(foldListener)
    } catch (_: Throwable) {}
    main.removeCallbacks(tick)
    clipboard?.removePrimaryClipChangedListener(clipListener)
    if (ready) worker.execute { ImeCore.save() }
    worker.shutdown()
    super.onDestroy()
  }

  // ------------------------------------------------------------------ window

  override fun onCreateInputView(): View {
    val r = FrameLayout(this)
    if (!ready) return r
    val k = KeyboardView(this, this)
    r.addView(k, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.START))
    r.setOnApplyWindowInsetsListener { _, wi ->
      val i = wi.getInsets(WindowInsets.Type.navigationBars() or WindowInsets.Type.displayCutout())
      val now = Triple(i.left, i.right, i.bottom)
      val c = cornerRadius(wi)
      if (now != insets || c != corner) {
        insets = now
        corner = c
        r.post { sendWindow() }
      }
      wi
    }
    val a = ImeAccess(k, { readNodes(ImeCore.nodes()) }, { id -> apply(ImeCore.nodeClick(id)) })
    ViewCompat.setAccessibilityDelegate(k, a)
    k.access = a
    root = r
    view = k
    access = a
    layout = null
    sendWindow()
    return r
  }

  override fun onEvaluateFullscreenMode() = false

  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    sendWindow()
  }

  private fun onFold(info: WindowLayoutInfo) {
    val f = info.displayFeatures.filterIsInstance<FoldingFeature>().firstOrNull()
    hinge = f?.bounds?.let { intArrayOf(it.left, it.top, it.right, it.bottom) }
    hingeFlags = if (f == null) 0 else {
      1 or
        (if (f.orientation == FoldingFeature.Orientation.VERTICAL) 2 else 0) or
        (if (f.state == FoldingFeature.State.HALF_OPENED) 4 else 0) or
        (if (f.isSeparating || f.occlusionType == FoldingFeature.OcclusionType.FULL) 8 else 0)
    }
    sendWindow()
  }

  private fun sendWindow() {
    if (!ready || view == null) return
    val dm = resources.displayMetrics
    val c = resources.configuration
    val night = (c.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
    val h = hinge ?: IntArray(4)
    apply(
      ImeCore.window(
        dm.widthPixels, dm.heightPixels, dm.density, c.fontScale,
        insets.first, insets.second, insets.third,
        h[0], h[1], h[2], h[3], hingeFlags, night, corner,
      ),
    )
  }

  private fun cornerRadius(wi: WindowInsets): Int {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return 0
    val l = wi.getRoundedCorner(RoundedCorner.POSITION_BOTTOM_LEFT)?.radius ?: 0
    val r = wi.getRoundedCorner(RoundedCorner.POSITION_BOTTOM_RIGHT)?.radius ?: 0
    return maxOf(l, r)
  }

  // ------------------------------------------------------------------ clipboard

  /**
   * FreeDrop (main process) wrote a text from another device to the clipboard: the core keeps it,
   * in memory only, for the clipboard panel. Sensitive clips are never handed over.
   */
  private fun onClipChanged() {
    if (!ready) return
    val cm = clipboard ?: return
    val d = cm.primaryClipDescription ?: return
    if (d.label != ClipboardBridge.LABEL) return
    if (d.extras?.getBoolean(ClipboardBridge.EXTRA_IS_SENSITIVE, false) == true) return
    if (!d.hasMimeType("text/*")) return
    val text = try {
      cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
    } catch (_: Throwable) {
      null
    } ?: return
    apply(ImeCore.clipSynced(text, android.os.SystemClock.uptimeMillis()))
  }

  /** The clipboard as it is now, for the panel: (text, sensitive). */
  private fun readClipboard(): Pair<String?, Boolean> {
    val cm = clipboard ?: return null to false
    return try {
      val clip = cm.primaryClip ?: return null to false
      val sensitive = clip.description?.extras?.getBoolean(ClipboardBridge.EXTRA_IS_SENSITIVE, false) == true
      val text = clip.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString()
      text to sensitive
    } catch (_: Throwable) {
      null to false
    }
  }

  override fun onComputeInsets(outInsets: Insets) {
    super.onComputeInsets(outInsets)
    val l = layout ?: return
    val r = root ?: return
    if (l.fullWindow && r.height > 0) {
      // A transparent full-screen window: the app keeps all of it except the floating keyboard.
      outInsets.contentTopInsets = r.height
      outInsets.visibleTopInsets = r.height
      outInsets.touchableInsets = Insets.TOUCHABLE_INSETS_REGION
      outInsets.touchableRegion.set(l.touch[0].toInt(), l.touch[1].toInt(), l.touch[2].toInt(), l.touch[3].toInt())
    }
  }

  // ------------------------------------------------------------------ input fields

  override fun onStartInputView(info: EditorInfo, restarting: Boolean) {
    super.onStartInputView(info, restarting)
    if (!ready) return
    view?.cancelTouches()
    apply(ImeCore.startInput(info.inputType, info.imeOptions, restarting))
  }

  override fun onFinishInputView(finishingInput: Boolean) {
    if (ready) {
      view?.cancelTouches()
      apply(ImeCore.finishInput())
    }
    super.onFinishInputView(finishingInput)
  }

  override fun onUpdateSelection(oldSelStart: Int, oldSelEnd: Int, newSelStart: Int, newSelEnd: Int, candidatesStart: Int, candidatesEnd: Int) {
    super.onUpdateSelection(oldSelStart, oldSelEnd, newSelStart, newSelEnd, candidatesStart, candidatesEnd)
    if (ready) apply(ImeCore.selection(oldSelStart, oldSelEnd, newSelStart, newSelEnd, candidatesStart, candidatesEnd))
  }

  // ------------------------------------------------------------------ from the view

  override fun onKeyTouch(action: Int, pointer: Int, x: Float, y: Float, rawX: Float, rawY: Float, time: Long) {
    apply(ImeCore.touch(action, pointer, x, y, rawX, rawY, time))
  }

  override fun onBar(kind: Int, index: Int) {
    apply(ImeCore.bar(kind, index))
  }

  // ------------------------------------------------------------------ frames

  /** Carries out a frame (docs/IME-BRIDGE.md, section 4). */
  private fun apply(buffer: ByteBuffer?) {
    val f = try {
      Frame.read(buffer)
    } catch (t: Throwable) {
      Log.e(TAG, "unreadable frame", t)
      null
    } ?: return
    var query: Action? = null
    val ic = currentInputConnection
    for (a in f.actions) {
      when (a) {
        is Action.Commit -> ic?.commitText(a.text, 1)
        is Action.Composing -> ic?.setComposingText(a.text, 1)
        Action.FinishComposing -> ic?.finishComposingText()
        is Action.DeleteBefore -> ic?.deleteSurroundingText(a.n, 0)
        is Action.Key -> sendDownUpKeyEvents(a.code)
        is Action.EditorAction -> ic?.performEditorAction(a.action)
        Action.Backspace -> {
          if (!ic?.getSelectedText(0).isNullOrEmpty()) ic?.commitText("", 1) else sendDownUpKeyEvents(KeyEvent.KEYCODE_DEL)
        }
        is Action.Haptic -> view?.performHapticFeedback(
          if (a.kind == 1) HapticFeedbackConstants.LONG_PRESS else HapticFeedbackConstants.KEYBOARD_TAP,
        )
        Action.ImePicker -> (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).showInputMethodPicker()
        Action.OpenSettings -> openSettings()
        Action.Hide -> requestHideSelf(0)
        Action.LoadDictionary -> loadDictionary()
        Action.Save -> worker.execute { ImeCore.save() }
        is Action.QueryTextBefore, is Action.QueryCaps, is Action.QueryClipboard -> query = a
      }
    }
    f.layout?.let { applyLayout(it) }
    view?.let { v ->
      f.bar?.let { v.bar = it }
      if (f.palette != null && f.ops != null) v.setDrawList(f.palette, f.ops)
    }
    if (f.nodesChanged) access?.keysChanged()
    main.removeCallbacks(tick)
    if (f.wakeAt >= 0) main.postAtTime(tick, f.wakeAt)
    // The answer is a new frame (it may ask again).
    when (val q = query) {
      is Action.QueryTextBefore -> apply(ImeCore.answer(q.id, ic?.getTextBeforeCursor(q.n, 0)?.toString(), false))
      is Action.QueryCaps -> {
        val type = currentInputEditorInfo?.inputType ?: 0
        val caps = type != 0 && (ic?.getCursorCapsMode(type) ?: 0) != 0
        apply(ImeCore.answer(q.id, null, caps))
      }
      is Action.QueryClipboard -> {
        val (text, sensitive) = readClipboard()
        apply(ImeCore.answer(q.id, text, sensitive))
      }
      else -> {}
    }
  }

  private fun applyLayout(l: KbLayout) {
    val r = root ?: return
    val v = view ?: return
    val old = layout
    layout = l
    if (old?.fullWindow != l.fullWindow) {
      val h = if (l.fullWindow) ViewGroup.LayoutParams.MATCH_PARENT else ViewGroup.LayoutParams.WRAP_CONTENT
      r.layoutParams?.height = h
      window?.window?.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, h)
    }
    r.setBackgroundColor(if (l.fullWindow) Color.TRANSPARENT else l.background)
    val lp = v.layoutParams as FrameLayout.LayoutParams
    lp.gravity = if (l.fullWindow) Gravity.TOP or Gravity.START else Gravity.BOTTOM or Gravity.START
    lp.leftMargin = l.x.toInt()
    lp.topMargin = if (l.fullWindow) l.y.toInt() else 0
    v.layoutParams = lp
    v.layout = l
  }

  private fun openSettings() {
    val i = Intent(this, MainActivity::class.java)
      .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
      .putExtra(MainActivity.EXTRA_OPEN, "ime")
    startActivity(i)
  }

  /**
   * Unpacks the layers the chosen tier needs from the APK (once per install or update), deletes
   * the ones it no longer needs, opens them and asks the core for a new frame.
   */
  private fun loadDictionary() {
    val app = applicationContext
    worker.execute {
      val names = ImeCore.layers().lines().filter { it.isNotEmpty() }
      val dir = dataDir(app)
      val version = appVersion(app)
      for (name in names) {
        try {
          unpack(app, dir, name, version)
        } catch (t: Throwable) {
          Log.e(TAG, "dictionary layer $name could not be unpacked", t)
        }
      }
      // The single-file dictionary of the first version.
      File(dir, "pinyin.lex").delete()
      File(dir, "pinyin.stamp").delete()
      for (name in ALL_LAYERS) {
        if (name !in names) {
          File(dir, name).delete()
          File(dir, "$name.stamp").delete()
        }
      }
      val err = ImeCore.openDictionary(names.joinToString("\n") { File(dir, it).path })
      if (err.isNotEmpty()) Log.e(TAG, "dictionary: $err")
      main.post { if (view != null) apply(ImeCore.refresh()) }
    }
  }

  companion object {
    const val TAG = "FreeDropIme"
    private val ALL_LAYERS = listOf("base.lex", "ext.lex", "tencent.lex")

    /** Settings (`config.json`), written by FreeDrop's settings page. */
    fun configDir(c: Context) = File(c.filesDir, "ime")

    /** The keyboard's own state, learned data and dictionary layers; not backed up. */
    fun dataDir(c: Context) = File(c.noBackupFilesDir, "ime").apply { mkdirs() }

    private fun appVersion(c: Context): String {
      val info = c.packageManager.getPackageInfo(c.packageName, 0)
      @Suppress("DEPRECATION")
      val code = if (Build.VERSION.SDK_INT >= 28) info.longVersionCode else info.versionCode.toLong()
      return "${info.lastUpdateTime}:$code"
    }

    private fun unpack(c: Context, dir: File, name: String, version: String) {
      val out = File(dir, name)
      val stamp = File(dir, "$name.stamp")
      if (out.exists() && stamp.exists() && stamp.readText() == version) return
      val tmp = File(dir, "$name.tmp")
      c.assets.open("ime/$name").use { input -> tmp.outputStream().use { input.copyTo(it, 1 shl 16) } }
      if (!tmp.renameTo(out)) throw IllegalStateException("cannot replace $name")
      stamp.writeText(version)
    }
  }
}
