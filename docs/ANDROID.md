# FreeDrop 在 Android 上

Android 端不是另写的原生应用，而是 `apps/desktop` 这个 Tauri 应用加了 Android 目标：界面（Vue）和核心库（Rust）
与桌面端是同一份代码，Android 专有的能力用 Kotlin 写在 `apps/desktop/src-tauri/gen/android/app/src/main/` 里。

> **验证状态（2026-11-27）**：在一台小米 15S Pro（HyperOS）上与 Windows 电脑实测过：互相发现、双向传文件、
> 六位码配对、双向剪贴板（文本）、熄屏接收（接电源、省电策略“无限制”）、蓝牙 LE 发现。
> **没有验证的**：其他机型和 Android 版本、Shizuku 后台剪贴板、图片剪贴板、不接电源时的熄屏表现。
> 本文里没有标明“实测”的系统行为，仍应当作设计而不是事实。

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
│   ├─ BleRadio          蓝牙 LE 广播与扫描（实验性，默认关闭，见 3.1）      │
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
| Kotlin → Rust | `Native.bleReceived(payload, address)` | 扫描到一条 FreeDrop 蓝牙广播（厂商数据原文 + 对方蓝牙地址） |
| Kotlin → Rust | `Native.bleStatus(advertising, scanning)` | 蓝牙广播 / 扫描的实际状态 |
| Rust → Kotlin | `Native.fromCore(kind, payload)` | 事件（`event.state` / `event.incoming` / `event.transfer`）、`publish`、`open_uris`、`clip.*`、`ui.*`、`ble.advertise` / `ble.scan` |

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

### 3.1 蓝牙 LE 发现（默认关闭，设置里可开）

协议见 `docs/PROTOCOL.md` 第 11 节。广播和扫描（S2a）已在真机上验证；经蓝牙连接问到对方网络地址的那一步（S2b-1，`BleGatt.kt`，协议 11.3）
也已在小米 15S Pro 与 Windows 之间两个方向实测通过。仍然默认不启用，也没有做进设置页（原因见本节末尾）。

**分层。** Android 的蓝牙接口只有 Java 的，所以射频在 Kotlin，逻辑在 Rust：

- `crates/freedrop-ble` 的 `bridge` 模块（`BridgedDiscovery`）：广播内容的编解码、负载变化才重发、
  过滤自己的广播、15 秒过期、`Found` / `Lost` 事件。它不依赖 JNI，所有平台都编译，桌面上有单元测试。
  它对外只要求一个 `Radio`（两条命令：广播这段负载 / 开始或停止扫描）并给出一个 `RadioSink` 收回执。
- `src-tauri/src/android.rs`：`KotlinRadio` 把两条命令经 `Native.fromCore("ble.advertise" | "ble.scan")` 送到 Kotlin，
  `Native.bleReceived` / `Native.bleStatus` 把结果送回 `RadioSink`。启动节点前调用 `freedrop_ble::install_radio`，
  之后 `NetConfig.ble = true` 时 `start_node` 照常通过 `BleDiscovery::new()` 拿到后端。
- `BleRadio.kt`：`BluetoothLeAdvertiser` + `BluetoothLeScanner`。核心只说“想要什么”，`BleRadio` 记住它，
  并在任何前提变化时（蓝牙开关、权限、窗口出现或消失）重新对齐，核心不需要重发命令。

**广播。** 厂商数据（公司标识 `0xFFFF`）= 核心给出的负载，不带设备名和发射功率（24 字节负载已占满传统广播），
GATT 服务开着时可连接（见下），否则不可连接，间隔 100 ms（`ADVERTISE_MODE_LOW_LATENCY`），无超时，一直发到核心撤回。
负载变化时停掉旧广播再发新的，系统会给新广播换一个随机地址。只要进程活着（前台服务在）就一直广播，息屏时也是。

**扫描。** 只收厂商数据以 `0xFFFF` + `0xFD` 开头的广播（`ScanFilter`），`SCAN_MODE_BALANCED`。
**只在窗口可见时扫描，后台不扫。** 原因是实测结果，不是省事：息屏后系统对过滤扫描只在最初几秒回调，
之后长时间静默（小米 15S Pro / Android 16，`LOW_POWER` 和 `BALANCED` 两种模式都试过：约 10～20 秒后不再有回调，
其后 60～90 秒一条都没有），而“15 秒没听到就算离开”的规则在这种节奏下只会让设备不停地出现又消失。
这样做并不丢功能：后台时别人靠这台手机的**广播**找到它；用户打开窗口要发东西时，扫描在一秒内恢复。
其余细节：系统对 30 秒内启动超过 5 次扫描的应用会静默丢弃结果，所以启动次数自己限在 4 次以内；
窗口连续打开超过 20 分钟时换一个新的扫描（长时间运行的扫描会被系统降级）。

**GATT（S2b-1，已实测）。** `BleGatt.kt`：广播期间开一个 GATT 服务（一个可读可写的特征，不配对），
把收到的写入和读取原样交给核心（`Native.bleWritten` / `bleRead` / `bleGone`），内容由核心解释。
作为发起方时（`ble.exchange`）：连接、协商 MTU、发现服务、写、读、断开，总共最多 8 秒，首次连接失败（常见的状态 133）会立刻重试一次。
扫描除了 FreeDrop 的厂商数据，还匹配广播着 FreeDrop 服务 UUID 的设备——Windows 接受连接的地址和它发厂商数据的地址不是同一个。
连接只在扫描到对方之后发起，而扫描只在窗口可见时进行，所以后台不会主动经蓝牙连接别人。

**权限。** Android 12+ 需要运行时权限 `BLUETOOTH_ADVERTISE` 和 `BLUETOOTH_SCAN`（后者声明了 `neverForLocation`），
它们和 `NEARBY_WIFI_DEVICES` 同属“附近设备”权限组，弹出的是同一类对话框。`BLUETOOTH_CONNECT`（同一个权限组）用于 GATT：
有它才开 GATT 服务、才把广播设为可连接、才主动连别的设备；没有它时一切照旧，只是别人无法经蓝牙问到这台手机的地址。Android 10 / 11 上广播用旧的安装时权限（`BLUETOOTH` / `BLUETOOTH_ADMIN`，
清单里限定 `maxSdkVersion=30`），而扫描在这两个版本上需要**定位权限**，FreeDrop 不申请定位，
所以 **Android 10 / 11 只广播、不扫描**（能被发现，自己发现不了别人）。

`BLUETOOTH_CONNECT` 是后加的，实测踩到一个坑（HyperOS / Android 16）：已经授予过扫描和广播的用户升级后，
系统只为这一项再弹一次对话框；如果这次被关掉或拒绝，设置页里的“附近的设备”**看起来仍是“允许”**
（组里另外两项还在），再去点它什么也不会改变。能补上的办法是在应用里再请求一次（目前是调试入口 `--es freedrop.ble on`，或界面的 `bluetooth` 动作），
或者在设置里把该权限先关再开。另外 HyperOS 默认不允许 `adb shell pm grant`
（要在开发者选项里另开“USB 调试（安全设置）”），调试时只能在手机上点。

**蓝牙关闭、中途开关、权限缺失**都不算错误：节点照常启动，状态里写明原因
（`failed: Bluetooth is off` / `failed: the Nearby devices permission is missing`），
蓝牙打开（监听 `ACTION_STATE_CHANGED`）或权限到位（窗口回到前台时复查）后自动恢复，不需要重启应用。
这一段是在真机上反复开关蓝牙改出来的，三个系统行为值得记下（小米 15S Pro / HyperOS / Android 16）：

- `ACTION_STATE_CHANGED` 用“不导出”的接收器（`RECEIVER_NOT_EXPORTED`）**收不到**——它是蓝牙协议栈发的，
  不算接收器眼里的“系统”。所以接收器注册为导出的；这个动作是受保护的广播，别的应用发不了。
  另有兜底：因蓝牙关闭而受阻时每 15 秒复查一次。
- 从控制中心“关闭蓝牙”**并不会停掉已有的 LE 广播**（低功耗部分仍在运行），而此时应用已经拿不到接口去停它。
  如果恢复时直接再发一个，同一个负载就会从两个地址同时出现。所以关闭时把旧的回调记下来，
  蓝牙可用后先显式停掉旧广播、旧扫描，再启动新的。
- 蓝牙刚报告“已打开”的那一刻启动的扫描能注册成功，但**之后一条结果都不回调**。所以打开后等 3 秒再启动广播和扫描。

**怎么打开。** “设置 → 蓝牙发现”：关闭（默认）/ 窗口打开时 / 始终，以及“离线判定”的时间；改动立即生效，
不需要重启应用（协议 11.5）。选了非“关闭”而蓝牙权限还没给时，会弹出权限请求；权限缺失或系统蓝牙关闭时设置项下面有一行提示。
窗口是否可见由 `BleRadio` 的生命周期回调经 `Native.toCore("window", …)` 告诉核心。
“始终”在 Android 上是始终广播；扫描仍只在窗口可见时进行（见上）。

**旧的调试入口**还在，只对调试包有效，并且只在用户还没在设置里选过档位时起作用（等同于“始终”）：

```powershell
adb shell am start -n app.freedrop.android/.MainActivity --es freedrop.ble on    # 或 off；首次会弹权限对话框
adb shell am force-stop app.freedrop.android                                     # 调试开关在下次启动核心时生效
adb shell am start -n app.freedrop.android/.MainActivity
adb shell am start -n app.freedrop.android/.MainActivity --es freedrop.ble status  # 把当前状态打到 logcat
adb logcat -s FreeDrop                                                           # “ble: …” 和 freedrop_ble 的日志
adb shell setprop log.tag.FreeDrop VERBOSE                                       # 可选：每收到一条广播打一行
```

为什么仍然默认关闭：S2b-1 只做过一次真机实测（还有一次未解释的连接超时，见协议 11.3），
没有共同网络的设备也还连不上（S2b-2）。更多验证之后应改为默认开启，并在首次引导里说明蓝牙权限。

**日志。** 为了能在手机上看到核心的判断，`android.rs` 装了一个很小的 `tracing` 订阅者，把 FreeDrop 各 crate 的
警告 / 错误以及 `freedrop_ble` 的调试日志（每台设备出现、消失各一行）转到 logcat 的 `FreeDrop` 标签下。

**电量。** 没有实测数值。按原理：广播是每 100 ms 在三个信道上各发一个不到 1 ms 的包，平均电流远小于待机电流；
扫描只在窗口可见时进行。

**验证状态（2026-11-27，小米 15S Pro / Android 16 ↔ Windows 11 开发机）**：逐项结果见 `docs/PROTOCOL.md` 11.4。
手机一侧的数字：窗口可见时 40 秒内收到电脑广播 51 次，最长间隔 3.6 秒；电脑停止后 15 秒判定离开。
没有验证的：Android 10 / 11 上“只广播”的行为、Android 12～15、其他厂商的系统、亮屏但应用在后台时的扫描（按设计不扫）。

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
| FreeDrop 输入法 | 把它设为默认输入法后，后台自动（第 11 节） | 文本、图片 |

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
| `BLUETOOTH`、`BLUETOOTH_ADMIN`（仅 Android 10 / 11，`maxSdkVersion=30`） | 蓝牙 LE 广播（实验性，默认关闭，见 3.1） |
| `ACCESS_WIFI_STATE`、`CHANGE_WIFI_STATE` | Wi-Fi Direct：没有共同网络时临时建组或加入别人的组（`PROTOCOL.md` 11.6） |

以上是调试包合并后清单（`universalDebug`）里的全部安装时权限，加上下面的运行时权限，没有别的。

运行时权限（按需询问；拒绝后界面显示为“尚未允许 / 已被拒绝”并说明后果，不会静默失效）：

| 权限 | 何时询问 | 用途 | 拒绝的后果 |
|------|----------|------|------------|
| `POST_NOTIFICATIONS`（Android 13+） | 首次引导或设置页里点“允许” | 请求、进度、完成通知和常驻通知 | 后台收不到提醒，只有打开应用才能看到请求；后台服务仍运行 |
| `NEARBY_WIFI_DEVICES`（Android 13+，声明了 `neverForLocation`） | 同上 | 在限制应用访问局域网的系统上发现同一 Wi-Fi 下的设备 | 见下 |
| `BLUETOOTH_ADVERTISE`、`BLUETOOTH_SCAN`（Android 12+，后者声明了 `neverForLocation`） | 只在打开蓝牙发现（调试入口，见 3.1）时询问 | 蓝牙 LE 广播与扫描 | 蓝牙发现不工作，其余功能不受影响 |
| `ACCESS_FINE_LOCATION`（仅 Android 10～12，`maxSdkVersion=32`） | 目前不主动询问 | 这几个版本上 Wi-Fi Direct 要求定位权限（13 起改由 `NEARBY_WIFI_DEVICES` 管） | 这些版本上不能临时建 Wi-Fi Direct 网络 |

关于 `NEARBY_WIFI_DEVICES`：以 `targetSdk` 36 运行时，用自己的套接字做 mDNS 和 QUIC **目前并不依赖**它。
申请它是因为 Android 16 开始引入（可选开启的）“本地网络访问保护”，其授权归在“附近设备”权限组下，后续版本计划强制执行。
这一点来自对平台文档的理解，没有在开启了该保护的设备上验证过；如果你不授予它而发现功能正常，那是预期之内的。
另外，Android 13 起 Wi-Fi Direct（`WifiLink.kt`，`PROTOCOL.md` 11.6）**确实需要**它：没有它时手机不能临时建组或加入，
只经蓝牙看到、又没有共同网络的设备连不上。
应用没有申请存储或“所有文件访问”权限；定位权限只在 Android 10～12 上为 Wi-Fi Direct 声明（见上表），不用来推断位置。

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
- 蓝牙 LE 发现默认关闭，在设置里打开；后台不扫描；Android 10 / 11 只广播不扫描（3.1）。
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

## 11. 输入法

FreeDrop 自带一个拼音输入法（“FreeDrop 输入法”），设计见 `IME-DESIGN.md`，Rust 与 Kotlin 之间的接口见 `IME-BRIDGE.md`。

- **组成**：键盘的逻辑全在 Rust——`crates/freedrop-keyboard`（布局、触控热区、组字和手势、候选栏状态、绘制清单、配置）
  加 `crates/freedrop-ime`（词库、拼音切分、组句、纠错、联想、本机学习），由 `crates/freedrop-ime-android` 编成
  `libfreedrop_ime.so`。Kotlin 只是一层外壳（`gen/android/.../ime/`）：`FreeDropIme` 转发回调并执行编辑动作，
  `KeyboardView` 按绘制清单作画并画候选栏，`ImeAccess` 提供无障碍节点。
- **进程**：输入法服务声明为 `android:process=":ime"`，这个进程只加载 `libfreedrop_ime.so`（3 MB 左右），
  `FreeDropApp` 在这里不启动 FreeDrop 核心。主进程不加载键盘库。
- **词库**：雾凇拼音（GPL-3.0-only），构建时由 `scripts/android-build.mjs` 按 `crates/freedrop-ime/dict/source.json`
  下载并校验，编译成三层：`assets/ime/base.lex`（8.6 MB）、`ext.lex`（6.5 MB）、`tencent.lex`（17.7 MB）。
  用户在设置里选档位（精简 / 标准 / 完整，默认标准），输入法只把该档需要的层解压到 no-backup 目录，不需要的层删掉。
- **设置**：在 FreeDrop 的“设置 → 输入法”里（Vue 页面 `KeyboardSheet.vue`，经 `ime_get_config` / `ime_set_config` /
  `ime_clear_learned` 命令由主进程的 Rust 读写 `filesDir/ime/config.json`）。键盘工具栏的齿轮和系统输入法设置里的
  “设置”都会打开这一页（后者经 `MainActivity` 的别名 `.ImeSettings`）。
- **启用**：系统设置 → 语言与输入法（各厂商名称不同）→ 启用“FreeDrop 输入法”，再设为默认；设置页的按钮可以跳到系统设置
  或弹出输入法选择器。键盘上长按“中/A”键也能切换到别的输入法。
- **剪贴板**：设为默认输入法后，系统允许 FreeDrop 这个应用在后台读取剪贴板，7.2 节主进程里的变化监听因此在后台也生效。
  设置里的“把复制的内容交给 FreeDrop 同步”关闭时，FreeDrop 不在前台就不读取（`ClipboardBridge` 经 `Native.toCore("ime_relay")`
  问主进程的 Rust）；FreeDrop 的“共享剪贴板”总开关优先。
- **剪贴板面板**：键盘上的剪贴板图标列出当前剪贴板和最近从其他设备同步来的文字，点一下上屏。`:ime` 进程自己注册剪贴板监听，
  只把标签为 `FreeDrop`、不带敏感标记的文字交给核心（`ImeCore.clipSynced`），最多 5 条、1 小时，只在内存。密码框里没有面板，
  敏感内容打码显示。见 `IME-DESIGN.md` 8.1。
- **边距**：键盘左右下三边的边距（设置 → 输入法 → 边距，默认“自动”按屏幕圆角放宽），见 `IME-DESIGN.md` 第 7 节。
- **隐私**：输入法不发起网络请求，不记录输入内容，日志里只有错误和 panic 的位置；学习的只有“选过的词 / 词对的次数”和每个键的
  平均触点偏移，密码框和无痕输入不学习，设置页可一键清除。
- **调试**：`adb logcat -s FreeDropIme`。键盘核心崩溃时会退回“字母直接上屏”的英文键盘并记一条日志。
  发布版的未裁剪符号留在 `target/android-symbols/<abi>/libfreedrop_ime.so`。
