# iOS 与 iPadOS

FreeDrop 的 iPhone / iPad 版和桌面版、Android 版是同一份代码：Rust 核心（`freedrop-core`、`freedrop-net` 等），
外面套 Tauri 2 的壳和同一套 Vue 界面。它只和别的 FreeDrop 设备互通，**不做原生 AirDrop**。

本文前半部分是方案（第 1–6 节），后半部分是构建、签名和实测（第 7–10 节）。macOS 版见 `docs/MACOS.md`。

## 1. 总体结构

```
apps/desktop/
  src/                      Vue 界面（与桌面、Android 共用；按平台显示/隐藏）
  src-tauri/
    src/ios.rs              iOS 专有的 Rust：与 Swift 的桥、剪贴板、后台任务、直连
    tauri.ios.conf.json     bundle ID app.freedrop.ios、最低 iOS 15
    gen/apple/              Xcode 工程（由 `tauri ios init` 生成，之后手工维护并提交，和 gen/android 一样）
      project.yml           XcodeGen 描述：App 目标 + 分享扩展目标
      Sources/freedrop-desktop/ main.mm、IosHost.swift（UIKit 那一半）、freedrop-bridge.h
      ShareExtension/       分享扩展（ShareViewController.swift、Info.plist、entitlements）
      freedrop-desktop_iOS/ App 的 Info.plist 和 entitlements
crates/freedrop-net/src/dnssd.rs   iOS 用的发现后端（系统 DNS-SD）
```

### 1.1 Tauri 2 的 iOS 目标怎么接

- **生成工程**：`pnpm tauri ios init` 只能在 Mac 上跑（要 Xcode 和 XcodeGen）。开发机是 Windows，所以第一次由 CI 的 macOS runner
  生成（`.github/workflows/apple.yml` 里 “Generate the Xcode project” 一步：`gen/apple/project.yml` 不存在时才 `init`），
  下载后提交进仓库，再在上面做 FreeDrop 自己的修改。以后不要重新 `init`，否则会覆盖这些修改。
- **改工程只改 `project.yml`**：Info.plist 的键、entitlements、目标都写在 `project.yml` 里（Info.plist / entitlements 文件
  只是它生成的结果，两边保持一致）。CI 每次构建前都用 XcodeGen 从 `project.yml` 重新生成 `.xcodeproj`，并把整个 `gen/apple`
  上传成 artifact `ios-gen-apple`，所以在 Windows 上改了 `project.yml` 也能构建；需要时把 artifact 里的 `.xcodeproj` 提交回来。
  在 Mac 上手工重新生成：`cd apps/desktop/src-tauri/gen/apple && mkdir -p Externals && xcodegen generate`。
- **Rust 怎么进 App**：Tauri 把 `freedrop_desktop_lib` 编成静态库 `libapp.a`。Xcode 的构建阶段调用 `pnpm tauri ios xcode-script`，
  它必须在 `tauri ios build` / `tauri ios dev` 运行时才能工作（两者之间走一个本地 WebSocket），所以**不能直接用 `xcodebuild`**，
  要用 `pnpm tauri ios build` 或 `pnpm tauri ios dev`。
- **入口**：`main.mm` 先调 Swift 的 `freedrop_ios_install()`（装好 Rust → Swift 的回调、注册前后台通知），再调 Tauri 的 `start_app()`。
- **Rust ↔ Swift 的桥**（`src-tauri/src/ios.rs` 开头有完整表格），做法和 Android 的 JNI 桥一样，只有两个 C 调用：
  - Rust → Swift：`call(kind, payload) -> String`。函数指针由 Swift 在启动前交给 Rust，所以静态库里没有未定义符号。
  - Swift → Rust：`freedrop_ios_event(kind, payload)`（前台/后台、分享扩展有新东西、用户复制了文字），
    `freedrop_ios_clipboard_image`（取别的设备提供的图片）。
- **核心照旧**：节点由 Tauri 的 `setup` 启动（与桌面相同的 `start_core`），数据目录是 App 沙盒里的
  `Library/Application Support/app.freedrop.ios`（身份密钥 `identity.key` 在这里，“文件” App 看不到）。

### 1.2 iPhone 和 iPad 的界面

界面本来就是响应式的，iOS 上只做了少量调整：

| 情况 | 布局 |
|------|------|
| iPhone 竖屏、横屏；iPad 分屏后窄于 760 pt（Slide Over、1/3 分屏） | 页面在上，底部标签栏（同 Android） |
| iPad 全屏或 1/2 以上分屏（≥ 760 pt） | 左侧竖排标签栏，页面居中，最宽 760 pt（同桌面宽窗口） |

- 刘海、灵动岛、Home 指示条：`viewport-fit=cover` 加 CSS `env(safe-area-inset-*)`（WKWebView 原生支持，不像 Android 要从原生侧传）；
  宽布局下也给底部留出 Home 指示条的空间。
- 触控尺寸：按钮最小 44 pt（同 Android）；关掉整页橡皮筋回弹、点按灰色高亮和长按菜单。
- iPad 支持所有方向和分屏（Info.plist 的 `UISupportedInterfaceOrientations~ipad` 四个方向都有，不设 `UIRequiresFullScreen`）。
- 隐藏桌面专有的东西：拖放、选文件夹发送、开机自启、改下载目录、蓝牙“始终”档。
- 设备类型新增 `ios`（显示为 “iPhone / iPad”，图标是顶部带听筒缝的手机）。iPad 也报 `ios`：类型是编译期决定的，区分 iPad 要改核心的接口，先不做。
- 发送：点设备 → 选文件（系统文档选择器，可以选“文件”和 iCloud 里的东西）或输入文字；也可以从别的 App 分享进来（第 3.5 节）。

## 2. 功能矩阵

“前台”指 FreeDrop 在屏幕上；“后台”指切走以后。iOS 在 App 离开屏幕几秒后就把它挂起，挂起后不运行任何代码，这是所有限制的根源。

| 功能 | 前台 | 后台 | 做法 / 条件 | 状态 |
|------|------|------|------------|------|
| 局域网发现（mDNS） | 能被发现，也能发现别人 | 不公告自己（避免别人看到一台连不上的设备）；回到前台立即重新公告 | 系统 DNS-SD（mDNSResponder），见 3.1。要“本地网络”权限；Info.plist 里有 `NSLocalNetworkUsageDescription` 和 `NSBonjourServices: _freedrop._udp` | macOS 上对真实 mDNSResponder 自动测试通过；iOS 未实测 |
| 局域网 QUIC 收发 | 能 | 正在进行的传输还能跑约 30 秒（后台任务）；新连接进不来 | 与其他平台相同的 `freedrop-net` QUIC | 模拟器（iPhone、iPad）能启动，界面、设备名、剪贴板后端正常；收发未实测 |
| 配对（6 位码） | 能 | — | 与其他平台相同 | 未实测 |
| 收到的文件 | 存进 App 的 Documents，在“文件” App 的“我的 iPhone › FreeDrop” | 后台任务内收完的照样落盘 | `UIFileSharingEnabled` + `LSSupportsOpeningDocumentsInPlace`；历史里“显示”打开“文件” App 的这个文件夹 | 未实测 |
| 收到照片存进“照片” | 不自动 | — | 用户在“文件”里“存储图像”。自动入相册要 `NSPhotoLibraryAddUsageDescription`，以后可加 | 未做 |
| 分享扩展（从别的 App 分享给 FreeDrop） | 扩展把内容放进 App Group，提示“打开 FreeDrop 选设备”，并发一条点了就打开 FreeDrop 的通知 | 同左（扩展本身随时可用） | 见 3.5。**要签名并开 App Group**，未签名包里扩展只会提示“没有 App Group” | 编译通过，已嵌进 App（CI 检查）；未实测 |
| 剪贴板：别的设备 → iPhone | 对方复制后，FreeDrop 在前台时立即写进剪贴板（文字和图片），2 分钟后过期 | 挂起时收不到通知；回到前台后的下一次复制才会同步 | 复用 Android 的剪贴板逻辑（文字到达即取；图片也立即取，因为 App 挂起后无法按需提供） | 未实测 |
| 剪贴板：iPhone → 别的设备 | 只有文字。FreeDrop 在前台时每秒看一次 `changeCount`；切回 FreeDrop 时也会查一次“离开期间复制的东西” | 不能（iOS 不允许后台读剪贴板） | 读剪贴板时 iOS 16+ 会弹“允许粘贴”，除非用户在“设置 › FreeDrop › 从其他 App 粘贴”选“允许”。只有打开“共享剪贴板”时才看剪贴板 | 未实测 |
| 蓝牙 LE 发现 | iPhone 能扫描并看到别的设备，也能通过 GATT 问到它们的地址；GATT 服务端也在 | 不做（没有声明 `bluetooth-central/peripheral` 后台模式；设置里没有“始终”） | 与 macOS 同一个 CoreBluetooth 后端。**iOS 不允许应用在广播里放厂商数据**，只能广播服务 UUID，所以别的设备多半**看不到 iPhone**（只认厂商数据的扫描端看不到），见 3.3 | 编译通过；未实测 |
| 没有共同网络时直连 | iPhone 加入对方建的网络 | — | iOS 没有 Wi-Fi Direct，见第 4 节。iPhone 用 `NEHotspotConfiguration` 加入 Windows / Android 建的组（要 Hotspot Configuration 能力，系统会问一次） | 已接上；未实测 |
| 通知 | 前台不发（界面里有） | 后台任务期间：有人要发东西、收完了 | `UNUserNotificationCenter`，第一次回到前台时请求权限 | 未实测 |
| 开机自启、菜单栏/托盘 | — | — | iOS 没有 | 不做 |
| 原生 AirDrop | — | — | 按要求不做 | 不做 |

## 3. 各部分的做法

### 3.1 发现：为什么 iOS 不用 `mdns.rs`

桌面和 Android 的 `freedrop-net/src/mdns.rs`（`mdns-sd` 库）自己开组播套接字收发 mDNS。iOS 14 起，**第三方应用用 BSD 套接字收发组播/广播
需要 Apple 单独批准的 `com.apple.developer.networking.multicast` 能力**（要填申请表，审核看用途，不保证给）。没有它，发往
224.0.0.251:5353 的包直接被系统拒绝。

所以 iOS 用新写的 `freedrop-net/src/dnssd.rs`：调用系统的 DNS-SD C 接口（`dns_sd.h`，`DNSServiceRegister` / `Browse` / `Resolve` /
`GetAddrInfo`），由系统的 mDNSResponder 代为收发。它只需要“本地网络”权限和 Info.plist 里列出的 `_freedrop._udp`，不需要组播能力。

- 公告的内容与 `mdns.rs` **完全相同**：同一服务类型、同一组 TXT 键（直接调用 `mdns.rs` 里的 `txt_properties` / `parse_identity`，
  所以 crypto 会话以后在那两个函数里加的键会自动带上）、同样每次换随机实例名和随机主机名（自己注册 `fd-xxxx.local.` 的 A/AAAA 记录，
  不暴露系统主机名）。所以 iPhone 和桌面、Android 互相能看到。
- 所有 DNS-SD 调用和回调都在一个私有串行 dispatch queue 上（`DNSServiceSetDispatchQueue`），不轮询套接字。
- 退到后台时撤下公告（`dnssd::set_suspended`），回到前台用新名字重新公告（顺便带上新网络的地址）。
- 没有 `mdns.rs` 的“单播补发”（端口 25353）：那是为单向组播的网络准备的，在 iOS 上收发也要组播能力才有意义。
  在“有线电脑 + Wi-Fi 手机、路由器不转发组播”的网络里，iPhone 可能看不到有线那台电脑（对方仍可能看到 iPhone）。
- macOS 也编译这个模块，CI 的 macOS 任务用真实的 mDNSResponder 测试“公告 → 发现 → 挂起时消失 → 恢复后用新名字出现 → 关闭后消失”。
  macOS 桌面版仍用 `mdns.rs`（已实测过，且有单播补发）。

### 3.2 传输

与其他平台相同的局域网 QUIC（`quinn` + `rustls`/`ring`，单播 UDP，不需要特殊能力）。iOS 上的限制都来自挂起：

- 正在传的时候切走：Rust 在有传输进行时让 Swift 申请后台任务（`beginBackgroundTask`），iOS 一般给 30 秒左右，过期前结束；
  大文件在这段时间里传不完就会中断，回来后可以用“断点续传”接着传（核心已有）。
- 挂起时别人发来：连接不上，对方显示失败。没有办法让 iOS 为一个局域网 P2P 连接唤醒 App（`URLSession` 后台传输只支持 HTTP(S) 到服务器，
  推送通知需要服务器，都不适用）。**要接收就得把 FreeDrop 开在前台**，这和 AirDrop 以外的所有第三方 iOS 互传应用一样。

### 3.3 蓝牙

- 复用 macOS 的 CoreBluetooth 后端（`freedrop-ble/src/corebluetooth.rs`，cfg 改成 macOS 和 iOS 都编译）。
- Info.plist 有 `NSBluetoothAlwaysUsageDescription`；用户在设置里打开“蓝牙发现”（“打开时”档）后才会创建 CoreBluetooth 对象，才会问权限。
- 广播：Apple 只允许应用设置本地名称和服务 UUID，**厂商数据会被丢弃**，FreeDrop 的 24 字节身份负载上不了天。iPhone 仍广播 GATT 服务 UUID，
  macOS 的扫描端会把“广播 FreeDrop 服务的设备”当作附近设备去问；Windows / Android 的扫描端只认厂商数据，看不到 iPhone。
  要让它们也看到，需要扫描端在看到 FreeDrop 服务 UUID 时也发起 GATT 询问——这是 `freedrop-ble` 的改动，列为后续工作。
- 后台：没有声明蓝牙后台模式。声明了也只能在后台收到 BLE 事件、短暂唤醒，接下来的 QUIC 连接仍然要 App 活着；上架审核还要解释用途。暂不做。

### 3.4 收到的文件

- 下载目录是 App 的 `Documents`，每次启动按当前沙盒路径重新设置（重装或更新后沙盒路径会变，所以不能存绝对路径）。
- Info.plist 的 `UIFileSharingEnabled` 和 `LSSupportsOpeningDocumentsInPlace` 让“文件” App 显示“我的 iPhone › FreeDrop”，
  用户可以在那里打开、移动、存到“照片”、用别的 App 打开。
- 历史里的“显示”用 `shareddocuments://` 打开“文件” App 的这个文件夹。

### 3.5 分享扩展

- 扩展目标 `FreeDropShare`（bundle ID `app.freedrop.ios.share`），出现在系统分享面板里，接受文件、照片、视频、文字和网页链接。
- 扩展不能运行核心（内存上限约 120 MB、没有设备列表、不能长时间运行），也不能直接打开主 App。所以它只做交接：
  1. 把分享的内容复制到 App Group 容器（`group.app.freedrop.ios`）的 `Inbox/<id>/`，写一个 `share.json`，写完整后再改名，主 App 看不到半成品；
  2. 显示“打开 FreeDrop，点一下设备就能发送”，并发一条通知，点通知就打开 FreeDrop；
  3. FreeDrop 回到前台时把它取走（移到 `Taken/`，一天后删除），界面和 Android 的分享一样：顶部显示“要发送的内容”，点设备就发。
- 需要签名时为两个目标都开 App Group（第 8 节）。未签名的包里 `containerURL` 是空的，扩展会说明原因，不会崩溃。

### 3.6 剪贴板

- 远端 → 本机：复用 `freedrop-clipboard` 里 Android 的剪贴板逻辑（`AndroidClipboard`，它本身不含 Android 代码）。文字一到就取回写入；
  图片也立即取回（Android 上图片可以等粘贴时再取，iOS 上 App 挂起后无法再提供数据）。写入的内容带 FreeDrop 自己的类型标记和 2 分钟过期时间，
  不会被当成本机复制发回去。
- 本机 → 远端：只在“共享剪贴板”打开且 FreeDrop 在前台时看剪贴板。看 `changeCount` 不会触发提示；真正读文字时 iOS 16+ 会弹“允许粘贴”，
  用户可以在“设置 › FreeDrop › 从其他 App 粘贴”里改成“允许”。第一次打开时只记下当前状态，不会把以前复制的东西发出去。暂不发送本机复制的图片。

## 4. 没有 Wi-Fi Direct 时怎么办

iOS 不对第三方应用开放 Wi-Fi Direct，也不允许应用自己建热点。替代方案按可行性排：

1. **iPhone 加入对方建的网络（已接上）**：没有共同网络、但通过蓝牙看到了对方时，核心已有的“直连”流程会让能建网的一方建组——
   Windows 建 legacy 模式的 Wi-Fi Direct 组、Android 建 Wi-Fi Direct 组——再通过蓝牙把网络名和密码交给 iPhone。iPhone 用
   `NEHotspotConfiguration` 加入（`joinOnce`，不会记住这个网络；系统会问用户一次），拿到地址后照常走 QUIC。
   需要：签名时开 **Hotspot Configuration** 能力；并且 iPhone 得先通过蓝牙发现对方（iPhone 扫描对方没问题，见 3.3）。
2. **个人热点**：iPhone 开个人热点，电脑/手机连上，或者反过来 iPhone 连 Windows 的移动热点 / Android 热点。之后就是同一个局域网，
   发现和传输都不用改。这是现在最稳的办法，写进用户说明即可。
3. **Wi-Fi Aware（以后）**：iOS 26 起对第三方应用开放了 Wi-Fi Aware（NAN）框架，可以和支持 Wi-Fi Aware 的 Android 设备直连，
   但要单独申请能力，Windows 没有对应的 API。值得做成 iPhone ↔ Android 的直连后端，列为后续工作。
4. **Apple 设备之间（以后）**：Network.framework 的 peer-to-peer（AWDL）可以让 iPhone、iPad、Mac 在没有共同 Wi-Fi 时直连，
   只限 Apple 设备之间，需要另写一个传输后端。

## 5. 加密

iOS 版不另做加密，直接用 `freedrop-core` / `freedrop-net` 的实现（QUIC/TLS 1.3 + 设备长期密钥，crypto 会话正在改成全链路双向加密和相互认证）。
iOS 上需要 crypto 会话注意的地方：

- **不能收发原始组播/广播**：任何依赖自定义组播包或端口 25353 单播补发的握手/公告设计，iOS 都参与不了。要让 iPhone 参与，
  信息必须放在 DNS-SD 记录（TXT，单条 ≤ 255 字节，整条记录建议 ≤ 1300 字节）里，或者走 QUIC 连接。
  TXT 键请继续放在 `mdns.rs` 的 `txt_properties` / `parse_identity` 里，`dnssd.rs` 会自动用同样的键。
- **蓝牙广播里放不了数据**：iOS 只能广播服务 UUID，所以如果加密方案要在广播负载里放东西（比如绑定密钥的标签），iPhone 发不出来；
  iPhone 能做的是 GATT 读写（每次连接一写一读）。
- **身份密钥存放**：现在和 macOS 一样是数据目录里的文件（App 沙盒内，iOS 的数据保护默认“首次解锁后可用”）。签名构建的 bundle ID 固定，
  可以改放钥匙串；Secure Enclave 只支持 P-256，不能直接保存 Ed25519/X25519 私钥，只能用 SE 里的 P-256 密钥包一层。
  如果密钥文件格式加了平台方案号，iOS 需要一个“文件（明文 + 沙盒）”或“钥匙串”方案。
- **App 随时会被挂起**：握手要能在连接中途断开后安全地重来；不要依赖长时间保持的会话状态。
- `ring` 在 iOS 上能编译（CI 的 iOS 构建覆盖）。
- crypto 会话的协议版本 2（分支 `claude/e2e-crypto-722ea5`：签名的引见、绑定的敲门令牌、QUIC 双方 Ed25519 证书）全在 Rust 核心里，
  iOS 直接用同一份 quinn + rustls，不经过 Security 框架（SecKey 不支持 Ed25519），Swift 一侧没有任何加密代码。
  合并后 iOS 自动跟上，不需要额外改动；需要重新跑一次 iOS 的 CI 构建确认依赖能编译。

## 6. 主要文件

| 文件 | 内容 |
|------|------|
| `crates/freedrop-net/src/dnssd.rs` | 系统 DNS-SD 发现后端（iOS 用；macOS 上有真实 mDNSResponder 的测试） |
| `crates/freedrop-core/src/model.rs` | `DeviceKind::Ios`（`"ios"`，蓝牙广播里类型字节 5） |
| `apps/desktop/src-tauri/src/ios.rs` | Rust ↔ Swift 桥、剪贴板、后台任务和通知、直连加入 |
| `apps/desktop/src-tauri/gen/apple/Sources/freedrop-desktop/IosHost.swift` | UIKit 那一半：通知、后台任务、剪贴板、“文件”、热点加入、分享交接 |
| `apps/desktop/src-tauri/gen/apple/ShareExtension/` | 分享扩展 |
| `.github/workflows/apple.yml` | iOS 的 clippy、模拟器构建并启动截图、未签名设备包 |

## 7. 构建

### 7.1 CI（不需要 Apple 账号）

`.github/workflows/apple.yml`（推送 `claude/apple-platforms-*`、改动 `apps/`、`crates/` 的 PR、或手动运行）：

1. 对 iOS 目标跑 clippy（`-D warnings`）；
2. 用 XcodeGen 从 `project.yml` 重新生成 Xcode 工程（结果在 artifact `ios-gen-apple`）；
3. `pnpm tauri ios build --target aarch64-sim --debug --no-sign`：模拟器包；
4. 检查分享扩展已嵌进 App、Info.plist 里有 `_freedrop._udp`；在 iPhone 模拟器上安装、启动，40 秒后截图、确认进程还活着，
   并保存系统日志（`oslog.txt`，核心启动时会写 `freedrop: clipboard Running backend=Some("ios")`）；再在 iPad 模拟器上截一张；
   截图和日志在 artifact `ios-simulator-run`；
5. `pnpm tauri ios build --no-sign`：未签名的设备包 `FreeDrop-ios-unsigned`（`.ipa`）。**未签名的包装不到真机上**，要用自己的证书重签。

### 7.2 在 Mac 上本地构建

```sh
cd apps/desktop
pnpm install
pnpm tauri ios dev                 # 在模拟器里跑（选一台模拟器）
pnpm tauri ios dev --open          # 打开 Xcode，可以选真机（需要在 Xcode 里登录 Apple ID 并选 Team）
pnpm tauri ios build --target aarch64-sim --debug --no-sign
```

需要 Xcode（含 iOS 平台和模拟器）、XcodeGen（`brew install xcodegen`，用户级安装，不需要 sudo）、Rust 的 `aarch64-apple-ios` 和
`aarch64-apple-ios-sim` 目标、Node 22 和 pnpm。

## 8. 签名与分发（需要 Apple 开发者账号，由账号持有人操作）

这一部分我没有做、也没有碰任何证书和密钥。工作流里还没有签名步骤；secrets 配好之后再加“签名构建 → TestFlight”的任务。

### 8.1 在 developer.apple.com 一次性准备

1. Identifiers 里注册两个 App ID：`app.freedrop.ios`（App）和 `app.freedrop.ios.share`（分享扩展）。
2. 注册 App Group：`group.app.freedrop.ios`，并在两个 App ID 上勾选 **App Groups** 并选中它。
3. 在 `app.freedrop.ios` 上勾选 **Hotspot Configuration**（直连加入对方网络用）。
4. 不需要申请 Multicast Networking（发现走系统 DNS-SD）。
5. 要上 TestFlight / App Store 的话，在 App Store Connect 里新建 App，bundle ID 选 `app.freedrop.ios`。

### 8.2 GitHub Secrets 清单

| Name | 内容 | 必需 |
|------|------|------|
| `APPLE_DEVELOPMENT_TEAM` | 团队 ID（10 位，developer.apple.com 右上角 Membership 里） | 是 |
| `IOS_CERTIFICATE` | **Apple Distribution** 证书导出的 `.p12` 的 base64（和 macOS 用的 Developer ID 证书不是同一张；导出方法同 `docs/MACOS.md` 8.3） | 是 |
| `IOS_CERTIFICATE_PASSWORD` | 上面 `.p12` 的导出密码 | 是 |
| `APPLE_API_ISSUER` | App Store Connect API 的 Issuer ID（与 macOS 公证共用） | 是 |
| `APPLE_API_KEY` | API 密钥 ID（与 macOS 共用） | 是 |
| `APPLE_API_PRIVATE_KEY` | `.p8` 全文（与 macOS 共用）。**这把密钥的角色要是 App Manager 或 Admin**：自动生成描述文件、上传 TestFlight 需要；macOS 公证用的 Developer 角色不够 | 是 |
| `IOS_PROVISIONING_PROFILE` / `IOS_SHARE_PROVISIONING_PROFILE` | 两个 App ID 的 App Store（或 Ad Hoc）描述文件 `.mobileprovision` 的 base64 | 否：有上面的 API 密钥时由 Xcode 自动生成；不想给 API 密钥 App Manager 权限时才手工提供 |

Ad Hoc 分发（不经 TestFlight 直接装到自己的设备）还需要在 Devices 里登记设备的 UDID。

## 9. 真机测试（等安排）

需要用户配合的事：

1. **Apple 开发者账号**（个人或公司账号，每年付费）：免费 Apple ID 也能用 Xcode 把开发版装到自己的 iPhone 上（7 天有效），
   但免费账号**没有 App Groups 和 Hotspot Configuration**，分享扩展和直连加入测不了。
2. **在 Mac 上第一次登录 Xcode 并信任设备**：Xcode › Settings › Accounts 登录 Apple ID；iPhone 用线连 Mac，iPhone 上点“信任这台电脑”，
   并在“设置 › 隐私与安全性 › 开发者模式”打开开发者模式（会重启手机）。这几步都要人在设备前操作，我通过 ssh 做不了，也不需要 sudo。
3. **Mac 上的工具**：确认已装 Xcode（含 iOS 平台）；XcodeGen、Rust、Node/pnpm 可以装在用户目录（Homebrew 如已有则 `brew install xcodegen` 不需要 sudo）。
   我可以通过 ssh 检查和安装用户级工具，但不改系统设置。
4. **一台 iPhone 和/或 iPad**，与 Windows 电脑、Android 手机连同一个 Wi-Fi。
5. 第一次打开 FreeDrop 时点“允许”本地网络、通知；测蓝牙时允许蓝牙。

测试步骤（装好开发版后）：

1. 启动，看到“附近”；iPhone 和 Windows / Android / Mac 在几秒内互相出现（Windows 端第一次可能弹防火墙）。
2. Windows → iPhone 发几张图和一个大文件；在“文件 › 我的 iPhone › FreeDrop”里核对；历史里点“显示”应打开这个文件夹。
3. iPhone → Windows：从 FreeDrop 里选“文件”和“照片”发送。
4. 配对（两个方向各一次），之后共享剪贴板：Windows 复制文字 → iPhone 上（FreeDrop 在前台）→ 去备忘录粘贴；iPhone 复制文字 → 切回 FreeDrop
   （会问“允许粘贴”）→ Windows 粘贴。
5. 分享扩展：在“照片”里选两张图 → 分享 → FreeDrop → 点通知或手动打开 FreeDrop → 点设备发送。
6. 后台：开始发一个大文件后切到别的 App，30 秒内回来看是否还在传；FreeDrop 在后台时别的设备应看不到它，切回来后几秒内重新出现。
7. iPad：横竖屏、分屏 1/3 和 1/2，看布局是否正确切换。
8. 蓝牙（可选）：打开“蓝牙发现”，看 iPhone 能否看到 Windows / Android；预期别的设备看不到 iPhone（3.3）。
9. 直连（可选，要签名包）：iPhone 和 Windows 不在同一网络、蓝牙互相看得到，iPhone 发给 Windows，看 iPhone 是否提示加入 Windows 建的网络并完成传输。

## 10. 已知限制与后续

- 未在真机上跑过；模拟器只验证了启动（见 CI 截图）。模拟器的网络和真机不同，发现/传输以真机为准。
- 收文件必须前台（第 3.2 节）。
- Windows / Android 通过蓝牙看不到 iPhone，需要扫描端支持“只有服务 UUID 的广播”（3.3）。
- iPad 显示为 `ios` 类型，不单独区分。
- 本机复制的图片不发送；收到的图片不自动入相册。
- 后续：签名和 TestFlight 工作流（secrets 到位后）、Wi-Fi Aware 直连、Apple 设备间 AWDL 直连、身份密钥改存钥匙串。
