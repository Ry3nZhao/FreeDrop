package app.freedrop.android.ime

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.res.Configuration
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.provider.Settings
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import app.freedrop.android.L

/**
 * The keyboard's settings: how to turn it on, what it learns (and forgetting it), handing copies
 * to FreeDrop, touch areas and layout. Built in code in the FreeDrop palette; no WebView.
 */
class ImeSettingsActivity : Activity() {
  private val d by lazy { resources.displayMetrics.density }
  private lateinit var status: TextView
  private var ink = 0
  private var faint = 0
  private var acc = 0
  private var paper = 0
  private var card = 0
  private var stroke = 0

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    L.init(this)
    val night = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
    ink = if (night) 0xFFEEECE6.toInt() else 0xFF1C1B18.toInt()
    faint = if (night) 0x99EEECE6.toInt() else 0x991C1B18.toInt()
    acc = if (night) 0xFF2DD4BF.toInt() else 0xFF0F766E.toInt()
    paper = if (night) 0xFF141413.toInt() else 0xFFFBFAF7.toInt()
    card = if (night) 0xFF22211F.toInt() else 0xFFFFFFFF.toInt()
    stroke = if (night) 0x33EEECE6 else 0x261C1B18
    ImeEngine.start(this)

    val col = LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(px(20), px(24), px(20), px(32))
    }
    col.addView(text(L.t("ime.title"), 24f, ink, bold = true))
    status = text("", 14f, faint)
    col.addView(status)

    section(col, L.t("ime.enable")) {
      it.addView(button(L.t("ime.openSettings")) { startActivity(Intent(Settings.ACTION_INPUT_METHOD_SETTINGS)) })
      it.addView(button(L.t("ime.pick")) {
        (getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager).showInputMethodPicker()
      })
      it.addView(EditText(this).apply {
        hint = L.t("ime.try")
        inputType = InputType.TYPE_CLASS_TEXT
        setTextColor(ink)
        setHintTextColor(faint)
      })
    }
    section(col, L.t("ime.learning")) {
      it.addView(switch(L.t("ime.learn"), ImePrefs.learning(this)) { on ->
        ImePrefs.setLearning(this, on)
        if (ImeEngine.ready) ImeEngine.setLearning(on)
      })
      it.addView(text(L.t("ime.learnNote"), 13f, faint))
      it.addView(button(L.t("ime.clear")) { confirmClear() })
    }
    section(col, L.t("ime.clipboard")) {
      it.addView(switch(L.t("ime.relay"), ImePrefs.relayClipboard(this)) { on -> ImePrefs.setRelayClipboard(this, on) })
      it.addView(text(L.t("ime.relayNote"), 13f, faint))
    }
    section(col, L.t("ime.touch")) {
      it.addView(radios(listOf("off" to L.t("ime.touchOff"), "standard" to L.t("ime.touchStandard"), "strong" to L.t("ime.touchStrong")),
        ImePrefs.touchAreas(this)) { v -> ImePrefs.setTouchAreas(this, v) })
      it.addView(text(L.t("ime.touchNote"), 13f, faint))
      it.addView(switch(L.t("ime.personal"), ImePrefs.personalTouch(this)) { on ->
        ImePrefs.setPersonalTouch(this, on)
        if (!on) ImePrefs.clearOffsets(this)
      })
      it.addView(switch(L.t("ime.showZones"), ImePrefs.showTouchAreas(this)) { on -> ImePrefs.setShowTouchAreas(this, on) })
    }
    section(col, L.t("ime.layout")) {
      it.addView(text(L.t("ime.split"), 15f, ink))
      it.addView(radios(listOf("auto" to L.t("ime.splitAuto"), "on" to L.t("ime.splitOn"), "off" to L.t("ime.splitOff")),
        ImePrefs.split(this)) { v -> ImePrefs.setSplit(this, v) })
      it.addView(switch(L.t("ime.doubleSpace"), ImePrefs.doubleSpacePeriod(this)) { on -> ImePrefs.setDoubleSpacePeriod(this, on) })
    }
    col.addView(text(L.t("ime.privacy"), 13f, faint).apply { setPadding(0, px(16), 0, 0) })
    col.addView(text(L.t("ime.dictionary"), 12f, faint).apply { setPadding(0, px(12), 0, 0) })

    val scroll = ScrollView(this).apply {
      setBackgroundColor(paper)
      fitsSystemWindows = true
      addView(col)
    }
    setContentView(scroll)
  }

  override fun onResume() {
    super.onResume()
    val imm = getSystemService(INPUT_METHOD_SERVICE) as InputMethodManager
    val enabled = imm.enabledInputMethodList.any { it.packageName == packageName }
    val current = Settings.Secure.getString(contentResolver, Settings.Secure.DEFAULT_INPUT_METHOD) ?: ""
    status.text = when {
      current.startsWith("$packageName/") -> L.t("ime.statusDefault")
      enabled -> L.t("ime.statusEnabled")
      else -> L.t("ime.statusOff")
    }
  }

  private fun confirmClear() {
    AlertDialog.Builder(this)
      .setMessage(L.t("ime.clearConfirm"))
      .setPositiveButton(L.t("ime.clearYes")) { _, _ ->
        ImePrefs.clearOffsets(this)
        ImeEngine.worker.execute {
          if (ImeEngine.ready) ImeEngine.clearLearned() else java.io.File(ImeEngine.dir(this), "user.txt").delete()
        }
      }
      .setNegativeButton(L.t("action.cancel"), null)
      .show()
  }

  private fun px(dp: Int) = (dp * d).toInt()

  private fun text(s: String, size: Float, color: Int, bold: Boolean = false) = TextView(this).apply {
    text = s
    setTextSize(TypedValue.COMPLEX_UNIT_SP, size)
    setTextColor(color)
    if (bold) setTypeface(typeface, android.graphics.Typeface.BOLD)
    setPadding(0, px(4), 0, px(4))
  }

  private fun section(parent: LinearLayout, title: String, fill: (LinearLayout) -> Unit) {
    parent.addView(text(title, 13f, acc, bold = true).apply { setPadding(0, px(20), 0, px(6)) })
    val box = LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      setPadding(px(14), px(10), px(14), px(10))
      background = GradientDrawable().apply {
        setColor(card)
        cornerRadius = 10 * d
        setStroke(px(1).coerceAtLeast(1), stroke)
      }
    }
    fill(box)
    parent.addView(box, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
  }

  private fun button(label: String, onClick: () -> Unit) = Button(this).apply {
    text = label
    isAllCaps = false
    setTextColor(acc)
    background = GradientDrawable().apply {
      setColor(0)
      cornerRadius = 8 * d
      setStroke(px(1).coerceAtLeast(1), acc)
    }
    gravity = Gravity.CENTER
    setOnClickListener { onClick() }
    layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, px(44)).apply { setMargins(0, px(6), 0, px(6)) }
  }

  @Suppress("DEPRECATION")
  private fun switch(label: String, value: Boolean, onChange: (Boolean) -> Unit) = Switch(this).apply {
    text = label
    setTextColor(ink)
    setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
    isChecked = value
    setPadding(0, px(8), 0, px(8))
    setOnCheckedChangeListener { _, on -> onChange(on) }
  }

  private fun radios(options: List<Pair<String, String>>, value: String, onChange: (String) -> Unit): View {
    val group = RadioGroup(this).apply { orientation = RadioGroup.HORIZONTAL }
    for ((key, label) in options) {
      val b = RadioButton(this).apply {
        text = label
        setTextColor(ink)
        id = View.generateViewId()
        tag = key
      }
      group.addView(b)
      if (key == value) group.check(b.id)
    }
    group.setOnCheckedChangeListener { g, id -> (g.findViewById<View>(id)?.tag as? String)?.let(onChange) }
    return group
  }
}
