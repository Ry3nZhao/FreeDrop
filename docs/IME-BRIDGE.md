# FreeDrop 输入法：Rust 核心与 Kotlin 外壳之间的 JNI 契约

> 配合 `docs/IME-DESIGN.md` 阅读。架构是 R1：键盘的逻辑全部在 Rust，Kotlin 只做 Android 必须由 Java 完成的事。
> 本文是双方唯一的接口说明：Kotlin 外壳照着它写，Rust 一侧的实现见 `crates/freedrop-keyboard`（逻辑）和
> `crates/freedrop-ime-android`（JNI 入口）。改动接口时两边和本文一起改，并把 `VERSION` 加一。

## 1. 分工

| Rust（`libfreedrop_ime.so`） | Kotlin 外壳（`app.freedrop.android.ime`） |
|---|---|
| 拼音引擎、词库档位、学习数据 | `FreeDropIme`：`InputMethodService`，转发回调、执行编辑动作、计时器 |
| `LayoutPlanner`：所有形态（标准、分离、居中、悬浮、桌面姿态），悬浮时的可触摸区域 | `KeyboardView`：按绘制清单作画；转发触摸；画候选栏和展开面板、处理它们的滚动和点按 |
| 触控模型和热区：高斯触点、上下文概率、中心区保护、个人化偏移、前 3 个假设 | `ImeAccess`：`ExploreByTouchHelper`，节点数据向 Rust 要 |
| 组字和按键手势：长按、连删、空格拖光标、Shift、双击空格、退格撤销上屏 | 折叠状态（`androidx.window`）、窗口尺寸和 insets 的收集 |
| 候选、联想数据；候选栏处于哪种状态 | 解压 APK 里的词库层文件 |
| 配置（`config.json`）和输入法自己的状态（`state.json`） | 剪贴板中转仍由主进程的 `ClipboardBridge` 负责，它经 `Native.toCore("ime_relay")` 由主进程的 Rust 读配置 |

## 2. 进程、库与文件

- 输入法服务声明为 `android:process=":ime"`。`FreeDropApp.onCreate` 发现自己在 `:ime` 进程里时，不启动 FreeDrop 核心、不注册剪贴板监听，
  只初始化语言。
- `:ime` 进程只加载 `libfreedrop_ime.so`（引擎 + 键盘核心 + jni 0.22，不含 tokio、QUIC）；主进程不加载它。
- 文件位置：

| 文件 | 位置 | 谁写 |
|---|---|---|
| `config.json` 设置 | `filesDir/ime/` | 主进程（设置页），输入法只读 |
| `state.json` 中英状态、悬浮开关与位置、已执行的清除代号 | `noBackupFilesDir/ime/` | 输入法 |
| `touch.txt` 个人化触点偏移（每种形态每个键两个数） | `noBackupFilesDir/ime/` | 输入法 |
| `user.txt` 学习的词频和词对 | `noBackupFilesDir/ime/` | 输入法 |
| `base.lex`、`ext.lex`、`tencent.lex` 词库层 | `noBackupFilesDir/ime/`（从 APK 的 `assets/ime/` 解压） | Kotlin 外壳 |

- 设置页：FreeDrop 的“设置 → 输入法”（Vue），经 Tauri 命令 `ime_get_config` / `ime_set_config` / `ime_clear_learned`
  由主进程的 Rust（`src-tauri/src/android_ime.rs`，用 `freedrop_keyboard::config`）读写 `config.json`。
  键盘上的“设置”动作和系统输入法设置里的入口（`method.xml` 指向 `MainActivity` 的别名 `.ImeSettings`）都打开这一页。
- 设置的生效：输入法在每次 `startInput` 和 `refresh` 时检查 `config.json` 的修改时间，变了就重新读。
  “清除学习数据”由主进程把 `clear_generation` 加一并删除 `user.txt`、`touch.txt`；输入法读到新代号后清空内存里的数据，
  避免稍后保存时又写回去。

## 3. 入口函数

全部是 `object ImeCore` 上的 `@JvmStatic external fun`。除特别注明外都在主线程调用，并且必须在几毫秒内返回。

返回 `ByteBuffer` 的函数返回的是一份**帧**（第 4 节）：一个指向 Rust 内存的直接缓冲区，只在下一次调用 `ImeCore` 之前有效，
Kotlin 要立刻读完，不能保存。

| 函数 | 说明 |
|---|---|
| `version(): Int` | 契约版本，当前是 `3`（第 7 节列出各版的差别）。外壳发现不一致就不显示键盘，并写一条日志 |
| `init(configDir: String, dataDir: String, lang: String): String` | 读配置、状态和触点偏移。`lang` 是 `zh` 或 `en`，决定标签语言。返回空串表示成功，否则是错误说明 |
| `layers(): String` | 当前档位需要的词库层文件名，用换行分隔（如 `base.lex\next.lex`）。在工作线程上调用 |
| `openDictionary(paths: String): String` | 打开这些层（换行分隔的绝对路径，次序同 `layers()`）并读入学习数据。在**工作线程**上调用。成功返回空串 |
| `refresh(): ByteBuffer` | 重新读配置（若有变化），输出完整的一帧。词库打开后、设置页返回后调用 |
| `window(w: Int, h: Int, density: Float, fontScale: Float, insetLeft: Int, insetRight: Int, insetBottom: Int, hingeLeft: Int, hingeTop: Int, hingeRight: Int, hingeBottom: Int, hingeFlags: Int, night: Boolean, cornerRadius: Int): ByteBuffer` | 窗口和折叠信息。坐标都是输入法窗口的像素。`hingeFlags`：位 0 有铰链，位 1 竖直，位 2 半开，位 3 分隔或遮挡。`cornerRadius`：屏幕左下、右下圆角半径（`WindowInsets.getRoundedCorner`，Android 12+）中较大的一个，像素；不知道时为 0。“自动”边距据此放宽 |
| `startInput(inputType: Int, imeOptions: Int, restarting: Boolean): ByteBuffer` | 即 `onStartInputView`。Rust 自己判断密码框、数字框、不学习标志和回车动作 |
| `finishInput(): ByteBuffer` | 即 `onFinishInputView`。未完成的拼音丢弃 |
| `selection(oldStart: Int, oldEnd: Int, newStart: Int, newEnd: Int, candStart: Int, candEnd: Int): ByteBuffer` | 即 `onUpdateSelection` |
| `touch(action: Int, pointer: Int, x: Float, y: Float, rawX: Float, rawY: Float, time: Long): ByteBuffer` | 键区的一个触摸事件。`action`：0 按下、1 移动、2 抬起、3 取消。`x/y` 是键盘视图内的坐标，`rawX/rawY` 是屏幕坐标（拖动悬浮键盘用），`time` 是 `SystemClock.uptimeMillis` |
| `tick(time: Long): ByteBuffer` | 计时器到点（见帧头的唤醒时间） |
| `bar(kind: Int, index: Int): ByteBuffer` | 候选栏上的点按：0 第 `index` 个候选，1 展开或收起，2 工具 `index`（第 4.4 节） |
| `answer(query: Int, text: String?, flag: Boolean): ByteBuffer` | 回答帧里的查询动作（第 4.2 节） |
| `nodes(): ByteBuffer` | 无障碍节点（第 4.6 节） |
| `nodeClick(id: Int): ByteBuffer` | 无障碍“点击”某个键或剪贴板面板里的一项 |
| `clipSynced(text: String, time: Long): ByteBuffer` | FreeDrop 把另一台设备的文字写进了剪贴板（标签 `FreeDrop`，且不带敏感标记）。Rust 只把它放在内存里，供剪贴板面板列出（`IME-DESIGN.md` 8.1） |
| `save()` | 把学习数据、状态、触点偏移写盘。在**工作线程**上调用；Rust 内部加锁 |

线程：键盘状态在一把互斥锁里。`openDictionary` 和 `save` 可能在工作线程上和主线程的调用交错，Rust 保证互斥；
它们不返回帧，所以不影响“帧只在下次调用前有效”的约定（Kotlin 只在主线程读帧）。

崩溃：每个入口都用 `catch_unwind` 包住。发生 panic 时 Rust 写一条日志（不含任何输入内容），丢弃键盘状态，
改用“不查词库、字母直接上屏”的英文键盘继续工作，并在帧头标出 `DEGRADED`。`openDictionary` 等返回字符串的入口在 panic 时返回错误说明。

## 4. 帧

小端序。字符串是 `u16` 字节数加 UTF-8。颜色是 `u32` ARGB。坐标、长度是 `f32` 像素，原点在键盘视图左上角。

```
u32  magic 0x424B4446 ("FDKB")
u16  VERSION (6)
u16  flags      位 0 REDRAW（重画），位 1 LAYOUT（窗口布局变了），位 2 BAR（候选栏内容变了），
                位 3 NODES（无障碍节点变了），位 4 DEGRADED
i64  wakeAt     下次要调用 tick 的时刻（uptimeMillis），-1 表示不需要
u16  动作个数，然后是各个动作（4.1）
     若 LAYOUT：布局段（4.3）
     若 BAR：候选栏段（4.4）
     若 REDRAW：调色板（4.5）和绘制清单（4.5）
```

### 4.1 动作

Kotlin 按顺序执行。每个动作是 `u8` 操作码加参数。

| 码 | 动作 | 参数 | Kotlin 怎么做 |
|---|---|---|---|
| 1 | 上屏 | 字符串 | `commitText(s, 1)` |
| 2 | 组合文本 | 字符串 | `setComposingText(s, 1)`（空串即清除组合文本） |
| 3 | 结束组合 | — | `finishComposingText()` |
| 4 | 删除前文 | `u16 n` | `deleteSurroundingText(n, 0)` |
| 5 | 按键 | `u16 keyCode` | `sendDownUpKeyEvents(keyCode)` |
| 6 | 编辑器动作 | `u16 action` | `performEditorAction(action)` |
| 7 | 退格 | — | 有选中文字就 `commitText("", 1)`，否则发送 `KEYCODE_DEL` |
| 8 | 震动 | `u8 kind`：0 按键、1 长按 | `performHapticFeedback(KEYBOARD_TAP / LONG_PRESS)` |
| 9 | 输入法选择器 | — | `InputMethodManager.showInputMethodPicker()` |
| 10 | 打开设置 | — | 启动 FreeDrop 主界面并打开“输入法”设置页 |
| 11 | 收起键盘 | — | `requestHideSelf(0)` |
| 12 | 打开词库 | — | 在工作线程上：`layers()` → 解压缺少的层、删掉不再需要的层 → `openDictionary` → 回到主线程调用 `refresh()` |
| 13 | 保存 | — | 在工作线程上调用 `save()` |
| 20 | 查询前文 | `u8 id`、`u16 n` | 立刻调用 `answer(id, getTextBeforeCursor(n, 0), false)` |
| 21 | 查询大写 | `u8 id` | 立刻调用 `answer(id, null, getCursorCapsMode(inputType) != 0)` |
| 22 | 查询剪贴板 | `u8 id` | 立刻调用 `answer(id, 第一项的 coerceToText, 描述里的 IS_SENSITIVE)`；读不到时 `text` 为 null。只在用户打开剪贴板面板时发出 |
| 23、24 | 语音输入开始、停止 | — | 见第 9 节 |
| 25 | 带 Shift 的按键 | `u16 keyCode` | 见第 10 节 |
| 26 | 按键音 | `u8 kind` | 见第 10 节 |
| 27 | 编辑命令 | `u8 kind` | 0 撤销，1 重做，2 粘贴；见第 11 节 |

查询动作总是一帧里的最后一个动作；回答得到的新帧照常处理（可能再带查询）。

### 4.2 查询

Rust 不能直接读输入框，需要时用查询动作向 Kotlin 要：

- 退格撤销上屏：空格刚把“你好”上屏，接着按退格时先查询前文 2 个字，等于“你好”才删掉并恢复拼音 `nihao`。
- 双击空格输入句号：查询前文 2 个字符，是“字 + 空格”时把空格换成句号。
- 英文句首大写：查询大写状态。

### 4.3 布局段

```
u8   form        0 标准，1 分离，2 居中，3 悬浮
f32  width, height        键盘视图的尺寸
f32  x, y                 键盘视图在输入法窗口里的位置
u8   fullWindow           1 表示输入法窗口铺满全屏且透明（悬浮）；0 表示窗口贴底、高度等于键盘
f32  touchLeft, touchTop, touchRight, touchBottom   可触摸区域（窗口坐标；悬浮时用于 onComputeInsets）
f32  barTop, barHeight    候选栏在视图里的位置
u8   n                    候选栏可用的横向区间个数（分隔型竖直铰链时是 2）
     n × (f32 left, f32 right)
f32  keysTop, keysBottom  键区的纵向范围（展开的候选面板盖住这一段）
u32  background           键盘底色（窗口背景用）
```

### 4.4 候选栏段

```
u8   mode        0 空闲（显示工具），1 候选，2 联想
u8   flags       位 0 首选是纠错结果，位 1 可以展开，位 2 已展开，位 3 剪贴板面板打开
u16  n，然后 n 个字符串（候选或联想，按顺序）
u8   工具个数，然后每个工具一个 u8：1 悬浮，2 停靠，3 设置，4 收起，5 剪贴板（面板打开时画成强调色），6 “⋯”，7 返回键盘，8 删除，9 撤销，10 重做，11 粘贴（第 11 节）
```

候选栏的排版、横向滚动、展开面板的排版和纵向滚动、点按判定都在 Kotlin；点中后调用 `bar(...)`。
候选栏用“候选栏底色”铺底，不画分隔线；首选候选垫一块“键”色圆角底，纠错时右上角加一个淡色小点；工具图标由 Kotlin 画。

### 4.5 调色板与绘制清单

调色板：`u8 n` 加 `n × u32`，次序固定：底色、键、功能键、按下、字、淡字、阴影、强调色、强调色上的字、候选栏底色（共 10 个；取值见 `IME-DESIGN.md` 第 10 节）。
Kotlin 画候选栏时用同一套颜色。

绘制清单：`u32 n` 个操作，每个操作 `u8` 操作码加参数，Kotlin 按顺序画。

| 码 | 操作 | 参数 |
|---|---|---|
| 1 | 填充圆角矩形 | `l t r b radius` `color` |
| 2 | 描边圆角矩形 | `l t r b radius width` `color` |
| 3 | 文字 | `cx cy size maxWidth` `color` `u8 flags`（位 0 粗体，位 1 左对齐）字符串。以 (cx, cy) 为中心（左对齐时 cx 是左端）；超过 maxWidth 时缩小字号 |
| 4 | 路径 | `color width`（0 表示填充）`u8 cap`（0 平头，1 圆头）`u16 n`，然后 n 个 `u8 cmd`（0 移到，1 连到，2 闭合）及其后的 `x y`（闭合没有坐标） |
| 5 | 圆 | `cx cy r width`（0 表示填充）`color` |
| 6 | 线段 | `x1 y1 x2 y2 width` `color`，圆头 |
| 7 | 裁剪开始 | `l t r b` |
| 8 | 裁剪结束 | — |

键区（包括按键预览、热区可视化、悬浮键盘的拖动条、剪贴板面板）全部由这份清单画出；候选栏和展开面板不在清单里。

### 4.6 无障碍节点

```
u16 n
n × (u32 id, f32 l t r b, 字符串 朗读文字)
```

`id` 在一次布局内稳定。点击由 `nodeClick(id)` 交回 Rust，效果和点一下这个键相同（不经过热区判定）。

## 5. 触摸的分工

- 按下点落在候选栏（`barTop..barTop+barHeight`）或候选面板展开时落在键区：Kotlin 自己处理，不发给 Rust。
- 其余触摸逐个发给 `touch(...)`：多指时 `ACTION_POINTER_DOWN/UP` 各自发一次，`ACTION_MOVE` 对每个手指各发一次。
- 计时器：每一帧都带 `wakeAt`，Kotlin 先取消上一个，再 `postAtTime` 到这个时刻调用 `tick`。长按（380 ms）、连删（400 ms 后每 70 ms，
  连删 15 次后加速到 35 ms）、双击 Shift 和双击空格的间隔都由 Rust 决定。

## 6. 调试

- `crates/freedrop-keyboard` 的 `kbd-render`（`--features render`）在电脑上把任意形态、任意状态的一帧画成 PNG，
  用于检查布局和外观，不需要真机或模拟器。
- `adb logcat -s FreeDropIme` 只会出现错误和 panic 的位置，以及底部系统区的高度（`bottom band: nav=… tappable=… caption=…`，
  每组数值只记一次），不会出现按键或文字。

## 7. 版本 2 的改动

- `window(...)` 末尾加 `cornerRadius: Int`。
- 新入口 `clipSynced(text, time)`。
- 新动作 22“查询剪贴板”。
- 候选栏 flags 位 3（剪贴板面板打开），工具 5（剪贴板）。
- 文字操作的 flags 位 1（左对齐）。
- 剪贴板面板的无障碍节点 id 从 1000 开始（键的 id 小于 1000）。

## 8. 版本 3 的改动

- 调色板从 9 色变成 10 色：第 7 个从“描边”改为“阴影”（键下方 1 dp 的实色阴影），末尾加“候选栏底色”。
- 绘制清单不再有描边操作（操作码 2 仍然保留）。

## 9. 版本 4 的改动

重新设计（docs/IME-DESIGN.md 第 12 节）带来的改动：

- 新入口 `voice(state, text)`：外壳报告语音输入的进度。`state` 0 开始听，1 中间结果（显示为组字文本），
  2 最终结果（上屏），3 结束或出错。
- 新动作 23“开始语音输入”、24“停止语音输入”。
- 候选栏：
  - 模式 3“表情面板”：`items` 是要铺在键区上的表情，`expanded` 恒为真，栏里只画 `tools`；
  - flags 位 4：“⋯”菜单打开（它的按钮画成强调色）；
  - 工具 6“⋯”、7“返回键盘”、8“删除”。空闲时只有剪贴板（左）和“⋯”（右）；表情面板上是“返回键盘”（左）和“删除”（右）。
    悬浮、停靠、设置、收起不再出现在栏里（编号保留）。
- 布局段的 `keysBottom` 是功能条的上沿，不再是视图底边：面板（剪贴板、表情、菜单）只盖住键，盖不住功能条。
- 绘制清单多了功能条的三个按钮（中/英、切换输入法、语音），分体时还有空隙里的透出键（0.9 倍、42% 不透明度）。
  “⋯”菜单和剪贴板面板一样由 Rust 画在键区里；它的无障碍节点 id 从 2000 开始。

## 10. 版本 5 的改动

与 iOS 键盘交互对齐（docs/IME-IOS-PARITY.md）带来的改动：

- 新动作 25“带 Shift 的按键”，参数 `u16 keyCode`。Kotlin 依次发送 `SHIFT_LEFT` 按下、`keyCode` 按下和抬起（带 `META_SHIFT_ON`）、`SHIFT_LEFT` 抬起，最后调用 `clearMetaKeyStates(META_SHIFT_MASK)`，免得编辑器留下粘滞的 Shift。触控板选字时用它扩大选区。
- 新动作 26“按键音”，参数 `u8 kind`：0 普通，1 删除，2 空格，3 回车。Kotlin 调用 `AudioManager.playSoundEffect(FX_KEYPRESS_*, -1)`，用的是系统自带的音效；手机处于静音或振动模式时不出声。只在用户打开了键盘的“按键音”设置时才会发出。
- 长按出变体的那一排、123 按住滑选，都只改绘制清单，不涉及新的帧字段。
- 长按删除久了，会改为一个词一个词地删。做法是“查询前文”（id 5，64 个字符），回答后发出“删除前文”。

## 11. 版本 6 的改动

- 新动作 27“编辑命令”，参数 `u8 kind`：0 撤销，1 重做，2 粘贴。Kotlin 先调用 `performContextMenuAction(android.R.id.undo / redo / paste)`；编辑器不接（返回 false）时，改发 Ctrl+Z、Ctrl+Shift+Z、Ctrl+V，最后清掉 Ctrl 和 Shift 的元键状态。粘贴由编辑器自己完成，键盘不读剪贴板。
- 新工具 9 撤销、10 重做、11 粘贴。只在居中和分体形态（平板、展开的折叠屏）的空闲候选栏里出现，排在剪贴板右边，和剪贴板隔开 12dp；“⋯”仍在最右。表情面板上没有。
- 工具的排法：剪贴板、返回键盘、撤销、重做、粘贴从左端起按顺序排；其余从右端起排。
- 居中和分体形态下，能往下轻扫的键在主字符上方用小号淡色字标出轻扫打出的字符（只改绘制清单）。
