package app.freedrop.android.ime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class KeyboardGeometryTest {
  private val density = 3f

  private fun phone(landscape: Boolean = false) =
    if (landscape) PlanInput(2400, 1080, density) else PlanInput(1080, 2400, density)

  private fun letters(plan: Plan) = plan.keys.filter { it.kind == KeyKind.LETTER }

  @Test
  fun phoneIsStandardAndFullWidth() {
    val plan = LayoutPlanner.plan(phone())
    assertEquals(Form.STANDARD, plan.form)
    assertEquals(1080, plan.width)
    assertEquals(26, letters(plan).size)
    // Keys stay inside the keyboard and do not overlap.
    for (k in plan.keys) {
      assertTrue(k.box.left >= 0 && k.box.right <= plan.width && k.box.top >= plan.barHeight && k.box.bottom <= plan.height)
    }
    for (a in plan.keys) for (b in plan.keys) if (a !== b) {
      val overlap = a.box.left < b.box.right && b.box.left < a.box.right && a.box.top < b.box.bottom && b.box.top < a.box.bottom
      assertTrue("${a.text} overlaps ${b.text}", !overlap)
    }
    // The middle row is indented: "a" starts right of "q".
    val q = plan.keys.first { it.text == "q" }
    val a = plan.keys.first { it.text == "a" }
    assertTrue(a.box.left > q.box.left + q.box.width / 3)
  }

  @Test
  fun landscapeKeysAreShorter() {
    val portrait = LayoutPlanner.plan(phone())
    val landscape = LayoutPlanner.plan(phone(landscape = true))
    assertTrue(landscape.keyHeight < portrait.keyHeight)
  }

  @Test
  fun unfoldedSquareScreenSplits() {
    // ~ 2200 x 2480 px at 3x: 733 x 826 dp, near square.
    val plan = LayoutPlanner.plan(PlanInput(2200, 2480, density))
    assertEquals(Form.SPLIT, plan.form)
    val t = plan.keys.first { it.text == "t" }
    val y = plan.keys.first { it.text == "y" }
    // A gap in the middle, and letter keys at a thumb size rather than a tenth of the width.
    assertTrue(y.box.left - t.box.right > 200)
    assertTrue(t.box.width < 60 * density)
    assertEquals(26, letters(plan).size)
  }

  @Test
  fun splitGapFollowsAVerticalHinge() {
    val hinge = Hinge(1180f, 0f, 1200f, 2480f, vertical = true, halfOpened = false, separating = true)
    val plan = LayoutPlanner.plan(PlanInput(2200, 2480, density, hinge = hinge))
    assertEquals(Form.SPLIT, plan.form)
    for (k in plan.keys) {
      assertTrue("${k.text} crosses the hinge", k.box.right <= hinge.left || k.box.left >= hinge.right)
    }
    assertEquals(2, plan.barSpans.size)
  }

  @Test
  fun wideTabletIsCentered() {
    val plan = LayoutPlanner.plan(PlanInput(2560, 1600, 2f))
    assertEquals(Form.CENTERED, plan.form)
    assertTrue(plan.width <= 640 * 2 + 1)
    assertEquals((2560 - plan.width) / 2, plan.offsetX)
  }

  @Test
  fun tabletopKeepsTheKeyboardBelowTheFold() {
    val hinge = Hinge(0f, 1300f, 2200f, 1320f, vertical = false, halfOpened = true, separating = false)
    val plan = LayoutPlanner.plan(PlanInput(2200, 2480, density, hinge = hinge, split = "off"))
    assertTrue(plan.height <= 2480 - 1320)
  }

  @Test
  fun floatingIsPhoneSized() {
    val plan = LayoutPlanner.plan(PlanInput(2200, 2480, density, floating = true))
    assertEquals(Form.FLOATING, plan.form)
    assertTrue(plan.width <= 360 * density + 1)
  }

  @Test
  fun symbolPagesHaveTheirKeys() {
    val p = LayoutPlanner.plan(phone().copy(page = Page.SYMBOLS))
    assertNotNull(p.keys.firstOrNull { it.text == "1" })
    assertNotNull(p.keys.firstOrNull { it.kind == KeyKind.PAGE && it.text == Page.LETTERS.name })
  }

  // ------------------------------------------------------------------ touch model

  @Test
  fun coreAlwaysWins() {
    val plan = LayoutPlanner.plan(phone())
    val m = TouchModel()
    val o = plan.keys.first { it.text == "o" }
    val p = plan.keys.first { it.text == "p" }
    // p is very likely, o very unlikely: a touch in o's core is still o.
    val probs = FloatArray(26) { 0.0001f }.also { it['p' - 'a'] = 0.99f }
    val r = m.resolve(o.box.cx + o.box.width * 0.25f, o.box.cy, plan.keys, probs, 18f, 30f)!!
    assertEquals("o", r.key.text)
    assertTrue(r.core)
    // p is still the runner-up for correction.
    assertEquals('p', r.alts[1].first)
    assertTrue(r.key !== p)
  }

  @Test
  fun predictionMovesTheBorder() {
    val plan = LayoutPlanner.plan(phone())
    val m = TouchModel()
    val o = plan.keys.first { it.text == "o" }
    val p = plan.keys.first { it.text == "p" }
    // Just inside o's right edge, in the band.
    val x = o.box.right - o.box.width * 0.1f
    val y = o.box.cy
    val likelyP = FloatArray(26) { 0.001f }.also { it['p' - 'a'] = 0.9f }
    val likelyO = FloatArray(26) { 0.001f }.also { it['o' - 'a'] = 0.9f }
    assertEquals("p", m.resolve(x, y, plan.keys, likelyP, 18f, 30f)!!.key.text)
    assertEquals("o", m.resolve(x, y, plan.keys, likelyO, 18f, 30f)!!.key.text)
    // Without prediction, geometry decides.
    assertEquals("o", m.resolve(x, y, plan.keys, null, 18f, 30f)!!.key.text)
    // Beyond the band (40 % into p) the prediction cannot pull it back to o.
    val deep = p.box.left + p.box.width * 0.3f
    assertEquals("p", m.resolve(deep, y, plan.keys, likelyO, 18f, 30f)!!.key.text)
  }

  @Test
  fun lambdaZeroIsGeometryOnly() {
    val plan = LayoutPlanner.plan(phone())
    val m = TouchModel().apply { lambda = 0f }
    val o = plan.keys.first { it.text == "o" }
    val likelyP = FloatArray(26) { 0.001f }.also { it['p' - 'a'] = 0.9f }
    assertEquals("o", m.resolve(o.box.right - o.box.width * 0.1f, o.box.cy, plan.keys, likelyP, 18f, 30f)!!.key.text)
  }

  @Test
  fun personalOffsetsLearnAndRoundTrip() {
    val plan = LayoutPlanner.plan(phone())
    val m = TouchModel()
    val k = plan.keys.first { it.text == "k" }
    repeat(200) { m.learn(k, k.box.cx + k.box.width * 0.2f, k.box.cy) }
    val o = m.offsets["k"]!!
    assertTrue(o[0] > 0.15f && o[0] <= TouchModel.MAX_OFFSET)
    val m2 = TouchModel()
    m2.decodeOffsets(m.encodeOffsets())
    assertEquals(o[0], m2.offsets["k"]!![0], 1e-4f)
  }
}
