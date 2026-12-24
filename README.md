<p align="center">
  <img src="docs/images/icon.png" width="96" alt="FreeDrop 图标">
</p>

<h1 align="center">FreeDrop</h1>

<p align="center">
  在 Windows、Linux、Android 之间像 AirDrop 一样收发文件，并在自己的设备之间共享剪贴板。<br>
  同一局域网内互相发现、直连传输，不经过任何服务器，也不需要账号。
</p>

<p align="center">
  <a href="https://github.com/Ry3nZhao/FreeDrop/actions/workflows/ci.yml"><img src="https://github.com/Ry3nZhao/FreeDrop/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="#许可证"><img src="https://img.shields.io/badge/license-GPL--3.0--only-blue" alt="License: GPL-3.0-only"></a>
</p>

<p align="center"><b>中文</b> · <a href="README.en.md">English</a></p>

<p align="center">
  <img src="docs/images/desktop-nearby.png" width="270" alt="桌面端：附近的设备">
  &nbsp;
  <img src="docs/images/desktop-nearby-dark.png" width="270" alt="桌面端：深色外观">
  &nbsp;
  <img src="docs/images/android-nearby.png" width="250" alt="Android：从其他应用分享进来后选择设备">
</p>

<p align="center"><sub>左、中：桌面端的“附近”页（浅色 / 深色）。右：Android 上从别的应用分享两个文件进来，点一台设备即发送。<br>截图来自界面的演示模式，设备是假数据。</sub></p>

## 它能做什么

- **发文件、文件夹和文本**：把文件拖到设备头像上（桌面），或从任意应用的分享菜单进来再点设备（Android）。
- **“我的设备”**：两台设备用六位码配对一次，之后互相传输不再询问，并且共享剪贴板。
- **共享剪贴板**：这台复制，那台直接粘贴。支持文本和图片，带“不要同步”标记的内容（密码管理器复制的密码）不会同步。
- **三档可见性**：接收关闭、仅我的设备、所有人（10 分钟后自动收回）。没配对之前，默认谁也看不到你。
- **陌生设备要确认**：不是“我的设备”发来的东西，接受之前不会落盘。
- **端到端直连**：QUIC + TLS 1.3，设备身份是自己生成的密钥；传完做整体校验。
- **检查更新**：第一次启动时问你要不要自动检查。同意后每天最多一次访问 github.com 读取公开的版本信息，不上传任何数据；新版本的安装包要通过签名校验才会安装。随时可以在设置里关掉。“反馈问题”只是在浏览器里打开一个预填好的 GitHub issue 页面，提不提交由你决定。

<p align="center">
  <img src="docs/images/desktop-devices.png" width="270" alt="我的设备">
  &nbsp;
  <img src="docs/images/desktop-history.png" width="270" alt="传输记录">
</p>

<p align="center"><sub>“我的设备”和传输记录。</sub></p>

## 工作方式

```mermaid
flowchart LR
  subgraph A["设备 A"]
    UIA["界面<br>Tauri 2 + Vue 3"] --> CoreA["freedrop-core<br>身份 · 配对 · 传输状态机"]
  end
  subgraph B["设备 B"]
    CoreB["freedrop-core"] --> UIB["界面 / 命令行"]
  end
  CoreA -. "发现：mDNS（局域网）<br>蓝牙 LE 广播（可选）" .- CoreB
  CoreA == "传输：QUIC / TLS 1.3 直连" ==> CoreB
```

发现和传输都是可替换的后端（`Discovery` / `Transport` 接口），核心库不依赖任何界面或网络库。
协议是自研的，说明见 [docs/PROTOCOL.md](docs/PROTOCOL.md)。与 AirDrop、LocalSend、Quick Share 等其他厂商协议互通的模块是实验性的，见下文“未经测试 / 实验性”。

## 各平台状态

| 平台 | 形态 | 状态 |
|------|------|------|
| Windows | 桌面应用、命令行 | 已在真机上验证 |
| Android | 应用（与桌面端同一份代码） | 已在小米 15S Pro（HyperOS）上验证；其他机型未测，注意事项见 [docs/ANDROID.md](docs/ANDROID.md) |
| Linux | 命令行；桌面应用 | 命令行和剪贴板后端（X11、Wayland data-control）、蓝牙发现（BlueZ）已实现；桌面应用和蓝牙尚未真机验证 |
| iOS、iPadOS | 应用（与桌面端同一份代码） | 只在 CI 和模拟器上跑过，见下文“未经测试 / 实验性”和 [docs/IOS.md](docs/IOS.md) |
| macOS | 桌面应用、命令行 | 已实现（剪贴板、蓝牙发现），只经过 CI 编译，真机待测；安装和首次打开见 [docs/MACOS.md](docs/MACOS.md) |

Windows 电脑与 Android 手机之间实测过：互相发现、双向传文件、配对、双向剪贴板（文本）、手机熄屏时接收。

## 快速开始

桌面应用（需要 Rust、Node.js 和 pnpm）：

```powershell
cd apps/desktop
pnpm install
cargo tauri dev
```

只想看界面，不需要 Rust：`pnpm dev` 后打开 `http://127.0.0.1:1420`，界面跑在演示数据上。
Android 的构建方法见 [apps/desktop/README.md](apps/desktop/README.md) 和 [docs/ANDROID.md](docs/ANDROID.md)。
没有界面的命令行工具见下文。

## 目录

```
crates/
  freedrop-core/   设备身份、配对与“我的设备”组、协议消息、传输状态机、可见性、
                   Discovery / Transport 接口、对外门面 Node 和事件流（不依赖任何界面或网络库）
  freedrop-net/    S1 的两个后端：mDNS 发现、QUIC 传输
  freedrop-clipboard/  各平台的系统剪贴板（Windows、X11、Wayland data-control、Android 的逻辑部分）和测试用的文件版假剪贴板
  freedrop-ble/    蓝牙 LE 发现后端（Windows、Linux、Android；默认关闭，设置里可开）
  freedrop-cli/    命令行工具 freedrop，用来不带界面地调通协议
docs/PROTOCOL.md   协议说明
docs/ANDROID.md    Android 端说明
apps/desktop/      界面与应用外壳（Tauri 2 + Vue 3）：桌面端和 Android 端，另行构建
```

`freedrop-core` 的门面与界面约定的接口一一对应：

| 约定 | `freedrop_core::Node` |
|------|-----------------------|
| `get_self` / `list_devices` / `list_my_devices` | 同名方法 |
| `send_files(device_id, paths)` / `send_text(device_id, text)` | 同名方法，返回 `TransferId`；没有路径的文件（Android 的内容 URI）用 `send_open_files(device_id, Vec<SendFile>)` 按已打开的句柄发送 |
| `respond_incoming(transfer_id, accept)` / `cancel_transfer(transfer_id)` | 同名方法 |
| `get_visibility` / `set_visibility` | 同名方法，`VisibilityState { mode, everyone_until }` |
| `pairing_start() -> code` / `pairing_join(code)` / `pairing_cancel` | 同名方法 |
| `remove_device(device_id)` | 同名方法（传入本机 ID 即退出设备组） |
| `get_settings` / `set_settings` | 同名方法，`Settings { device_name, download_dir, clipboard_sync }` |
| 事件 `devices_changed` / `transfer_updated` / `incoming_request` / `pairing_state` | `Node::subscribe()` 得到的 `Event`，另有 `visibility_changed` |
| 剪贴板：启动 / 停止 / 状态 | `clipboard_start(backend)`、`clipboard_stop()`、`clipboard_status()`；开关是 `Settings.clipboard_sync`；大小上限和有效期用 `get_clipboard_config` / `set_clipboard_config` |

所有数据类型都能直接序列化成 JSON（`snake_case`），字段与约定一致，例如
`Device { id, name, kind, trust, online }`、
`Transfer { id, direction, peer_id, items, state, bytes_done, bytes_total, ... }`。

接入方式（界面进程里）：

```rust
let node = freedrop_net::start_node(ProfileConfig::default(), NetConfig::default()).await?;
let mut events = node.subscribe();          // -> Event
let devices = node.list_devices();          // -> Vec<Device>

// 共享剪贴板：接上系统剪贴板；本机不支持时状态里会写明原因
let status = freedrop_clipboard::start_system_clipboard(&node);
// status.state: "running" | "unsupported" | "stopped"，另有 backend、reason、last_sync_at、enabled
```

## 构建

需要 Rust 1.89 或更新的稳定版；Windows 上需要 MSVC 生成工具，Linux 上需要 C 编译器（`ring` 和 `blake3` 用到）。

```
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release -p freedrop-cli      # 得到 target/release/freedrop(.exe)
```

## 命令行工具

```
freedrop [--data-dir DIR] [--port PORT] [--name NAME] [--download-dir DIR] [-v] <命令>

  id                          显示本机身份（设备 ID、名字、目录）
  devices [--wait 秒]         列出发现到的设备
  send <设备> <路径>...       发送文件/文件夹；退出码 0 完成，2 被拒绝，3 已取消，1 失败
  send-text <设备> <文本>     发送文本
  run [--accept ask|all|none] [--visibility off|mine|everyone]
      [--clipboard auto|windows|x11|wayland|file:DIR|off]
      [--clipboard-max-bytes N] [--clipboard-ttl 秒]
                              常驻在线：接收，并从标准输入读命令（别名 receive）；
                              带 --clipboard 时同时与“我的设备”共享剪贴板
  pair start | pair join <码> 显示配对码 / 输入对方的配对码
  visibility [off|mine|everyone]
  my-devices                  列出“我的设备”
  remove <设备>|self          移除一台“我的设备” / 让本机退出
  settings [--set-name N] [--set-download-dir D] [--clipboard on|off]
```

- `<设备>` 可以写设备名（不区分大小写）、完整设备 ID，或 ID 的前 4 位以上前缀。
- `--data-dir` 决定用哪一份身份和配对状态，默认在系统的应用数据目录；同一个数据目录同时只能被一个实例使用。
- `--name`、`--download-dir` 会写入该数据目录的设置。
- 设备身份密钥 `identity.key` 在 Windows 上用 DPAPI 按当前用户加密，复制到别的用户或别的电脑上无法使用；
  Linux、macOS 和 Android 上不加密、依赖文件权限。早期版本写下的明文 `identity.key` 会在启动时自动改写成新格式，
  身份和配对都保留。其他读不出来的情况（文件损坏、换了 Windows 用户或电脑）FreeDrop 会报错而不会换一个新身份，
  删掉该文件后重新配对即可。
- `run` 里可用的命令：`y`/`n`（答复最早的请求）、`devices`、`send`、`text`、`cancel`、`resend`（重发失败的传输）、`transfers`、
  `pair`、`join <码>`、`unpair`、`my`、`remove`、`visibility`、`clipboard [on|off]`、`id`、`quit`。带空格的路径用双引号括起来。
- 来自“我的设备”的传输总是自动接受；`--accept` 只决定如何处理其他设备的请求。
- 新装的设备默认可见性是 `mine`：没配对之前谁也看不到它。要给陌生设备发东西，接收方先切到 `everyone`
  （10 分钟后自动回到 `mine`）。

### 在一台机器上起两个实例互测

开两个终端，分别用不同的数据目录、下载目录和端口。下面以 PowerShell 为例（Linux 下把路径换一下即可）。

终端 A：

```powershell
target\release\freedrop.exe --data-dir $env:TEMP\fd\a --download-dir $env:TEMP\fd\a-dl --name Alpha --port 47001 run --visibility everyone
```

终端 B：

```powershell
target\release\freedrop.exe --data-dir $env:TEMP\fd\b --download-dir $env:TEMP\fd\b-dl --name Beta --port 47002 run --visibility everyone
```

几秒内两边都会打印 `[devices] nearby: ...`。然后可以依次试：

1. **陌生设备需要确认**：在 B 里输入 `send Alpha C:\path\to\file`，A 会出现 `[request ...] Beta (stranger) wants to send: ...`，
   输入 `y` 接受或 `n` 拒绝。接受前 A 的下载目录里不会出现任何内容。
2. **配对**：在 A 里输入 `pair`，记下六位码；在 B 里输入 `join 123456`。输错会得到 `the code does not match`，
   连续错 3 次这个码作废。成功后两边互相显示为 `[mine]`。
3. **“我的设备”自动接收**：配对后再 `send`，对方不再询问。
4. **`mine` 可见性**：两边都输入 `visibility mine`。它们仍然互相可见；
   这时用第三个数据目录运行 `freedrop --data-dir $env:TEMP\fd\c devices`，看不到 Alpha 和 Beta。
5. **文件夹与大文件**：`send Alpha C:\some\folder`、`send Alpha C:\big.iso`，
   完成后用 `Get-FileHash`（或 `sha256sum`）对比源和接收到的文件。
6. **移除**：`remove Beta`；或在 Beta 上 `remove self` 退出。
7. **断点续传**：发一个大文件，传到一半时在接收方输入 `quit`（或直接关掉终端）；重新启动接收方后，
   发送方用 `resend <传输>`（或再 `send` 一次同样的文件）。完成时会打印 `continued after ... from an earlier attempt`。

不想交互时，可以把 A 换成 `run --accept all`，B 用一次性的 `send` / `pair join` 命令并检查退出码。

### 共享剪贴板

只在已配对的“我的设备”之间生效：这台复制，那台直接粘贴；内容在对方粘贴时才传过去，约两分钟后失效，
失效后对方的剪贴板恢复成它原来的内容。支持纯文本和图片（PNG），默认上限 16 MiB。
带有“不要记录/不要同步”标记的内容（密码管理器复制的密码）不会同步。

```powershell
target\release\freedrop.exe --data-dir $env:TEMP\fd\a --port 47001 run --clipboard auto
```

`--clipboard` 的取值：

| 值 | 含义 |
|----|------|
| `auto` | 系统剪贴板：Windows；Linux 的 Wayland 会话用 data-control 协议，X11 会话用 `CLIPBOARD` 选择区 |
| `windows` / `x11` / `wayland` | 指定后端 |
| `file:DIR` | 用一个目录充当剪贴板，便于脚本测试（见下） |
| `off`（默认） | 命令行工具默认不碰剪贴板 |

启动时和 `clipboard` 命令会打印状态。Wayland 合成器不支持 `ext-data-control-v1` / `wlr-data-control`（例如 GNOME）时，
状态会明确写出“不支持”及原因，节点其余功能照常。

用文件版假剪贴板测试（另一端可以是真实剪贴板）：

```
DIR/copy/text.txt     写入或替换 = “复制”文本（UTF-8）
DIR/copy/image.png    写入或替换 = “复制”图片
DIR/copy/sensitive    存在时，复制被标记为私密（不同步）
DIR/offer.json        其他设备的内容正在被“提供”时存在（此时还没有取回任何数据）
DIR/paste             创建它 = “粘贴”：此刻才去取内容，结果写到 DIR/pasted/
DIR/pasted/text.txt、image.png、done（最后写入）
DIR/log.txt           带毫秒时间戳的事件记录
```

实测步骤示例（A 用真实剪贴板，B 用目录，两者已配对）：在 A 上复制一段文字，B 的目录里出现 `offer.json`，
但 `pasted/` 为空；在 B 上 `New-Item DIR\paste`，`pasted\text.txt` 才出现，A 的日志（加 `-v`）此刻才打印取回记录。
反过来，往 `DIR\copy\text.txt` 写入内容后，在 A 上按 Ctrl+V 粘贴即可得到；A 的日志会打印是哪个程序触发了取回。

在 Windows 上“按需取回”依赖延迟渲染：会主动读取剪贴板的程序（第三方剪贴板管理器、远程桌面或 WSLg 的剪贴板重定向）
会让内容在粘贴前就被取回——功能不受影响，只是不再按需；日志里能看到是哪个程序。

会改写真实系统剪贴板的测试默认不跑，需要时显式执行：

```
cargo test -p freedrop-clipboard --test windows -- --ignored --nocapture        # Windows 后端：延迟渲染、恢复、私密标记
cargo test -p freedrop-clipboard --test windows_sync -- --ignored --nocapture   # 真实 Windows 剪贴板 <-> 已配对节点
cargo test -p freedrop-clipboard --test x11                                     # X11 后端（需要 DISPLAY，没有时自动跳过）
```

### Windows 防火墙

第一次运行时 Windows 会弹出防火墙提示（程序要监听 UDP：mDNS 的 5353 端口、单播补发的 25353 端口和 QUIC 端口）。
同一台机器上的两个实例互测不受防火墙影响；要和**其他机器**互通，需要在弹窗里允许访问
（或由管理员为 `freedrop.exe` 添加入站 UDP 允许规则）。FreeDrop 自己不会修改防火墙。

## 未经测试 / 实验性

下面这些功能的代码已经在 master 上，但还没有在真机上完整验证，有的还缺前提条件，暂时用不了。
每一项写了测到了哪一步、还缺什么；细节见各自的文档。

| 功能 | 测到哪一步 | 还缺什么 |
|------|-----------|---------|
| 原生 AirDrop（Windows、Linux；[docs/AIRDROP.md](docs/AIRDROP.md)） | 协议层、服务、网卡程序和安装脚本只在 CI 上构建过 | 没在真网卡上跑过。需要受支持的网卡，开发机的高通 WCN7850 不支持；网卡驱动包没有签名，安装程序用哪种证书方案还没定 |
| LocalSend（[docs/INTEROP.md](docs/INTEROP.md) 6.1） | 回环测试（双向、文件夹、文本、拒绝、取消等），也在真实 `Node` 里测过 | 没和官方 LocalSend 客户端测过 |
| Google Quick Share，局域网（INTEROP 6.2） | 回环测试，也在真实 `Node` 里测过 | 没测过真设备。电脑用蓝牙叫醒手机还没做，只能发给正打开着 Quick Share 的手机 |
| OPPO 等互传联盟 MTA（INTEROP 6.4） | 协议层用模拟的无线层测过；Windows 无线层只编译过，没运行过 | 没测过真手机。Windows 发不了蓝牙扫描响应，电脑可能不会出现在手机的接收方列表里；Linux、Android 没做 |
| 小米互传，含同账号模式（INTEROP 6.3） | 扫码登录只对本地模拟的小米服务器测过；传输只和模拟手机测过 | 没用真小米账号和真手机测过 |
| 华为分享 | 只有设计（INTEROP 6.5） | 还没做 |
| iOS、iPadOS（[docs/IOS.md](docs/IOS.md)） | 只在 CI 上构建过；iOS 模拟器（iPhone、iPad）能启动并显示界面 | 没在真机上跑过；没有 Apple 开发者账号的签名配置，装不到真机。iOS 上暂时没有应用内更新、打开网页链接和其他厂商的协议 |
| macOS（[docs/MACOS.md](docs/MACOS.md)） | 命令行在 Mac 上实测过发现和双向传文件；桌面应用在 Mac 上启动过 | 安装包没有公证；蓝牙发现没实测 |
| 自动更新（[docs/UPDATER-DESIGN.md](docs/UPDATER-DESIGN.md)） | 单元测试（验签、清单、选包）、界面演示 | 更新签名密钥还没生成（`tauri.conf.json` 里的公钥为空），所以目前用不了；CI 的签名和发布流程没跑过；Android 签名密钥轮换后的覆盖安装没验证；Linux deb 的应用内安装没测；macOS 暂不自动安装，只提示去下载 |
| 全链路加密，协议 v2（[docs/SECURITY-TRANSPORT.md](docs/SECURITY-TRANSPORT.md)） | 自动测试 | 蓝牙引见和 Wi-Fi 直连交接没在真机上测过。**默认拒绝旧版（1.1 及更早）的蓝牙握手**，需要时在“设置 → 发现”里允许 |
| 输入法：对标 iOS 键盘的功能（[docs/IME-IOS-PARITY.md](docs/IME-IOS-PARITY.md)） | 单元测试和打字测试 | 还没装到手机上测 |
| 共享剪贴板 | 文本：Windows ↔ Android、Windows ↔ Linux 实测通过 | 图片、2 分钟后恢复原内容、“不要同步”标记，以及 Mac 参与的组合没实测 |
| 无共同网络时的 Wi-Fi 直连 | 已实现，只做过自动化的单元测试 | 没在真机上走完全程 |
| Linux deb 安装包 | CI 构建；AppImage 在真机上跑过 | deb 没在真机上装过 |

## 现状与限制

- 已实现：身份、发现、三档可见性、六位码配对、“我的设备”组（加入、同步、移除）、文件/文件夹/文本传输、
  确认与自动接受、进度、取消、整体校验、路径清洗与防覆盖、断点续传；桌面端共享剪贴板（文本和图片）。
- 断点续传：传输因断网、对方离线或应用退出而中断后，重新发送同一批文件（桌面端在“记录”里点“重新发送”，
  或再拖一次同样的文件）时，接收方已收到的部分不再重传。接收方先核对对方的文件开头是否与自己留下的一致，
  对不上（文件被改过）就整个重传；陌生设备仍要再确认一次。已收到的部分放在下载目录里的隐藏暂存目录，
  校验通过前不会出现在最终位置；没人接着传的暂存最多留 7 天、最多 16 份。用户主动取消、校验失败时立即删除。
  对方是旧版本时照常整个重传。细节见 `docs/PROTOCOL.md` 7.6。
  限制：文本不续传；Android 上分享进来的文件不能在“记录”里一键重发，需要重新分享（同名的同一批文件仍会续传）；
  续传前接收方要把已收到的内容读一遍算校验值，几 GB 时需要几秒到几十秒。尚未在真机上实测。
- Android 端（`apps/desktop` 的 Android 目标）：已在一台真机上验证。系统的省电策略需要设为“无限制”，
  否则熄屏后应用会被冻结而离线；应用不在前台时发现会变慢。详见 `docs/ANDROID.md`。
- 蓝牙 LE 发现有 Windows、Linux（BlueZ）、macOS（CoreBluetooth）和 Android 后端，默认关闭（“设置 → 蓝牙发现”可开），
  只靠蓝牙看到的设备会经蓝牙问到对方的网络地址再连接（已在 Windows 和 Android 真机之间实测；
  Linux 与 Windows 双向、手机 → Linux 已实测，Linux 发现手机这一方向未测（测试笔记本收到的手机信号太弱，见 `docs/PROTOCOL.md` 11.4）；
  macOS 后端尚未真机实测）。
- 无共同网络的直连：两台设备不在同一个网络里时，被问的一方临时建一个 Wi-Fi Direct 网络、发起方加入
  （`docs/PROTOCOL.md` 11.6），需要先打开蓝牙发现。Windows 目前只能建组、不能加入，Linux 和 macOS 没有直连后端，
  所以只有“手机发给 Windows 电脑”和手机之间能走通；尚未在真机上走完全程。
- 图片剪贴板在 Android 与电脑之间尚未实测。
- 支持 IPv4 和 IPv6（双栈），IPv6 目前只在本机回环上测试过，尚未在真实的 IPv6 网络上实测；
  经蓝牙引见只传递 IPv6 的本地范围地址（唯一本地、链路本地），见 `docs/PROTOCOL.md` 第 10 节。
- 设备身份密钥只有 Windows 上是加密保存的（DPAPI）；Linux、macOS 和 Android 上是明文文件，靠文件权限和应用沙箱保护。
  密钥文件格式已固定，早期版本写下的 `identity.key` 会在启动时自动转换，不需要重新配对（见“命令行工具”一节）。
- Linux 上直接运行下载的 AppImage 时，FreeDrop 会在 `~/.local/share` 写入菜单项 `FreeDrop.desktop` 和图标：
  Wayland 下窗口图标要靠它。已经装了 deb 或 rpm 时不写；AppImage 删掉后菜单项自动隐藏，文件需要手动删。
- 设备异常退出后，其他设备可能在一段时间内仍把它显示为在线（mDNS 缓存），向它发送失败后会被剔除。
- 更多安全方面的说明见协议文档的“安全考虑与已知限制”。

## 参与贡献

欢迎 bug 报告、真机测试结果（尤其是其他手机型号和 Linux 桌面）、文档和代码。
开始之前请看 [CONTRIBUTING.md](CONTRIBUTING.md)；安全问题请按 [SECURITY.md](SECURITY.md) 私下报告；
社区交流遵守 [行为准则](CODE_OF_CONDUCT.md)。

## 许可证

以 [GNU 通用公共许可证第 3 版](LICENSE)（GPL-3.0-only）发布。

Android 应用内置的输入法使用[雾凇拼音](https://github.com/iDvel/rime-ice)的词库（GPL-3.0-only），
出处与第三方许可证见 [NOTICE](NOTICE)。
