package app.freedrop.android.ime

import android.content.Context
import android.os.Build
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Executors

/**
 * The Rust engine (crates/freedrop-ime, JNI in src-tauri/src/android_ime.rs).
 *
 * The dictionary ships compressed in the APK (`assets/ime/pinyin.lex`); the first time after an
 * install or update it is unpacked into no-backup storage and then memory-mapped. Nothing typed is
 * logged.
 */
object ImeEngine {
  private const val TAG = "FreeDropIme"

  init {
    System.loadLibrary("freedrop_desktop_lib")
  }

  @JvmStatic private external fun open(dict: String, user: String): String
  @JvmStatic external fun decode(letters: String, alts: String): String
  @JvmStatic external fun nextLetters(letters: String): FloatArray
  @JvmStatic external fun predict(prev: String): String
  @JvmStatic external fun learn(text: String, reading: String)
  @JvmStatic external fun learnPair(a: String, b: String)
  @JvmStatic external fun setLearning(on: Boolean)
  @JvmStatic external fun clearLearned(): String
  @JvmStatic external fun save()

  /** Background work (unpacking, saving): never on the typing path. */
  val worker = Executors.newSingleThreadExecutor()

  @Volatile var ready = false
    private set
  @Volatile var error: String? = null
    private set

  data class Candidate(val text: String, val consumed: Int, val reading: String, val corrected: Boolean)
  data class Decoded(val preedit: String, val candidates: List<Candidate>, val next: FloatArray?)

  fun dir(context: Context) = File(context.noBackupFilesDir, "ime")

  /** Unpacks and opens the dictionary (once per process); [done] runs on the worker. */
  fun start(context: Context, done: () -> Unit = {}) {
    val app = context.applicationContext
    worker.execute {
      if (!ready) {
        try {
          val dir = dir(app).apply { mkdirs() }
          val lex = File(dir, "pinyin.lex")
          val stamp = File(dir, "pinyin.stamp")
          val info = app.packageManager.getPackageInfo(app.packageName, 0)
          @Suppress("DEPRECATION")
          val version = "${info.lastUpdateTime}:${if (Build.VERSION.SDK_INT >= 28) info.longVersionCode else info.versionCode.toLong()}"
          if (!lex.exists() || !stamp.exists() || stamp.readText() != version) {
            val tmp = File(dir, "pinyin.lex.tmp")
            app.assets.open("ime/pinyin.lex").use { input -> tmp.outputStream().use { input.copyTo(it, 1 shl 16) } }
            if (!tmp.renameTo(lex)) throw IllegalStateException("cannot replace the dictionary")
            stamp.writeText(version)
          }
          val result = open(lex.path, File(dir, "user.txt").path)
          if (result.isEmpty()) {
            setLearning(ImePrefs.learning(app))
            ready = true
            error = null
          } else {
            error = result
            Log.e(TAG, "dictionary: $result")
          }
        } catch (t: Throwable) {
          error = t.message ?: t.toString()
          Log.e(TAG, "dictionary could not be opened", t)
        }
      }
      done()
    }
  }

  fun decodeKeys(letters: String, alts: String): Decoded? {
    if (!ready) return null
    val json = decode(letters, alts)
    if (json.isEmpty()) return null
    val o = JSONObject(json)
    val list = o.getJSONArray("cands")
    val cands = ArrayList<Candidate>(list.length())
    for (i in 0 until list.length()) {
      val c = list.getJSONObject(i)
      cands += Candidate(c.getString("t"), c.getInt("n"), c.optString("r"), c.optBoolean("c"))
    }
    val n = o.optJSONArray("next")
    val next = n?.let { a -> FloatArray(26) { a.optDouble(it, 0.0).toFloat() } }
    return Decoded(o.optString("preedit"), cands, next)
  }

  fun letters(letters: String): FloatArray? = if (ready) nextLetters(letters) else null

  fun predictions(prev: String): List<String> {
    if (!ready || prev.isEmpty()) return emptyList()
    val a = JSONArray(predict(prev))
    return (0 until a.length()).map { a.getString(it) }
  }

  fun saveLater() {
    if (ready) worker.execute { save() }
  }
}
