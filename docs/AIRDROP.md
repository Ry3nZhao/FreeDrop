# 原生 AirDrop 支持：设计

目标：iPhone、iPad、Mac **不装任何东西**，在系统自带的 AirDrop 面板里就能看到 FreeDrop 设备，双向传文件；
FreeDrop 这边也能在雷达上看到附近的 Apple 设备，直接发过去。

本文是总体设计。和其他协议共用的那一层（设备模型、适配器接口、雷达、可见性）见 `docs/EXTERNAL-PROTOCOLS.md`；
开发机网卡的调研见 `docs/WCN7850-FEASIBILITY.md`。

状态（2026-12-24）：协议层、服务、网卡程序的构建和安装脚本已写好，都没有在真卡上跑过（第 10 节）。**开发机现有网卡（高通 WCN7850）跑不了 AWDL，真机联调需要换卡**（第 12 节）。

## 1. AirDrop 怎么工作（简述）

1. **BLE：** 发送方打开分享面板时发 Apple 的 AirDrop BLE 广告，附近“所有人”模式的设备听到后打开 AWDL。
2. **AWDL：** Apple 私有的 Wi‑Fi 直连协议。设备之间同步 16 ms 的时隙，轮流停在信道 6/44/149 上，链路上跑 IPv6（`fe80::`）。
   AirDrop **只走 AWDL**，同一个局域网帮不上忙。
3. **mDNS：** 在 AWDL 链路上广播和浏览 `_airdrop._tcp`。
4. **HTTPS：** 发送方 `POST /Discover`（问名字）、`/Ask`（请求发送，带预览图）、`/Upload`（上传 CPIO 归档，gzip 或 DVZip 压缩）。
   “所有人”模式下接收方用自签证书，身份全是自报；“仅限联系人”要 Apple 签发的证书和记录，本期不做。

所以要实现的是四层：**网卡能在 AWDL 上收发帧 → AWDL 协议栈 → 链路上的 IPv6 网卡 → AirDrop 本身**。最难的是第一层：
普通 Wi‑Fi 驱动不提供“任意信道、按时隙、注入自定义帧”的能力，所以 Windows 上要把网卡从原厂驱动手里接管过来，用用户态驱动来跑。

## 2. 各平台能做到什么

| 平台 | 能不能做 | 怎么做 |
|------|----------|--------|
| **Windows** | 能，**限部分网卡** | 用户态网卡驱动接管内置或 USB 网卡（借鉴 nekodrop / winawdl），见 2.1 |
| **Linux** | 能，**限部分网卡** | 内核驱动支持监听和注入的网卡，用 Owly 的方案（`owly-radio`，MIT），见 2.2 |
| **Android** | 基本做不到 | 见 2.3 |
| **macOS / iOS / iPadOS** | 不需要做 | 系统自带 AirDrop。Mac 上的 FreeDrop 不启用 AirDrop 适配器；iPhone、Mac 直接用自己的 AirDrop 面板和 Windows/Linux 上的 FreeDrop 互传 |

### 2.1 Windows：哪些网卡能用

按 nekodrop `docs/COMPATIBILITY.md`（2026-12 的版本），有真机双向 AirDrop 记录的：

| 厂商 | 网卡 | 同时上网 | 按需接管 | nekodrop 后端 |
|------|------|:--:|:--:|------|
| Intel | AX200、AX201、AX210、AX211（含 SoF、Meteor Lake） | ✅ | ✅ | `iwxradio` |
| Intel | 9560/9462/9461、AX203、AX411 | ✅（已内置，待实测） | ✅ | `iwxradio` |
| Intel | BE200、BE201、BE211（Wi‑Fi 7） | 实验性 | ✅ | `iwxradio` |
| MediaTek | MT7922/RZ616、MT7920、MT7925/RZ717、MT7902 | 只连 5 GHz | ✅ | `mtkradio` / `mtradio` |
| MediaTek | MT7921/RZ608、MT7927/RZ738 | ❌ | ✅ | `mtkradio` / `mtradio` |
| Realtek PCIe | RTL8852CE、RTL8852BE、RTL8822CE、RTL8821CE、RTL8922AE | ❌ | ✅ | `devourer` / `rtw89radio` |
| Realtek USB | RTL8832CU（`2357:0150`）、RTL8821CU、RTL8811CU | ❌ | ✅（WinUSB） | `devourer` |
| 不支持 | 高通全系（含开发机的 WCN7850）、博通、Intel 9260 及更老 | — | — | — |

两种模式：

- **按需接管（第一期只做这个）：** 平时网卡归 Windows 原厂驱动，上网不受影响。要发 AirDrop、或者处于“所有人”模式时有 iPhone 打开分享面板，
  才临时接管网卡；空闲 90 秒（可调）后还给 Windows，Windows 自动连回原来的 Wi‑Fi。**接管期间这块网卡不能上网**（走有线的机器不受影响）。
- **同时上网（第二期）：** 网卡一直由 FreeDrop 接管，用户态驱动同时跑 AWDL 和普通 Wi‑Fi（STA），Windows 经一块虚拟网卡上网。
  要做 WPA2 握手、Wi‑Fi 管理、虚拟网卡桥接、Wi‑Fi 密码导入，工作量和风险都大，等第一期稳定后再做，只对表里“同时上网 ✅”的卡开放。

### 2.2 Linux：哪些网卡能用

Linux 不用接管网卡，内核驱动只要支持监听接口和帧注入就行。按 Owly README 的表（2026-12）：

| 状态 | 网卡（内核驱动） |
|------|------------------|
| ✅ 共享（Wi‑Fi 不断） | MediaTek MT7925（`mt7925e`）；Realtek RTL8851BE、RTL8852AE、RTL8852BE、RTL8852CE（`rtw89`）；Atheros AR9287、AR9271（`ath9k`/`ath9k_htc`） |
| ✅ 独占（期间断 Wi‑Fi） | Intel 9260、9560、AX200、AX201、AX210、AX211（`51f0` 可并发）、BE200、Panther Lake BE（`iwlwifi`）；Realtek RTL8822BE、RTL8922AE；USB：RTL8188FTV、RTL8852BU、RTL8812BU |
| ⚠️ 需手动打开 | MediaTek MT7921、MT7922（独占可用，共享失败） |
| ❌ 不行 | 高通 WCN6855、**WCN7850**；MediaTek MT7927；Realtek RTL8821CE、RTL8821AU；Intel AC 7265/3168/8260/8265 |

Linux 上的实现见第 4.3 节。

### 2.3 Android：为什么做不到

- AirDrop 只走 AWDL。Android 的公开接口（包括 Wi‑Fi Aware/NAN、Wi‑Fi Direct）都不是 AWDL，不能按 AWDL 的时隙换信道，也不能注入自定义 802.11 帧。
- 手机的 Wi‑Fi 芯片（高通、联发科、博通）固件闭源，大多数不支持监听加注入；即使 root，也没有类似 PC 上“换驱动”的办法。
  少数打了 Nexmon 补丁的博通芯片设备理论上可以，但覆盖面太小、维护成本太高。
- 只有 BLE 不够：BLE 只能唤醒，数据必须走 AWDL。
- 结论：Android 不做原生 AirDrop。Android 用户和苹果设备之间，可以经 Windows/Linux 上的 FreeDrop 中转，或者用其他协议（见 `EXTERNAL-PROTOCOLS.md`）。

## 3. 代码从哪里来（许可证）

用户已定：网卡后端保留 GPL-2.0，做成独立进程；AWDL 和 AirDrop 优先用授权更宽的原始上游；FreeDrop 主程序保持 GPL-3.0-only。

| 部分 | 选用 | 上游 | 许可 | 放在哪 |
|------|------|------|------|--------|
| 寄存器代理驱动（UMDF 2） | winawdl `driver/regproxy` | raph559/winawdl | **MIT** | 独立驱动包 |
| 网卡后端（用户态驱动） | nekodrop 的 `iwxradio`、`mtradio`、`mtkradio`、`rtw89radio`；winawdl 的 `radio/` + devourer | zheznanohana/nekodrop、raph559/winawdl、raph559/devourer | **GPL-2.0** | 独立进程 `freedrop-radio-*.exe` |
| 网卡进程 ↔ AWDL 的管道协议 | winawdl `radio_link.h` v3（nekodrop 沿用同一份） | raph559/winawdl | **MIT** | 用 Rust 重写为 `crates/freedrop-radio-link` |
| AWDL 协议栈 | **Owly 的 `owly-awdl`**（Rust，sans-IO，`no_std`） | t4t5/owly | **MIT** | 链接进 `freedrop-airdropd` |
| AirDrop 协议 | **Owly 的 `owly-airdrop`**（Rust，sans-IO 核心 + tokio/rustls 驱动） | t4t5/owly | **MIT** | 链接进 FreeDrop（AirDrop 适配器） |
| Linux 网卡层 | Owly 的 `owly-radio`（nl80211 监听接口 + TAP） | t4t5/owly | **MIT** | 链接进 Linux 版 `freedrop-airdropd` |
| 协议参考 | seemoo-lab/opendrop、seemoo-lab/owl | — | GPL-3.0 | 只参考，不复制 |
| 虚拟网卡 | Wintun | wintun.net | Wintun 预编译许可 | `wintun.dll`，WireGuard 签名 |
| 固件 | linux-firmware（iwlwifi、mt76、rtw89） | — | 各厂商再分发许可 | 安装时按网卡下载，校验 SHA-256 |

为什么 AWDL 选 `owly-awdl` 而不是 winawdl 的 `awdld`（OWL）：

- `owly-awdl` 是 Rust、MIT、不做 I/O，可以直接链接、直接单测，Windows 和 Linux 共用一份。
- `awdld` 是 GPL-3.0-or-later 的 GNU C，要 MinGW GCC 单独编译；nekodrop 给它加的高吞吐补丁是 nekodrop 自己写的 GPL-2.0-only 代码，
  和 GPL-3.0 的 `awdld` 合在一起本身就有许可证冲突，我们不能拿。
- 退路：两者都在 `radio_link` 管道的另一侧。万一 `owly-awdl` 在 Windows 上时序不达标，可以原样换成 winawdl 的 `awdld` 独立进程，网卡后端不用改。

为什么 AirDrop 选 `owly-airdrop`：winawdl 的 AirDrop 引擎（MIT）是 Python，进不了 Rust 程序；nekodrop 的 Rust 引擎是 GPL-2.0-only。
`owly-airdrop` 是 MIT 的 Rust 实现，已有回环测试、抓包向量和模糊测试。

每一份引入的代码都在 `NOTICE` 和 `licenses/` 里写明出处、提交号和许可全文（第 11 节）。

## 4. 进程架构

### 4.1 Windows

```
用户会话                                         系统服务（LocalSystem）
┌──────────────────────────────┐   控制管道（JSON Lines）   ┌────────────────────────────────────┐
│ FreeDrop（GPL-3.0-only）      │ ◄───────────────────────► │ freedrop-airdropd（GPL-3.0-only）    │
│  核心 Node                    │  \\.\pipe\freedrop-airdropd │  网卡目录、接管/归还、看门狗         │
│  AirDrop 适配器（owly-airdrop）│                            │  AWDL 节点（owly-awdl）              │
│   mDNS + HTTPS，只在 awdl0 上 │                            │  awdl0 虚拟网卡（Wintun）            │
│  BLE 唤醒（freedrop-ble）     │                            └──────┬─────────────────────────────┘
└───────────┬──────────────────┘                                   │ radio_link v3（命名管道）
            │ TCP/TLS over IPv6 fe80::%awdl0                        │ Job 对象绑定生命周期
            ▼                                                       ▼
      Windows IPv6 协议栈 ◄──── awdl0（Wintun）◄────────── freedrop-radio-<厂商>.exe（GPL-2.0，独立进程）
                                                                    │ 寄存器读写（IOCTL）+ 用户态 DMA（AWE）
                                                                    ▼
                                                     freedrop_regproxy（UMDF 2 驱动，MIT）→ 网卡
```

- **FreeDrop 主程序**（用户会话）：AirDrop 协议本身。文件内容只在这里经过，落到用户自己的下载目录，权限就是用户自己的。
- **`freedrop-airdropd`**（系统服务，本项目代码 + MIT 依赖）：管网卡，不碰文件内容。它要 SYSTEM 权限，因为换驱动、建虚拟网卡、
  锁定物理内存（`SeLockMemoryPrivilege`，SYSTEM 自带，用户不用去改本地安全策略）都需要。
- **`freedrop-radio-<厂商>.exe`**（GPL-2.0）：由服务启动，放进 Job 对象，服务崩溃时系统自动结束它。只通过 `radio_link` 管道和服务说话。
- **寄存器代理驱动**：只把 BAR 寄存器映射给一个用户态进程，并保存“句柄关闭时重放的停 DMA 序列”，进程被杀时内核也会停掉网卡 DMA。

### 4.2 IPC

**`radio_link` v3**（服务 ↔ 网卡进程，命名管道，小端）：头部 `type:u16, reserved:u16, length:u32`，载荷最长 16 KiB。

| type | 方向 | 载荷 |
|------|------|------|
| 1 HELLO | 网卡 → 服务 | `version:u32, channel:u8, width_mhz:u8, reserved[2]` |
| 2 RX | 网卡 → 服务 | radiotap 头 + 802.11 帧 |
| 3 TX | 服务 → 网卡 | radiotap 头 + 802.11 帧（不含 FCS） |
| 4 SET_CHANNEL | 服务 → 网卡 | 1 字节信道号 |
| 5 SET_BSSID_FILTER | 服务 → 网卡 | 6 字节，只转发第三地址匹配的帧，全零 = 全部 |
| 6 SET_ADDRESS | 服务 → 网卡 | 6 字节，本机 AWDL 地址（网卡据此回 ACK） |

第二期为了吞吐，可以加 nekodrop 那样的共享内存环（4+4 MiB），协议版本升到 4，HELLO 里协商。

**控制管道**（FreeDrop ↔ 服务）：`\\.\pipe\freedrop-airdropd`，每行一个 JSON。管道 ACL：SYSTEM、管理员、交互式登录用户。

| 请求 | 作用 |
|------|------|
| `hello {api: 1}` | 返回服务版本、网卡信息（型号、PCI/USB ID、支持的模式、是否已装驱动包） |
| `acquire {reason, lease_ms}` | 申请使用 AWDL（发送面板打开、或“所有人”模式下被 BLE 唤醒）。按租约计：客户端要定期续约，断开即释放 |
| `release` | 释放租约。所有租约都释放后，过空闲超时就还卡 |
| `set_mode {off｜on_demand}` | 第二期加 `concurrent` |
| `restore_windows_wifi` | 一键还卡（第 7 节） |
| `subscribe` | 推送事件：`radio {state}`（`windows`/`taking`/`up`/`returning`/`error`）、`awdl {interface_index, address}`、`peer_count`、`error {code, message}` |

AirDrop 适配器拿到 `awdl {interface_index}` 后，自己在 `awdl0` 上开 mDNS 和 HTTPS 套接字（IPv6 链路本地地址带 scope id），不经服务中转数据。

协议类型在 `crates/freedrop-airdrop-ctl`，服务和适配器共用。适配器一侧（`freedrop-proto-airdrop` 的 `service` 模块）的约定：

- 一个适配器一条连接：`hello` → `subscribe`（服务回当前的 `radio`，已经接管时紧跟一条 `awdl`，后来连上的客户端也能拿到接口）。
- 需要网卡时（发送面板打开、正在发送、“所有人”可见）`acquire`，租约 45 秒，每 15 秒续一次；不再需要时立刻 `release`。
- 接管失败（`acquire` 返回错误，或网卡进程中途退出）不自动重试：每试一次都要换一次驱动、断一次 Wi‑Fi。设置页显示原因，
  等用户下一次打开发送面板或重新设为可见时再试。
- FreeDrop 设置里关掉 AirDrop（或退出 FreeDrop）时发 `set_mode off`，服务立刻还卡（第 7 节“暂停 AirDrop”）；再打开时如果服务处于 `off`，
  适配器发 `set_mode on_demand`。
- 只认名为 `awdl0` 的接口（Wintun 适配器，创建要管理员权限），管道另一头报的接口号只用来核对：冒充服务的普通进程没法把 AirDrop 引到别的网卡上。
- 连不上服务时每 10 秒重试，所以装好组件后不用重开开关。服务断开时网卡相关的状态全部清掉，雷达上的 AirDrop 设备随之消失。

### 4.3 Linux

```
FreeDrop（用户）── 控制套接字 /run/freedrop/airdropd.sock ── freedrop-airdropd（systemd 服务，CAP_NET_ADMIN + CAP_NET_RAW）
   AirDrop 适配器（owly-airdrop，awdl0 上）                       owly-radio（nl80211 监听接口 + TAP awdl0）+ owly-awdl
```

控制协议和 Windows 相同。按 Owly 的分类，网卡跑“共享”（Wi‑Fi 不断）、“独占”或“并发”模式，`owly-radio` 的 `drivers.toml` 决定。
deb/rpm 包安装服务；不支持的网卡上服务报告 `Unavailable` 后退出。Owly 自己的 `owlyd` 如果已经装了并占着网卡，FreeDrop 检测到后提示，不抢。

### 4.4 AWDL 节点在 Windows 上的时序

`owly-awdl` 的 `Node` 不读时钟、不做 I/O。第一版直接用 owly 自带的驱动（`driver::spawn`）：节点跑在自己的线程和单线程 tokio 运行时上，
不和服务的其他任务抢时间。Windows 默认 15.6 ms 的时钟粒度会错过 16 ms 的时隙（winawdl 的 `ev_win.c` 遇到的是同一个问题），
所以网卡接管期间服务调用 `timeBeginPeriod(1)`，归还时撤销。owly 的驱动每 10 秒记录一次定时器迟到的平均值和最大值；
真卡上如果还是错过时隙，再换成高精度可等待定时器（`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`）自己驱动节点。

## 5. 发现与雷达

- AirDrop 设备经 `EXTERNAL-PROTOCOLS.md` 的接口进入设备列表：`protocol = "airdrop"`，`kind` 按 mDNS/Discover 里的型号判断
  （`iPhone*` → `ios`，`iPad*` → `ipados`，`Mac*` → `macos`），`trust = stranger`，带协议角标。
- **发送方向：** 用户打开发送面板 → 适配器 `set_browsing(true)` → 向服务 `acquire` → 按需接管网卡 → 发 AirDrop BLE 广告唤醒附近设备 →
  在 `awdl0` 上浏览 `_airdrop._tcp` → `POST /Discover` 拿到名字和型号 → 出现在雷达上。面板关闭后释放租约。
- **接收方向：** 只在 FreeDrop“所有人（10 分钟）”期间进行：
  - 按需模式下，FreeDrop 用 BLE 扫描 iPhone 打开分享面板时的 AirDrop 广告，听到就 `acquire`、接管网卡、在 `awdl0` 上广播自己；
    **现状：BLE 唤醒还没做，适配器在“所有人（10 分钟）”期间一直持有接收租约，这段时间网卡一直被接管**；
  - 来件走 `/Ask` → FreeDrop 弹确认框（标明“通过 AirDrop，未经 FreeDrop 验证”）→ 同意后 `/Upload` 流式解包，经宿主的 `IncomingSink` 落盘。
- 雷达底部的协议状态：网卡不支持 → “这张网卡不支持 AirDrop”；未装组件 → “安装 AirDrop 组件”；按需模式空闲 → 不提示，打开发送面板时显示“正在接管网卡…”。

## 6. 安装与驱动签名

### 6.1 nekodrop / winawdl 是怎么做到不开测试签名的

- 寄存器代理是 **UMDF（用户态）驱动**，跑在 `WUDFHost.exe` 里。Windows 的内核态代码签名要求（含安全启动下的微软签名要求）只针对内核驱动，
  UMDF 驱动包只需要目录文件（`.cat`）的签名能链到本机信任的根证书。
- 所以安装程序**在用户自己的电脑上**现场生成一张代码签名证书，加进本机的“受信任的根证书颁发机构”和“受信任的发布者”，
  用 Windows 自带的 `Set-AuthenticodeSignature` 签目录文件和驱动 DLL，然后**立刻删除这张证书的私钥**，以后它什么也签不了。
- 目录文件本身只列哈希、不含签名者，构建机上用 Inf2Cat 生成未签名的 `.cat` 随包发布。
- 原厂驱动的排名比我们高，要用 `UpdateDriverForPlugAndPlayDevices`（带强制标志）把设备换到我们的驱动上。
- winawdl 实测：开着安全启动、Kernel DMA Protection 和 VBS 都能装上并正常工作。开发机的 VBS 和 HVCI 也都开着，同属这种情况。
- 用户态 DMA 用文档化的 AWE 接口 `AllocateUserPhysicalPages2`（`MEM_EXTENDED_PARAMETER_NONPAGED_LARGE`），拿到带物理地址的锁定 2 MiB 块。
  需要 `SeLockMemoryPrivilege`。winawdl 里要用户自己去本地安全策略加；我们由 SYSTEM 服务启动网卡进程，天然有这个权限。

### 6.2 FreeDrop 的做法

- **单独的“AirDrop 组件”安装包**（`FreeDrop-AirDrop-<版本>-x64.msi`），不进主安装包：
  - 大多数用户的网卡用不了，不必装驱动和服务；
  - GPL-2.0 的网卡程序单独分发，和主程序的边界清楚；
  - 设置页“AirDrop”里检测网卡：支持才显示“安装 AirDrop 组件”，下载后校验 SHA-256 再运行。
- **安装时一定会弹 UAC**（一次）。安装程序做这些事，任何一步失败就把已做的撤回：
  1. 检测网卡，不在支持列表里就什么都不改直接退出；
  2. 复制文件到 `C:\Program Files\FreeDrop\airdrop\`（第一版把所有网卡的固件一起打包，以后再按卡下载并校验 SHA-256）；
  3. 生成本机证书、签这张卡要用的驱动包（PCIe：寄存器代理；USB：WinUSB 绑定）、删私钥（细节见 6.3）。
     USB 网卡如果验证了 6.3 的办法 C，这一步对 USB 网卡就可以去掉；
  4. `pnputil /add-driver` 把驱动包放进驱动库，**但不绑定**（按需模式到用的时候才换驱动）；
  5. 安装并启动 `freedrop-airdropd` 服务；
  6. 防火墙：只放行 `awdl0` 上来自 `fe80::/10` 的 AirDrop 端口（TCP 8771 及备用段，沿用 nekodrop 的端口避开 Apple 默认的 8770）和 mDNS。
- 以后日常使用**不再弹 UAC**：接管和归还由服务以 SYSTEM 身份完成。
- 远期：如果项目有了 EV 证书，可以走微软 Partner Center 的认证签名，省掉本机根证书这一步。那时再评估。

### 6.3 本机签名证书：细节和替代办法（供用户决定）

这一节回答“安装器要不要在用户电脑上加一张本机签名证书”。先说结论：

- **选 USB 网卡（推荐的 RTL8832CU）时，很可能根本不需要证书**（见下面替代办法 C），但要在真卡上验证；
- **选 PCIe 网卡时，不加证书就只能走微软认证签名**（替代办法 B），需要以组织名义申请，有费用；
- 加证书的风险范围很小（只能信任安装时签过的那两个文件），但它确实会出现在“本机受信任的根证书”里，用户需要知情。

#### 证书装到哪里

| 存储 | 位置（`certlm.msc` 里看得到） | 为什么要放 |
|------|------|------|
| `Cert:\LocalMachine\Root` | 受信任的根证书颁发机构 | 驱动目录文件（`.cat`）的签名要链到本机信任的根，PnP 才肯装 |
| `Cert:\LocalMachine\TrustedPublisher` | 受信任的发布者 | 不放的话 Windows 装驱动时会弹“是否安装此设备软件”，服务在后台接管网卡时没人点 |
| `Cert:\LocalMachine\My` | 个人 | 只在签名那几秒里存在（带私钥），签完连同私钥一起删掉 |

都是**本机（LocalMachine）存储**，对这台电脑的所有用户生效；不碰任何当前用户存储，也不碰别的电脑。

#### 证书本身

- 安装时用 Windows 自带的 `New-SelfSignedCertificate` 现场生成，每台电脑一张，互不相同；**不随安装包分发任何证书或私钥**。
- 主题：`CN=FreeDrop AirDrop local driver signing`，另带一个随机序号，卸载时按指纹精确删除。
- 用途（EKU）只有“代码签名”（`1.3.6.1.5.5.7.3.3`）；基本约束写明**不是 CA**，所以它不能再签发别的证书，也不能用于 HTTPS 等其他用途。
- 有效期 20 年（不带时间戳签名，证书过期后签名就失效，驱动重装会失败；20 年覆盖硬件寿命）。
- 私钥：生成时设为不可导出（CNG），只存在于签名过程中。签完 `.cat` 和驱动 DLL 后立刻删除，安装器随后检查 `HasPrivateKey` 为假，
  否则整个安装回滚。

#### 能签什么，影响多大

- **私钥删除后，这张证书再也签不了任何东西。** 本机因此多信任的，只有安装时用它签过的两个文件：寄存器代理的 `.cat` 和 `.dll`。
- 它是根证书，但只限代码签名、不是 CA：攻击者拿到这张公钥证书没有用；能利用的窗口只有签名那几秒，而那时能动它的人本来就已经是管理员。
- 被信任的驱动是 UMDF（用户态）驱动，运行在 `WUDFHost.exe` 里，不是内核代码。它能做的事是：把 `INF` 里列出的那几类网卡的寄存器和 DMA
  交给 SYSTEM 服务启动的网卡进程。这是 AirDrop 方案本身需要的权限（见第 8 节），证书没有额外扩大它。
- 对其他程序、网站证书、Windows 更新都没有影响。

#### 卸载时怎么删

1. 先把网卡还给原厂驱动（`restore.ps1` 同一套步骤）；
2. `pnputil /delete-driver <oemNN.inf> /uninstall /force` 删掉驱动包；
3. 按安装时记在 `HKLM\SOFTWARE\FreeDrop\AirDrop` 的指纹，从 `Root`、`TrustedPublisher`、`My` 三个存储删除这张证书；
   找不到记录时，按完整主题名兜底查找，只删主题完全一致的那张；
4. 删除后再查一遍三个存储，结果写进卸载日志。

“还原 Windows Wi‑Fi”脚本只还网卡、不删证书（方便之后再开 AirDrop）；“卸载 AirDrop 组件”才删证书。用户也可以随时在 `certlm.msc` 里手动删除，
删除后驱动在下次接管网卡时装不上，FreeDrop 会提示 AirDrop 不可用，Windows 自己的 Wi‑Fi 不受影响。

#### 和 nekodrop 的做法比较

两种证书容易混淆：

| | nekodrop | FreeDrop（本方案） |
|---|---|---|
| **安装包（setup.exe / msi）的签名** | SignPath 签名。目前是 SignPath 的**测试证书**，Windows 还不信任，SmartScreen 仍会警告；等 SignPath Foundation 正式证书签发后改用正式证书。私钥在 SignPath，不装进用户电脑 | 和 FreeDrop 主安装包一致：目前**不签名**（`bundle.yml`）。可以同样申请 SignPath Foundation 的免费开源签名，只影响 SmartScreen 提示，和驱动无关 |
| **驱动的签名** | 安装时在用户电脑上生成本机证书，放进 Root 和 TrustedPublisher，签完删私钥（和 winawdl 相同） | **相同做法**。差别只在主题名不同、记录指纹、卸载按指纹删除、签完检查私钥确实没了 |

也就是说，nekodrop 的 SignPath 证书**并不能**让驱动免掉本机证书；它解决的是“下载的安装包是谁发布的”，不是“驱动能不能装”。

#### 不加证书的替代办法

| 办法 | 适用 | 代价 | 判断 |
|------|------|------|------|
| A. 开测试签名（`bcdedit /set testsigning on`） | 所有网卡 | 要关安全启动；整台电脑允许任何测试签名的驱动，桌面右下角有水印 | **不采用**：比本机证书影响大得多 |
| B. 微软认证签名（Partner Center attestation） | 所有网卡（UMDF 驱动可以走认证签名） | 要以组织名义注册硬件开发中心账号，并购买 EV 代码签名证书（每年数百美元）；每次改驱动都要重新提交 | 长期最干净：驱动由微软签名，用户电脑上不加任何证书。需要用户决定是否投入 |
| C. USB 网卡绑定 Windows 自带的 WinUSB | 仅 USB 网卡（RTL8832CU、RTL8821CU、RTL8811CU） | 不用我们自己的 INF：选中系统自带 `winusb.inf` 的通用“WinUsb Device”（微软签名）强制装到这张卡上，等同于设备管理器里手动选驱动 | **推荐网卡正好是 USB 的，优先试这条**。nekodrop 用的是自己的 WinUSB INF（也要本机证书），原因是它要写一个固定的 `DeviceInterfaceGUIDs`，网卡程序里的 libusb 靠它打开设备；通用“WinUsb Device”不写这一项。所以要在真卡上先手动试：设备管理器 → 更新驱动 → 从列表选择 → 通用串行总线设备 → WinUsb Device，再看 `freedrop-radio-rtl.exe` 能不能打开网卡；打不开时再试由服务在设备的硬件键下补写这一项。验证通过后才改服务代码，在那之前 `install.ps1` 对 USB 网卡也签我们的 WinUSB INF |
| D. Linux | Linux 上的 `owly-radio` | 不涉及驱动签名 | 第二期 |

建议：用户如果选 USB 的 RTL8832CU，先按 C 做，成了就完全不加证书；选 PCIe 网卡时，在“本机证书”和“B 认证签名”之间二选一。

## 7. 一键把网卡还给 Windows

三档，从轻到重：

| 操作 | 入口 | 做什么 |
|------|------|--------|
| 暂停 AirDrop | 设置页 / 托盘“AirDrop：关” | 服务立即还卡并不再接管，FreeDrop 照常工作 |
| 把网卡还给 Windows | 设置页按钮；开始菜单“FreeDrop - 还原 Windows Wi‑Fi”（独立脚本，会弹 UAC） | 停服务并设为手动；网卡重新绑定原厂驱动；关掉 `awdl0`；确认 WLAN 服务在运行。**独立脚本不依赖 FreeDrop 主程序**，安装目录坏了、安全模式下也能跑 |
| 卸载 AirDrop 组件 | Windows 设置 → 应用 | 先还卡，再删服务、驱动包、本机证书信任、防火墙规则、文件。收到的文件不删 |

Wi‑Fi 配置：网卡换驱动时 Windows 可能丢掉已保存的 Wi‑Fi 网络（nekodrop 遇到过）。服务每次接管前用 `netsh wlan export profile`
（不带 `key=clear`，密码保持本机加密）备份到 `%ProgramData%\FreeDrop\airdrop\wlan\`，归还后用 SYSTEM 身份导回；
`restore.ps1` 以管理员身份也会导回一次。**管理员身份能不能导入加密的密码还没在真机上验证**，导不进时 Windows 会要求重新输入密码。

兜底：网卡进程被 Job 对象绑在服务上；寄存器代理在句柄关闭时重放停 DMA 序列；服务每次启动先检查“网卡是不是还绑在我们的驱动上而没有网卡进程在跑”，是就先还卡。
已知没兜住的情况（和 winawdl 相同）：驱动宿主进程本身崩溃、网卡接管中睡眠或休眠。服务在睡眠前（`PBT_APMSUSPEND`）主动还卡。

## 8. 安全

### 8.1 AirDrop 自己的保护

- 传输层：HTTPS（TLS 1.2/1.3）跑在 AWDL 的 IPv6 上。**两个方向的内容都是加密的。**
- 认证：“所有人”模式下，接收方出示自签证书，发送方不出示证书（nekodrop #13 的做法，iPhone 也接受）。**双方都无法确认对方是谁**，
  名字和型号是自报的。“仅限联系人”模式才有 Apple 签发的身份，本期不做。
- AWDL 链路层本身不加密，同一空间里的人能看到有一次 AirDrop 在发生、双方的 AWDL 地址，看不到内容。

### 8.2 FreeDrop 的“双向加密”要求怎么满足

对照 `docs/SECURITY-TRANSPORT.md`（crypto 会话，分支 `claude/e2e-crypto-722ea5`）。那份审计的原则是“用户数据只在双方都确认过身份的加密通道里传输”。
AirDrop“所有人”模式按协议设计做不到“确认身份”，所以：

1. **加密：满足。** 只走 TLS，没有任何明文回落；TLS 握手失败就失败，不重试明文。TLS 只允许 1.2（ECDHE + AEAD）和 1.3。
2. **目标绑定：** 发送时把 `/Discover` 那一步看到的接收方证书公钥钉住，`/Ask` 和 `/Upload` 的连接必须是同一把公钥，
   防止中途换成另一台同名设备（nekodrop #507 修过同类问题）。
   **现状（2026-12-24）：已实现。** `owly-airdrop` 的发送驱动对每个连接都接受任意证书，所以 `freedrop-proto-airdrop`
   用它公开的无 IO 发送核心（`proto::sender`）自己跑连接：`/Discover` 时记下接收方证书，`/Ask` 和 `/Upload`
   只接受完全相同的证书，否则失败并提示“对方证书在列出后变了”。回环测试里用一个中途换目标的转发器验证过：
   换成另一台同名设备后发送失败，对方什么也收不到。对方真的换了证书（比如重启）时，重新浏览到它就会更新记录。
3. **身份认证：做不到，作为明示的例外。** 只在用户主动打开“所有人（10 分钟）”时接收；发送需要用户在雷达上亲手选设备。
   外部设备一律 `Stranger`，不自动接受，不参与剪贴板、配对、组同步（`EXTERNAL-PROTOCOLS.md` 第 7 节）。
   确认框和记录里注明“通过 AirDrop，对方身份未经验证”。
4. **暴露面：**
   - `awdl0` 上只开 AirDrop 端口和 mDNS，防火墙规则限 `fe80::/10`；
   - 服务在 AWDL 出口处过滤 Windows 自己的组播（LLMNR、SSDP、NetBIOS 和非 AirDrop 的 mDNS），不把主机名、共享服务漏给附近的苹果设备
     （winawdl 记录过这个问题）；
   - AWDL 地址每次开机随机派生、开机期间不变（兼顾对端缓存和防跟踪）；
   - 解包在宿主的 `IncomingSink` 里做，复用 `sanitize.rs`：拒绝绝对路径、`..`、设备名、符号链接；声明大小和实际不符就中止；
   - 收到的文件只存不开。
5. 这一条会作为第 14 行写进 `SECURITY-TRANSPORT.md` 的审计总表（等 crypto 分支合并后补）。

## 9. 和 FreeDrop 现有功能的关系

- AirDrop 不影响 FreeDrop 自己的 mDNS、BLE、QUIC、Wi‑Fi Direct。按需接管只动 AirDrop 用的那块网卡；
  如果这块网卡也是 FreeDrop 局域网传输用的网卡，接管期间 FreeDrop 设备会暂时离线（有线机器不受影响），UI 提示一行。
- Wi‑Fi Direct 和 AirDrop 用同一块网卡时不能同时进行：服务接管网卡前，若 FreeDrop 正在用 Wi‑Fi Direct 传输，先等它结束。
- 剪贴板：AirDrop 收到的纯文本，按 FreeDrop 现有的“收到文本”处理（显示、可一键复制），不写进共享剪贴板。

## 10. 代码结构

| 位置 | 内容 | 状态 |
|------|------|------|
| `crates/freedrop-core/src/external.rs`、`node/ext.rs` | 外部协议接口、模型和宿主侧（`EXTERNAL-PROTOCOLS.md`） | 已实现，有假适配器测试 |
| `crates/freedrop-radio-link/` | `radio_link` v3 的 Rust 编解码和管道客户端，带假网卡测试 | 已实现，未接真网卡 |
| `crates/freedrop-proto-airdrop/` | AirDrop 适配器：接收用 `owly-airdrop` 的无 IO 协议核心、自己的连接循环，写盘走宿主的 `IncomingSink`；发送用 `owly-airdrop` 的发送驱动；`awdl0` 上的 mDNS 注册和浏览；Windows 上经控制管道按需向服务申请 `awdl0`（4.2），`awdl0` 起落时跟着开关接收和浏览 | 已实现，含目标绑定；回环测试通过（节点 ↔ owly 的收发两端、中途换设备）；和真实控制服务器（假网卡）的联调测试通过：按需接管、释放、关开关立刻还卡、接管失败不自动重试、后连上的客户端、服务没装时的原因；未上真机 |
| `crates/freedrop-airdrop-ctl/` | 控制协议的类型和客户端连接（Windows 命名管道 / Linux Unix 套接字） | 已实现 |
| `crates/freedrop-airdropd/` | Windows 服务：网卡目录（和寄存器代理 INF 由测试保持一致）、租约和 90 秒空闲归还、控制管道（JSON Lines，ACL 限本机交互用户，拒绝远程）、接管前记下原厂驱动和备份 Wi‑Fi 配置、归还（原厂 INF 重绑，失败就删设备重扫）、启动时归还上次遗留的接管、睡眠前归还；网卡进程放进 Job 对象、只连自己子进程开的管道、停时先发 `quit`；`owly-awdl` 节点跑在 `radio_link` 和 `awdl0`（Wintun）之间；`awdl0` 出口过滤主机自己的组播（LLMNR、SSDP、MLD、带计算机名的 mDNS），AWDL 主机名用随机地址不用计算机名 | 已实现。测试 17 个（Windows 和 Linux）：租约、空闲归还、遗留接管、网卡进程崩溃、控制管道会话、两个 AWDL 节点经 `radio_link` 互相发现并收发 IPv6 包、出口过滤。真机上只跑过只读的 `freedrop-airdropd devices`（开发机：认出 WCN7850 并拒绝）；接管、Wintun、网卡进程都**没有在真卡上跑过** |
| `radios/` | 网卡程序（GPL-2.0）：`manifest.json` 固定 nekodrop 的提交，`build.ps1` 克隆该提交、跑它自己的取依赖和构建脚本、改名为 `freedrop-radio-*.exe`，收集固件、许可证和 `SOURCES.txt`（GPL-2.0 第 3 条的源码位置）。寄存器代理 DLL（MIT）同样从这里构建 | CI 的 `stage` 任务（手动触发，或提交说明带 `[radios]`）已跑通：6 个网卡程序、寄存器代理、固件、许可证、两个驱动包的 `.cat`（未签名）、`wintun.dll` 和安装脚本，共 74 个文件，作为构建产物 `freedrop-airdrop-stage` 保留 14 天 |
| `installer/airdrop/` | `install.ps1`（检测网卡→复制→本机证书签名并删私钥→驱动进驱动库不绑定→服务→防火墙，失败整体回滚）、`uninstall.ps1`、`restore.ps1` + `restore.cmd`（第 7 节）、`stage.ps1`（拼装安装来源）、两个 INF（寄存器代理、WinUSB，Provider 都是 `FreeDrop`）。都支持 `-DryRun` | 在开发机上只跑过 `-DryRun`（不需要管理员，不写任何东西）；CI 跑 PSScriptAnalyzer 和三个脚本的 `-DryRun`。外层 MSI 包装还没做；证书一步等用户决定（6.3） |

## 11. 出处登记

引入代码时同步更新 `NOTICE` 的“AirDrop 组件”一节和 `licenses/`：

- `licenses/winawdl-MIT.txt`：寄存器代理驱动、`radio_link.h`（Rust 重写所依据的协议定义）。
- `licenses/owly-MIT.txt`：`owly-awdl`、`owly-airdrop`、`owly-radio`（crate 依赖，固定到 git 提交）。
- 网卡程序（GPL-2.0-only）不进主程序，也不进 `licenses/`：`radios/LICENSE` 是 GPL-2.0 全文，`radios/build.ps1` 把它和上游取来的固件许可证
  （`LICENCE.iwlwifi_firmware`、`LICENCE.mediatek`、`LICENCE.rtlwifi_firmware.txt`、`LICENSE.mt76` 等）一起放进安装目录的
  `radios\licenses\`，并写 `radios\SOURCES.txt`：上游仓库、提交号、每个程序由哪个脚本构建。上游（nekodrop）再从它的
  `scripts/fetch-deps.ps1` 固定 winawdl、devourer、ForbiddenItlwm 和 linux-firmware 的提交。
- 寄存器代理 INF 和 WinUSB INF 是按 nekodrop 的 MIT INF 改写的（`NOTICE`）。
- `wintun.dll`：WireGuard LLC 的预编译版本，按其 Prebuilt Binaries License 原样随附；Rust 侧的 `wintun` crate 是 MIT。
- seemoo-lab/opendrop、seemoo-lab/owl：只参考协议，`NOTICE` 里列为参考，不附代码。

## 12. 分期与需要用户配合的事

| 期 | 内容 | 需要用户 |
|----|------|----------|
| 一 | 外部协议接口、`radio_link`、AirDrop 适配器（先在 Linux 或回环上测协议层）、Windows 服务和按需接管、AirDrop 组件安装包 | **一块支持的网卡**（推荐见 `WCN7850-FEASIBILITY.md` 第 6 节，首选 USB 的 RTL8832CU，免拆机）；装组件时点一次 UAC；iPhone/Mac 真机测试的时间 |
| 二 | Linux 服务（`owly-radio`）、更多网卡后端、共享内存环提速 | Linux 机器上的支持网卡（10.0.0.83 的网卡型号待查） |
| 三 | 同时上网模式 | — |
| 不做 | 仅限联系人（需要模拟 Apple ID 登录）；Android 原生 AirDrop；开发机的 WCN7850（除非 Linux 上 Owly 独占模式先证明固件能跑 AWDL） | — |

驱动签名不需要用户另外处理：本机证书方案不要求关安全启动、不开测试签名；只是每台机器安装时会多一张本机根证书（私钥已删）。
