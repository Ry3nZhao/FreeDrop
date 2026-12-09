package app.freedrop.android

import android.content.ClipData
import android.content.Context
import android.os.PersistableBundle
import android.util.Log
import java.io.File
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * Proves that a clip was written by FreeDrop's main process, so that FreeDrop's keyboard (its own
 * `:ime` process) can tell a text synced from another device from one any app put on the
 * clipboard with the label "FreeDrop" (docs/SECURITY-TRANSPORT.md, section 8).
 *
 * The main process keeps a random 32-byte key in the app's private files, which both processes
 * of the app can read and no other app can, and puts `HMAC-SHA256(key, context || text)` into the
 * clip's extras. An app that reads the clipboard sees the MAC of that one text, which does not
 * help it make one for any other text. Copying the very same clip back later only repeats a text
 * that was synced before.
 */
object ClipMac {
  /** Extras key of the MAC, Base64 without padding or line breaks. */
  const val EXTRA = "app.freedrop.clip.mac"
  private const val FILE = "clip-origin.key"
  private const val KEY_LEN = 32
  private val CONTEXT = "freedrop/clip-origin/v1\u0000".toByteArray()

  @Volatile private var cached: ByteArray? = null

  /**
   * The key; only the main process creates it ([create]), the keyboard only reads it. Null if
   * there is none yet (nothing was ever synced) or it cannot be read.
   */
  @Synchronized
  private fun key(context: Context, create: Boolean): ByteArray? {
    cached?.let { return it }
    val file = File(context.filesDir, FILE)
    val stored = try {
      file.takeIf { it.isFile }?.readBytes()?.takeIf { it.size == KEY_LEN }
    } catch (e: Exception) {
      Log.w(Native.TAG, "cannot read the clipboard origin key", e)
      null
    }
    if (stored != null || !create) return stored?.also { cached = it }
    return try {
      val fresh = ByteArray(KEY_LEN).also { SecureRandom().nextBytes(it) }
      // Written whole, then renamed, so that the keyboard never reads half a key.
      val part = File(context.filesDir, "$FILE.part")
      part.writeBytes(fresh)
      if (!part.renameTo(file)) throw java.io.IOException("rename failed")
      cached = fresh
      fresh
    } catch (e: Exception) {
      Log.w(Native.TAG, "cannot store the clipboard origin key", e)
      null
    }
  }

  private fun mac(key: ByteArray, text: String): ByteArray =
    Mac.getInstance("HmacSHA256").run {
      init(SecretKeySpec(key, "HmacSHA256"))
      update(CONTEXT)
      doFinal(text.toByteArray(Charsets.UTF_8))
    }

  /** The extras value for [text]. */
  internal fun tag(key: ByteArray, text: String): String =
    Base64.getEncoder().withoutPadding().encodeToString(mac(key, text))

  /** Whether [tag] is the extras value for [text] under [key]; compared in constant time. */
  internal fun matches(key: ByteArray, text: String, tag: String?): Boolean {
    if (tag.isNullOrEmpty()) return false
    val given = try {
      Base64.getDecoder().decode(tag)
    } catch (_: IllegalArgumentException) {
      return false
    }
    return MessageDigest.isEqual(given, mac(key, text))
  }

  /** Main process: marks a text clip as written by FreeDrop. Without a key the clip stays unmarked. */
  fun mark(context: Context, clip: ClipData, text: String) {
    val key = key(context, create = true) ?: return
    val extras = clip.description.extras ?: PersistableBundle()
    extras.putString(EXTRA, tag(key, text))
    clip.description.extras = extras
  }

  /** Keyboard: whether [text] with the MAC from the clip's extras was written by FreeDrop. */
  fun verify(context: Context, text: String, tag: String?): Boolean {
    if (tag.isNullOrEmpty()) return false
    val key = key(context, create = false) ?: return false
    return matches(key, text, tag)
  }
}
