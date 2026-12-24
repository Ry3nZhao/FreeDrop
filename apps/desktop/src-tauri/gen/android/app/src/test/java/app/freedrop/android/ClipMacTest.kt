package app.freedrop.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The MAC that tells FreeDrop's own clips from clips that only copy its label. */
class ClipMacTest {
  private val key = ByteArray(32) { it.toByte() }
  private val other = ByteArray(32) { (it + 1).toByte() }

  @Test
  fun ownClipsVerify() {
    val tag = ClipMac.tag(key, "from the laptop")
    assertTrue(ClipMac.matches(key, "from the laptop", tag))
    // 32 bytes, Base64 without padding.
    assertEquals(43, tag.length)
  }

  @Test
  fun aLabelWithoutTheMacIsNotEnough() {
    assertFalse(ClipMac.matches(key, "spoofed", null))
    assertFalse(ClipMac.matches(key, "spoofed", ""))
  }

  @Test
  fun aMacSeenOnTheClipboardDoesNotFitAnotherText() {
    val seen = ClipMac.tag(key, "from the laptop")
    assertFalse(ClipMac.matches(key, "from the laptop, edited", seen))
    assertFalse(ClipMac.matches(key, "", seen))
  }

  @Test
  fun anotherKeyDoesNotVerify() {
    assertFalse(ClipMac.matches(key, "text", ClipMac.tag(other, "text")))
  }

  @Test
  fun tamperedOrMalformedTagsAreRejected() {
    val tag = ClipMac.tag(key, "text")
    val flipped = (if (tag[0] == 'A') 'B' else 'A') + tag.substring(1)
    assertFalse(ClipMac.matches(key, "text", flipped))
    assertFalse(ClipMac.matches(key, "text", tag.dropLast(4)))
    assertFalse(ClipMac.matches(key, "text", "not base64 at all!"))
  }

  @Test
  fun textIsTakenAsUtf8() {
    val tag = ClipMac.tag(key, "剪贴板 📋")
    assertTrue(ClipMac.matches(key, "剪贴板 📋", tag))
    assertFalse(ClipMac.matches(key, "剪贴板 📄", tag))
  }
}
