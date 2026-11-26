# FreeDrop 在 Android 上

Android 端不是另写的原生应用，而是 `apps/desktop` 这个 Tauri 应用加了 Android 目标：界面（Vue）和核心库（Rust）
与桌面端是同一份代码，Android 专有的能力用 Kotlin 写在 `apps/desktop/src-tauri/gen/android/app/src/main/` 里。

> **验证状态（2026-11-20）**：四个 Android 目标都能编译，调试包能打出来；界面的 Android 形态在浏览器里按手机尺寸看过。
> **还没有在任何真机或模拟器上运行过。** 本文描述的是设计和实现，凡是涉及系统行为的地方（后台存活、组播、
> 剪贴板、Shizuku、MediaStore）都需要真机验证后才能当作事实。

系统要求：Android 10（API 29）及以上；`targetSdk` 36。

## 1. 结构

```
┌─────────────── 应用进程 ───────────────────────────────────────────┐
│ FreeDropApp (Application)  ── 进程一启动就通过 JNI 启动核心节点      │
│   ├─ Rust：freedrop-core / -net / -clipboard + src-tauri/src/android.rs │
│   ├─ FreeDropService   前台服务：常驻通知、组播锁、网络变化           │
│   ├─ Notifier / ActionReceiver   请求、进度、完成通知及其按钮          │
│   ├─ Media             content URI → 文件描述符；收到的文件 → MediaStore │
│   ├─ ClipboardBridge / ClipProvider / ClipSyncActivity   系统剪贴板    │
│   ├─ ShizukuClip       通过 Shizuku 管理后台剪贴板辅助进程             │
│   └─ MainActivity      Tauri 窗口（WebView）、分享入口、权限、安全区    │
└────────────────────────────────────────────────────────────────────┘
┌─ 另一个进程（仅在授权 Shizuku 后存在，以 shell 身份运行）─┐
│ ClipWatcherService   监听剪贴板，把文本经 Binder 交回应用  │
└──────────────────────────────────────────────────────────┘
```

关键点：**节点属于进程，不属于窗口。** 系统可能只为前台服务拉起进程（没有 Activity、没有 WebView），
这时也必须能被发现、能接收。所以节点由 `FreeDropApp.onCreate` 启动，Tauri 的窗口起来之后只是拿到同一个节点。
桌面端的行为（窗口启动节点、退出时关闭节点）不变。

Kotlin 与 Rust 之间只有一条很窄的字符串桥（`Native.kt` ↔ `src-tauri/src/android.rs`）：

| 方向 | 入口 | 用途 |
|------|------|------|
| Kotlin → Rust | `Native.start(config)` | 启动节点（数据目录、暂存目录、默认设备名） |
| Kotlin → Rust | `Native.toCore(kind, payload)` | `state`、`set_visibility`、`respond`、`cancel`、`network_changed`、`ui_event` |
| Kotlin → Rust | `Native.clipboardCopied(text, png, sensitive)` | 用户在本机复制了内容 |
| Kotlin → Rust | `Native.clipboardImage(token)` | 粘贴时取回远端图片（阻塞） |
| Rust → Kotlin | `Native.fromCore(kind, payload)` | 事件（`event.state` / `event.incoming` / `event.transfer`）、`publish`、`open_uris`、`clip.*`、`ui.*` |

界面发起的 Android 请求（权限状态、弹出系统授权、取出分享内容）走 Tauri 命令 `android_call`，只放行 `ui.*`。

对核心库的改动只有三处，都是增量接口，桌面端行为不变：

- `Node::send_open_files(device, Vec<SendFile>)`：按**已打开的文件句柄**发送（内容 URI 没有路径）。
- `Node::network_changed()` + `Discovery::refresh()`：网络变化后重新广播、复查已知设备；mDNS 后端实现了它。
- `freedrop_clipboard::AndroidClipboard`：Android 剪贴板后端的逻辑部分（不含 JNI，桌面上有单元测试）。

## 2. 构建

需要：JDK（Android Studio 自带的 jbr 即可，JDK 25 实测可用）、Android SDK（platform 36、build-tools 36）、NDK、
Rust 的四个 Android 目标。环境变量 `JAVA_HOME`、`ANDROID_HOME` 必须设置，`NDK_HOME` 可选。

```powershell
cd apps\desktop
pnpm install
node scripts/android-build.mjs                      # 四个 ABI 的通用调试包
node scripts/android-build.mjs --targets aarch64    # 只打 arm64（真机调试用，快得多）
node scripts/android-build.mjs --check              # 只对四个目标做 cargo check
```

产物在 `src-tauri/gen/android/app/build/outputs/apk/<universal|arm64|…>/debug/`。

**为什么不直接用 `cargo tauri android build`**：Tauri CLI 会把编译出的 `.so` 用**符号链接**放进 `jniLibs`，
Windows 上创建符号链接需要打开“开发者模式”或管理员权限，否则在编译完成后报
`Creation symbolic link is not allowed for this system`。`scripts/android-build.mjs` 做同样的事
（设置同样的环境变量、用 NDK 工具链交叉编译、再调 Gradle），只是把符号链接换成复制，并通过
`-PfreedropPrebuiltRust=true` 让 Gradle 里的 Rust 任务跳过。在已开启开发者模式的 Windows，或 Linux / macOS 上，
`cargo tauri android build --debug --apk` 仍然可以直接用。

`src-tauri/gen/android` 是 `cargo tauri android init` 生成后**手工维护并提交**的工程（清单、Kotlin 源码、Gradle 配置）；
其中 `generated/`、`tauri.build.gradle.kts`、`tauri.settings.gradle` 等由构建重新生成，已被其自带的 `.gitignore` 排除。

应用包名是 `app.freedrop.android`（`tauri.android.conf.json` 覆盖了桌面端的标识符）。

## 3. 局域网发现

mDNS 用的是和桌面端相同的 Rust 实现（自己开 UDP 5353 套接字），不经过系统的 `NsdManager`。Android 上需要两件事：

- **组播锁**（`WifiManager.MulticastLock`）：多数 Wi-Fi 芯片为了省电默认丢弃发给本机的组播帧，不拿这把锁就收不到
  别人的广播和查询。`NetState` 在“前台服务运行中”或“窗口可见”时持有它，两者都不成立时释放。
- **网络变化**：`ConnectivityManager.NetworkCallback` 监听 Wi-Fi / 以太网的出现、消失和地址变化，合并 1.5 秒内的多次
  回调后调用 `Node::network_changed()`：mDNS 以新的实例名重新注册（触发新一轮广播），并对上一个网络里见过的设备
  逐个复查，没人应答的在约 3 秒后剔除。此外 mDNS 库自身每隔几秒也会轮询网卡变化。

## 4. 后台常驻与电量

`FreeDropService` 是类型为 `connectedDevice` 的前台服务，带一条低优先级的常驻通知：

- 通知标题显示当前可见性，正文显示在线的“我的设备”数；
- 按钮：切换可见性（“仅我的设备”⇄“所有人 10 分钟”）、“同步剪贴板”（见第 7 节，Shizuku 生效时不显示）、“停止”。

**什么时候运行**：可见性不是“接收关闭”，或有传输正在进行，或正在配对。三者都不成立时服务停止——
没有通知、不持有组播锁、不监听网络，进程可以被系统正常回收。“停止”按钮就是把可见性切到“接收关闭”。

**对电量的影响（如实说明）**：

- 不持有唤醒锁（wake lock），设备可以正常休眠；有数据包到达时由 Wi-Fi 唤醒。
- 主要成本是**组播锁**：休眠时 Wi-Fi 芯片也要把组播帧交给系统，在组播流量多的网络（很多智能家居设备、
  打印机、电视）里待机耗电会有可感知的增加；安静的家庭网络里影响很小。具体数值没有实测。
- mDNS 自身的周期性流量很少；剪贴板没有常驻连接（见协议 8.4）。
- 厂商的后台管理（以及系统的电池优化）可能在息屏一段时间后暂停应用，表现为“过一会儿就发现不了这台手机”。
  应用内提供了“设为不优化”的引导（只是引导，不强制，默认不改）。

没有做开机自启：重启手机后要打开一次应用才会恢复后台运行。

## 5. 发送

- **分享菜单**：`MainActivity` 注册了 `ACTION_SEND` 和 `ACTION_SEND_MULTIPLE`（`*/*`），覆盖单个/多个文件、图片、
  文本和链接。选中 FreeDrop 后进入“附近”页，顶部显示要发送的内容，**点一台设备即发送**。
- **应用内**：点设备 →“选择文件”，使用系统文件选择器（Tauri 的 dialog 插件）。Android 上没有“选择文件夹”。
- **读取方式**：两种入口拿到的都是 `content://` URI。Kotlin 用 `ContentResolver.openFileDescriptor` 打开，
  把文件描述符**移交**给 Rust（`detachFd`），核心库按 1 MiB 分块从描述符流式读取、边读边算校验——
  不把文件读进内存，也不需要任何存储权限。少数只提供管道（没有大小）的来源，会先流式落到应用缓存里的临时文件
  （打开后立即删除目录项，描述符关闭即释放空间）。

## 6. 接收

- 来自**陌生设备**的请求：应用不在前台时发高优先级通知，带“接受”“拒绝”按钮，5 分钟后随请求一起过期；
  应用在前台时由界面里的卡片处理，不重复通知。
- 来自**“我的设备”**的传输自动接受，显示进度通知（带“取消”）。
- **落盘**：核心库先把文件写进应用私有的暂存目录（`Android/data/app.freedrop.android/files/incoming`，沿用
  “暂存 → 校验 → 原子改名”的流程），传输校验通过后由 `Media.publish` 通过 **MediaStore** 发布到公共目录：

  | 内容 | 位置 |
  |------|------|
  | 图片 | `Pictures/FreeDrop/`（出现在相册里） |
  | 视频 | `Movies/FreeDrop/`（出现在相册里） |
  | 其他文件 | `Download/FreeDrop/` |
  | 文件夹（保持目录结构，内部不再分类） | `Download/FreeDrop/<文件夹名>/` |

  重名由 MediaStore 自动加序号。发布完成后发“已收到”通知：单个文件点开即用对应应用查看，多个文件或文件夹打开系统的
  “下载”界面。整个过程不需要存储权限。
- 代价：发布是一次复制（流式），大文件在发布期间会暂时占用两份空间。发布失败的文件留在暂存目录，不会丢。
- 收到的文本不落盘，通知点开后在应用里查看和复制。

## 7. 共享剪贴板

协议和引擎与桌面端相同（见 `PROTOCOL.md` 第 8 节），Android 的差别全部在平台层。

### 7.1 写入（其他设备复制 → 这台手机可以粘贴）

- **文本**：Android 的剪贴板不支持“粘贴时才提供”的文本，所以收到“我的设备”的通知后**立即取回**文本并写入剪贴板。
  这是协议允许的平台差异（8.5 节）；代价是每次复制都会真的传一次文本。
- **图片**：仍然按需。剪贴板里放的是 `content://app.freedrop.android.clip/<id>.png`，由 `ClipProvider` 提供；
  粘贴的应用打开这个 URI 时，才向对方设备取回图片（系统只把这一个 URI 的读权限临时授给粘贴方）。
- **到期**：通知约两分钟后失效。此时图片 URI 不再可用；文本会留在剪贴板上——后台应用无法确认剪贴板里是否还是自己
  写的内容，贸然清空可能清掉用户刚复制的东西。只有应用恰好在前台、能确认是自己写的内容时才清空。
  也就是说 Android 上**做不到“恢复成占用之前的内容”**。
- FreeDrop 写入的内容带标签 `FreeDrop`，读取路径据此忽略自己的写入，不会回传。

### 7.2 读取（这台手机复制 → 其他设备可以粘贴）

**系统限制**：从 Android 10 起，只有当前拥有输入焦点的应用和默认输入法可以读取剪贴板、收到剪贴板变化通知
（系统服务 `ClipboardService` 里的 `clipboardAccessAllowed` 检查）。后台应用调用 `getPrimaryClip()` 得到的是空，
注册的监听器也不会被回调。所以 FreeDrop 在后台时看不到你复制了什么。

三条读取路径：

| 路径 | 什么时候生效 | 内容 |
|------|--------------|------|
| 前台自动 | FreeDrop 窗口获得焦点时，检查剪贴板里是否有**两分钟内**的新内容 | 文本、图片 |
| 通知上的“同步剪贴板” | 随时；点一下会有一个不可见的窗口短暂获得焦点，读完即关 | 文本、图片 |
| Shizuku | 后台自动，无需任何操作 | 仅文本 |

说明：前两条是无 Shizuku 时的退化方案。Android 12 及以上，每次真正读取其他应用的剪贴板内容时系统会弹出
“FreeDrop 已从剪贴板粘贴”的提示，这是系统行为；为了少打扰，应用先只看剪贴板的描述（标签、时间、敏感标记），
确认是新内容才读取正文。

### 7.3 Shizuku 路径：原理、它绕过了什么、你需要做什么

**它绕过的是哪条限制**：就是上面那一条——“后台应用不能读取剪贴板、收不到变化通知”。绕过的方式不是破解，
而是换一个**本来就被系统豁免**的身份去读：系统权限 `READ_CLIPBOARD_IN_BACKGROUND`（签名级，普通应用拿不到）
的持有者不受该检查限制，而 shell 身份（`com.android.shell`，uid 2000，也就是 `adb shell` 的身份）持有它。

**Shizuku 是什么**：一个独立的开源应用。它的服务进程由用户通过无线调试（免 root）或 root 启动，运行在 shell
（或 root）身份下；经用户在 Shizuku 里逐个授权的应用，可以请它以同样的身份启动自己的一个“用户服务”进程。

**FreeDrop 具体做了什么**：

1. 授权后，`ShizukuClip` 请 Shizuku 启动 `ClipWatcherService`——FreeDrop 自己的一个类，但运行在**另一个进程**里，
   身份是 shell。
2. 这个进程直接调用系统剪贴板服务的接口（`IClipboard`，非公开 API，因此用反射适配不同版本的参数）：
   以 `com.android.shell` 的名义注册变化监听器，变化时读取内容。
3. 读到的**文本**通过 Binder 回传给应用进程，之后和其他路径一样交给同步引擎，只通知给“我的设备”。
4. 带敏感标记的内容不读取正文，只告知引擎“有一次不可同步的复制”（用于撤回此前的通知）。带 `FreeDrop` 标签的
   内容（自己写入的）直接忽略。

**边界**：

- 应用进程本身没有获得任何新权限；系统没有被修改；辅助进程只做上面这一件事。
- 只支持文本，且最多 20 万字符（Binder 单次传输有大小上限）；图片的剪贴板内容是指向别的应用的 URI，
  辅助进程没有读取它的上下文，所以图片仍然走 7.2 的前两条路径。
- 在 Shizuku 里撤销授权、停止 Shizuku 服务或重启手机（免 root 方式下 Shizuku 不会自动启动），辅助进程即结束，
  FreeDrop 回到只能前台读取的状态，设置页会如实显示。
- 安全上的含义：授权意味着你信任 FreeDrop 以 shell 身份运行代码。shell 身份的能力远不止读剪贴板
  （例如安装/卸载应用、读取大量系统信息）；FreeDrop 只用它读剪贴板，但你应当知道授权的范围是整个 shell 身份。

**你需要做的**：

1. 安装 Shizuku（它的 GitHub 发布页或应用商店）。
2. 按 Shizuku 里的指引启动服务：Android 11 及以上可以用“无线调试”配对启动，不需要电脑；已 root 的设备可直接启动。
3. 打开 FreeDrop →“设置”→“Shizuku（后台读取剪贴板）”→“授权”，在 Shizuku 的弹窗里允许。
4. 状态变为“已授权，正在后台同步复制的文本”即生效。

设置页如实显示四种状态：**未安装**、**已安装但服务未运行**、**运行中但未授权**、**已授权**（并区分辅助进程是否真的在运行，
没有运行时显示原因）。

### 7.4 敏感内容

带 `ClipDescription.EXTRA_IS_SENSITIVE`（`android.content.extra.IS_SENSITIVE`）标记的内容——密码管理器复制的密码
通常带这个标记——在三条读取路径里都**不读取正文、不通知**，并撤回此前尚未过期的通知。这个标记是 Android 13 加入的，
但键名是普通字符串，旧版本上由应用自行设置时同样生效。

## 8. 权限清单

清单权限（安装时授予，无弹窗）：

| 权限 | 用途 |
|------|------|
| `INTERNET` | QUIC 传输和 mDNS 的套接字（只用于局域网） |
| `ACCESS_NETWORK_STATE` | 监听网络变化（Wi-Fi 重连、地址变化）后重新广播 |
| `CHANGE_WIFI_MULTICAST_STATE` | 持有组播锁，接收 mDNS 组播；同时是 `connectedDevice` 前台服务类型的前提之一 |
| `FOREGROUND_SERVICE` | 运行前台服务 |
| `FOREGROUND_SERVICE_CONNECTED_DEVICE` | 前台服务类型 `connectedDevice`（Android 14 起要求） |
| `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` | 允许弹出系统的“忽略电池优化”确认框；是否同意由用户决定 |
| `moe.shizuku.manager.permission.API_V23` | 由 Shizuku 的客户端库带入，用于和 Shizuku 通信；未安装 Shizuku 时无效果 |
| `app.freedrop.android.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION` | AndroidX 自动生成的、只有本应用能持有的签名级权限，用来保护应用内部的广播接收器；不涉及任何系统能力 |

以上是调试包合并后清单（`universalDebug`）里的全部权限，加上下面两个运行时权限，没有别的。

运行时权限（按需询问；拒绝后界面显示为“尚未允许 / 已被拒绝”并说明后果，不会静默失效）：

| 权限 | 何时询问 | 用途 | 拒绝的后果 |
|------|----------|------|------------|
| `POST_NOTIFICATIONS`（Android 13+） | 首次引导或设置页里点“允许” | 请求、进度、完成通知和常驻通知 | 后台收不到提醒，只有打开应用才能看到请求；后台服务仍运行 |
| `NEARBY_WIFI_DEVICES`（Android 13+，声明了 `neverForLocation`） | 同上 | 在限制应用访问局域网的系统上发现同一 Wi-Fi 下的设备 | 见下 |

关于 `NEARBY_WIFI_DEVICES`：以 `targetSdk` 36 运行时，用自己的套接字做 mDNS 和 QUIC **目前并不依赖**它。
申请它是因为 Android 16 开始引入（可选开启的）“本地网络访问保护”，其授权归在“附近设备”权限组下，后续版本计划强制执行。
这一点来自对平台文档的理解，没有在开启了该保护的设备上验证过；如果你不授予它而发现功能正常，那是预期之内的。
另外，应用没有申请任何定位、存储或“所有文件访问”权限。

其他清单声明：`<queries>` 里声明了 Shizuku 的包名（Android 11 起查询其他应用是否安装需要声明）；
`ShizukuProvider`（Shizuku 向应用递交 Binder 的入口，受 `INTERACT_ACROSS_USERS_FULL` 保护，普通应用无法调用）；
`ClipProvider`（不导出，只按 URI 临时授权）。

## 9. 界面适配

- **安全区**：窗口是 edge-to-edge 的。原生侧把状态栏、导航栏、刘海和输入法占用的尺寸换算成 CSS 像素传给界面
  （`--inset-*`），与 `env(safe-area-inset-*)` 取较大者，所以新旧 WebView 都适用；横屏时左右刘海同样避让。
- **返回手势**：先关闭打开的面板，再从其他标签页回到“附近”，最后把应用退到后台（不销毁窗口）。
- **深浅色**：跟随系统（与桌面端相同的 CSS）。**横竖屏**：布局是弹性的，旋转不重建窗口。
- **隐藏的桌面功能**：托盘、文件拖放、开机自启、更改下载目录、选择文件夹。
- **首次引导**：第一次打开时用一个面板说明通知、附近设备、电池优化三项各自的用途和当前状态，全部可以跳过，
  之后在“设置 → Android”里随时可改。
- 通知等原生文案跟随界面语言（简体中文 / 英文）。

## 10. 已知限制与未做的事

- 没有在真机上运行过（见文首）。
- 没有开机自启；没有快速设置磁贴；没有直接分享目标（share shortcuts）。
- 不能发送文件夹；接收文件夹时空目录在 Android 10 上可能无法创建（MediaStore 没有“空目录”的概念）。
- 厂商省电策略（小米 15S Pro / HyperOS 3.0 实测，2026-11-27）：默认省电策略下，熄屏后系统冻结器会冻结整个进程
  （`dumpsys greezer` 里是 `FZ uid = … reason : screen off`），前台服务拦不住，表现为熄屏即离线、收不到文件。
  把应用的省电策略设为“无限制”（即加入电池优化白名单）后不再被冻结，熄屏时发现和接收都正常（充电状态下验证；
  未充电时的休眠没有测）。所以电池优化那一步在这类系统上不是可选项。
- 应用不在前台时，系统会打开 Wi-Fi 多播过滤（多播锁此时不起作用），发往 5353 端口的包连单播也会被丢弃：
  这时本机听不到别人的 mDNS 查询，靠自己每 20 秒主动通告一次来保持可见（见 `crates/freedrop-net/src/mdns.rs`）。
- 剪贴板：文本到期后不恢复、不清空（7.1）；Shizuku 路径只支持文本（7.3）；无 Shizuku 时后台复制不会自动同步（7.2）。
- 大文件接收后发布到公共目录是一次复制。
- 发布版（release）构建没有配置签名；目前只验证了调试包的构建。
