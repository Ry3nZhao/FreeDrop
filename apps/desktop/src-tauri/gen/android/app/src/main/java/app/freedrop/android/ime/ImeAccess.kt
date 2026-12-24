package app.freedrop.android.ime

import android.graphics.Rect
import android.os.Bundle
import androidx.core.view.accessibility.AccessibilityNodeInfoCompat
import androidx.customview.widget.ExploreByTouchHelper
import app.freedrop.android.L

/**
 * Screen reader support: every key is a virtual view whose bounds and spoken name come from the
 * core (`ImeCore.nodes`, section 4.6); the candidate bar's entries are added here. A double tap
 * on a key types it like a tap would, without touch-area guessing.
 */
class ImeAccess(
  private val view: KeyboardView,
  private val keyNodes: () -> List<Node>,
  private val clickKey: (Int) -> Unit,
) : ExploreByTouchHelper(view) {
  private var keys: List<Node> = emptyList()
  private var bar: List<Triple<android.graphics.RectF, Int, Int>> = emptyList()

  /** The keys changed (new layout or page). */
  fun keysChanged() {
    keys = keyNodes()
    invalidateRoot()
  }

  private fun barTargets() = view.barTargets().also { bar = it }

  override fun getVirtualViewAt(x: Float, y: Float): Int {
    barTargets().forEachIndexed { i, t -> if (t.first.contains(x, y)) return BAR_BASE + i }
    return keys.firstOrNull { x >= it.l && x < it.r && y >= it.t && y < it.b }?.id ?: INVALID_ID
  }

  override fun getVisibleVirtualViews(ids: MutableList<Int>) {
    barTargets().indices.forEach { ids += BAR_BASE + it }
    keys.forEach { ids += it.id }
  }

  override fun onPopulateNodeForVirtualView(id: Int, node: AccessibilityNodeInfoCompat) {
    val r = Rect()
    if (id >= BAR_BASE) {
      val t = bar.getOrNull(id - BAR_BASE)
      if (t == null) {
        node.contentDescription = ""
        node.setBoundsInParent(r)
        return
      }
      t.first.roundOut(r)
      node.contentDescription = when (t.second) {
        ImeCore.BAR_PICK -> view.bar?.items?.getOrNull(t.third) ?: ""
        ImeCore.BAR_EXPAND -> L.t("ime.more")
        else -> when (t.third) {
          Bar.TOOL_FLOAT -> L.t("ime.float")
          Bar.TOOL_DOCK -> L.t("ime.dock")
          Bar.TOOL_SETTINGS -> L.t("ime.settings")
          Bar.TOOL_CLIPBOARD -> L.t("ime.clipboard")
          Bar.TOOL_MORE -> L.t("ime.menu")
          Bar.TOOL_KEYBOARD -> L.t("ime.keyboard")
          Bar.TOOL_DELETE -> L.t("ime.delete")
          Bar.TOOL_UNDO -> L.t("ime.undo")
          Bar.TOOL_REDO -> L.t("ime.redo")
          Bar.TOOL_PASTE -> L.t("ime.paste")
          else -> L.t("ime.hide")
        }
      }
    } else {
      val k = keys.firstOrNull { it.id == id }
      if (k == null) {
        node.contentDescription = ""
        node.setBoundsInParent(r)
        return
      }
      r.set(k.l.toInt(), k.t.toInt(), k.r.toInt(), k.b.toInt())
      node.contentDescription = k.label
    }
    node.setBoundsInParent(r)
    node.addAction(AccessibilityNodeInfoCompat.AccessibilityActionCompat.ACTION_CLICK)
  }

  override fun onPerformActionForVirtualView(id: Int, action: Int, arguments: Bundle?): Boolean {
    if (action != AccessibilityNodeInfoCompat.ACTION_CLICK) return false
    if (id >= BAR_BASE) {
      val t = bar.getOrNull(id - BAR_BASE) ?: return false
      view.barClick(t.second, t.third)
    } else {
      clickKey(id)
    }
    return true
  }

  companion object {
    private const val BAR_BASE = 1_000_000
  }
}
