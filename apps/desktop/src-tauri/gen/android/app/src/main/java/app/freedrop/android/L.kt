package app.freedrop.android

import android.content.Context
import java.util.Locale

/**
 * Texts of notifications and other native surfaces, in the two languages of the web UI.
 * The language follows the UI's setting (the UI tells the shell through `set_ui_locale`);
 * until the UI ran once it follows the system language.
 */
object L {
  private const val PREFS = "freedrop"
  private const val KEY = "locale"

  @Volatile private var zh = Locale.getDefault().language == "zh"

  fun init(context: Context) {
    val stored = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(KEY, null)
    if (stored != null) zh = stored.startsWith("zh")
  }

  fun setLocale(context: Context, tag: String) {
    zh = tag.startsWith("zh")
    context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putString(KEY, tag).apply()
  }

  private val texts: Map<String, Pair<String, String>> = mapOf(
    "channel.status" to ("后台运行" to "Running in background"),
    "channel.requests" to ("传输请求" to "Transfer requests"),
    "channel.transfers" to ("传输进度" to "Transfer progress"),
    "channel.received" to ("已收到的内容" to "Received items"),
    "status.mine" to ("仅我的设备可见" to "Visible to my devices"),
    "status.everyone" to ("所有人可见，至 %s" to "Visible to everyone until %s"),
    "status.off" to ("接收已关闭" to "Receiving is off"),
    "status.online" to ("%s 台我的设备在线" to "%s of my devices online"),
    "status.noDevices" to ("轻点打开 FreeDrop" to "Tap to open FreeDrop"),
    "status.busy" to ("正在传输…" to "Transferring…"),
    "action.everyone" to ("所有人 10 分钟" to "Everyone, 10 min"),
    "action.mine" to ("仅我的设备" to "My devices only"),
    "action.syncClipboard" to ("同步剪贴板" to "Sync clipboard"),
    "action.stop" to ("停止" to "Stop"),
    "action.accept" to ("接受" to "Accept"),
    "action.decline" to ("拒绝" to "Decline"),
    "action.cancel" to ("取消" to "Cancel"),
    "request.title" to ("%s 想给你发送" to "%s wants to send you"),
    "items" to ("%s 个项目" to "%s items"),
    "text" to ("一段文本" to "a text"),
    "receiving.title" to ("正在接收来自 %s 的内容" to "Receiving from %s"),
    "sending.title" to ("正在发送给 %s" to "Sending to %s"),
    "received.title" to ("已收到来自 %s 的内容" to "Received from %s"),
    "received.text" to ("已收到来自 %s 的文本" to "Text received from %s"),
    "received.partial" to ("部分文件未能保存到公共目录" to "Some files could not be saved to shared storage"),
    "failed.receive" to ("接收来自 %s 的内容失败" to "Receiving from %s failed"),
    "failed.send" to ("发送给 %s 失败" to "Sending to %s failed"),
    "clip.synced" to ("剪贴板已同步到我的设备" to "Clipboard shared with my devices"),
    "clip.sensitive" to ("内容被标记为敏感，未同步" to "Marked as sensitive, not shared"),
    "clip.empty" to ("剪贴板里没有可同步的内容" to "Nothing on the clipboard to share"),
    "clip.unreadable" to ("无法读取剪贴板" to "Could not read the clipboard"),
  )

  fun t(key: String, vararg args: Any?): String {
    val pair = texts[key] ?: return key
    val pattern = if (zh) pair.first else pair.second
    return if (args.isEmpty()) pattern else String.format(pattern, *args)
  }
}
