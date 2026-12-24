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

  /** `zh` or `en`. */
  val lang get() = if (zh) "zh" else "en"

  fun setLocale(context: Context, tag: String) {
    zh = tag.startsWith("zh")
    context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putString(KEY, tag).apply()
  }

  private val texts: Map<String, Pair<String, String>> = mapOf(
    "channel.status" to ("后台运行" to "Running in background"),
    "channel.requests" to ("传输请求" to "Transfer requests"),
    "channel.transfers" to ("传输进度" to "Transfer progress"),
    "channel.received" to ("已收到的内容" to "Received items"),
    "channel.updates" to ("更新" to "Updates"),
    "update.available" to ("FreeDrop %s 可用" to "FreeDrop %s is available"),
    "update.availableText" to ("轻点打开 FreeDrop 查看并更新" to "Tap to open FreeDrop and update"),
    "update.ready" to ("FreeDrop %s 已下载" to "FreeDrop %s is downloaded"),
    "update.readyText" to ("轻点打开 FreeDrop 安装" to "Tap to open FreeDrop and install it"),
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
    "ime.go" to ("前往" to "Go"),
    "ime.search" to ("搜索" to "Search"),
    "ime.send" to ("发送" to "Send"),
    "ime.next" to ("下一项" to "Next"),
    "ime.done" to ("完成" to "Done"),
    "ime.more" to ("更多候选" to "More candidates"),
    "ime.float" to ("悬浮键盘" to "Floating keyboard"),
    "ime.dock" to ("停靠键盘" to "Dock keyboard"),
    "ime.settings" to ("输入法设置" to "Keyboard settings"),
    "ime.hide" to ("收起键盘" to "Hide keyboard"),
    "ime.menu" to ("更多" to "More"),
    "ime.keyboard" to ("返回键盘" to "Back to keyboard"),
    "ime.delete" to ("删除" to "Delete"),
    "ime.voiceUnavailable" to ("这台设备没有语音识别服务" to "No speech recognition on this device"),
    "ime.title" to ("FreeDrop 输入法" to "FreeDrop Keyboard"),
    "ime.statusDefault" to ("正在使用：FreeDrop 输入法是默认输入法" to "In use: FreeDrop Keyboard is the default keyboard"),
    "ime.statusEnabled" to ("已启用，但还不是默认输入法" to "Enabled, but not the default keyboard"),
    "ime.statusOff" to ("尚未启用" to "Not enabled"),
    "ime.enable" to ("启用" to "Turn on"),
    "ime.openSettings" to ("在系统设置里启用" to "Enable in system settings"),
    "ime.pick" to ("切换输入法" to "Switch keyboard"),
    "ime.try" to ("在这里试试" to "Try it here"),
    "ime.learning" to ("学习" to "Learning"),
    "ime.learn" to ("学习常用词" to "Learn frequent words"),
    "ime.learnNote" to ("只在这台手机上记录你选过的词和词序的次数；不记录句子、时间或应用。密码框和无痕输入不学习。" to "Only counts of the words you picked and which word followed which, on this phone. No sentences, times or apps. Never in password fields or incognito input."),
    "ime.clear" to ("清除学习数据" to "Clear learned data"),
    "ime.clearConfirm" to ("清除这台手机上学到的词和按键习惯？" to "Clear the words and touch habits learned on this phone?"),
    "ime.clearYes" to ("清除" to "Clear"),
    "ime.clipboard" to ("剪贴板" to "Clipboard"),
    "ime.undo" to ("撤销" to "Undo"),
    "ime.redo" to ("重做" to "Redo"),
    "ime.paste" to ("粘贴" to "Paste"),
    "ime.relay" to ("把复制的内容交给 FreeDrop 同步" to "Hand copies to FreeDrop"),
    "ime.relayNote" to ("作为默认输入法时，FreeDrop 在后台也能看到你复制的内容，并按“共享剪贴板”的设置发给你的设备。关闭后只在 FreeDrop 打开时同步。" to "As the default keyboard, FreeDrop can see what you copy even in the background and shares it with your devices as set in Shared clipboard. Off: only while FreeDrop is open."),
    "ime.touch" to ("按键感应" to "Touch areas"),
    "ime.touchOff" to ("固定" to "Fixed"),
    "ime.touchStandard" to ("标准" to "Standard"),
    "ime.touchStrong" to ("灵敏" to "Strong"),
    "ime.touchNote" to ("按你接下来最可能打的字母，悄悄放大它的触控范围（按键外观不变）。" to "Quietly enlarges the touch area of the letter you are most likely to type next. Keys look the same."),
    "ime.personal" to ("适应我的按键习惯" to "Adapt to how I touch"),
    "ime.showZones" to ("显示实际触控范围（调试）" to "Show actual touch areas (debug)"),
    "ime.layout" to ("布局" to "Layout"),
    "ime.split" to ("大屏上分离键盘" to "Split keyboard on large screens"),
    "ime.splitAuto" to ("自动" to "Auto"),
    "ime.splitOn" to ("总是" to "Always"),
    "ime.splitOff" to ("从不" to "Never"),
    "ime.doubleSpace" to ("连按两次空格输入句号" to "Double space types a period"),
    "ime.privacy" to ("输入法不联网，不记录你输入的内容。" to "The keyboard does not use the network and does not record what you type."),
    "ime.dictionary" to ("词库：雾凇拼音（rime-ice），GPL-3.0。" to "Dictionary: rime-ice, GPL-3.0."),
  )

  fun t(key: String, vararg args: Any?): String {
    val pair = texts[key] ?: return key
    val pattern = if (zh) pair.first else pair.second
    return if (args.isEmpty()) pattern else String.format(pattern, *args)
  }
}
