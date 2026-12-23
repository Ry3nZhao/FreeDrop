# 高通 WCN7850（FastConnect 7800）在 Windows 用户态接管的可行性

调研日期 2026-12-23。只读调研：没有装驱动、没有接管网卡、没有改系统设置、没有提权。
数据来自开发机的设备属性（非管理员可读）、Linux 主线 `drivers/net/wireless/ath/ath12k` 源码、
nekodrop 与 winawdl 的文档，以及 Owly 的网卡兼容表。

## 1. 结论

**近期不可行，不建议现在投入。** 和 nekodrop 兼容表的结论一致（“用户态目前不可行”），但理由要修正一处：

- nekodrop 说要“数十 MB 物理连续 MSA 内存”。按 Linux ath12k 现在的代码，WCN7850 的固件内存可以**按不超过 512 KiB 的块**交付
  （`qmi_max_chunk_size = SZ_512K`，第一次分配不到就让固件改成小块再要），所以“大块连续”不是硬障碍。
- 真正的障碍按严重程度排：
  1. **固件能不能跑 AWDL 根本没被证明。** 即使在 Linux 上用完整的 ath12k 驱动，Owly 在 WCN7850 上的共享模式“收不到手机的任何帧”
     （Owly issue #40），独占模式没人测过。AWDL 要求：按 16 ms 时隙换信道、用自定义地址发动作帧、对发给自己 AWDL 地址的单播回 ACK。
     WCN7850 是“固件包办”的架构（STA/AP/P2P 都在固件里），这些能力在固件接口里不一定存在。
  2. **要从零写一整套驱动。** 不像 Intel（有 OpenBSD `iwx` 这种单文件驱动可移植）、MediaTek（有 mt76）、Realtek（有 devourer），
     WCN7850 需要 MHI 总线、QRTR + QMI、Copy Engine + HTC + WMI、HAL SRNG 数据通路好几层，Linux 里分散在三个子系统。
  3. **Windows 用户态的限制：** 寄存器代理不转发中断（只能轮询）、碰不到 PCI 配置空间（ath12k 启动时要关 ASPM）、
     DMA 一致性内存要在 4 GiB 以下，而这台机器有 189 GB 内存，4 GiB 以下的空闲 2 MiB 块会很少。
  4. **还卡风险高：** 接管后要让高通原厂驱动重新初始化，需要整片 SoC 复位。这块卡 11 月曾经长期从 PCIe 总线上消失过，
     对“卡死要断电”的情况尤其要谨慎。

**工作量估计：** 一名熟悉 Windows 和 Linux 无线驱动的工程师 6–12 人月，而且第 1 条可能在投入几个月后才发现走不通。

**建议：**
1. 开发机要实测 AirDrop，**换一张已验证的网卡**（第 6 节）。开发机平时走有线，USB 网卡按需接管就够用。
2. 如果还想继续评估 WCN7850，先做一个**几乎零成本的判定实验**：用 Linux 启动盘（Fedora 44，内核 7.2 以上）在开发机上跑
   Owly 的独占模式。如果完整的 Linux 驱动都做不到 AWDL，Windows 用户态就不用再考虑了。这一步要用户本人操作（从 U 盘启动）。

## 2. 开发机上的设备（只读）

| 项目 | 值 |
|------|-----|
| Wi‑Fi | `PCI\VEN_17CB&DEV_1107&SUBSYS_E0F7105B&REV_01`，类代码 `0280`（网络控制器） |
| 名称 | Qualcomm FastConnect 7800 Wi‑Fi 7 High Band Simultaneous (HBS) Network Adapter |
| 驱动 | `qcwlan`，3.1.0.1430（2025‑01‑27），`oem18.inf`，Qualcomm Communications Inc. |
| 位置 | PCI 总线 12，设备 0，功能 0，在芯片组（PROM21）的下游端口后面，ACPI 路径末端 `WLAN` |
| 链路 | PCIe Gen3 x1 |
| 中断 | 支持 MSI，最多 32 个消息 |
| 蓝牙 | 另一个设备：`USB\VID_0489&PID_E10A`，驱动 3.1.0.1262（2024‑05‑21）。**接管 Wi‑Fi 不影响蓝牙**，AirDrop 需要的 BLE 唤醒照样能用 |
| 系统 | 基于虚拟化的安全（VBS）运行中，HVCI（内存完整性）运行中；内存 189.4 GB |

子系统 `105B:E0F7`：`105B` 是富士康，即 MSI 预装的 NCM865 模组。Linux 的 `board-2.bin` 里有没有这个子系统 ID 的板级数据，没有核实；
没有时 ath12k 会按芯片 ID 退回通用条目。

## 3. 要实现哪些部分

按启动顺序，括号里是 Linux 里对应的代码，可以作参考（都是 GPL-2.0，只能进独立的网卡进程，见 `AIRDROP.md`）：

| # | 部分 | 内容 | 参考 | 难度 |
|---|------|------|------|------|
| 1 | 绑定 | 寄存器代理的 INF 加 `PCI\VEN_17CB&DEV_1107`；BAR0 访问走窗口寄存器（ath12k 的 `select_window`） | `ath12k/pci.c` | 低 |
| 2 | DMA 内存 | AWE 申请 2 MiB 锁定块；固件内存按 512 KiB、64 KiB 对齐切分；一致性内存要求 4 GiB 以下（`dma_set_coherent_mask(32)`），流式 DMA 36 位 | `ath12k/pci.c`、`qmi.c`；winawdl 的 AWE 做法 | 中（低端内存不够时起不来） |
| 3 | PCIe 与电源 | SoC 全局复位、MHI 唤醒寄存器、关闭 ASPM L1（要写配置空间，寄存器代理做不到，需要扩展代理驱动或者证明不关也行） | `ath12k/pci.c`、`pcic.c` | 中，可能是硬障碍 |
| 4 | MHI 主机侧 | BHI 下载 SBL（不超过 512 KiB 的单块）、BHIe 向量表下载 `amss.bin`（512 KiB 分段，`fbc_download`）、MHI 状态机 RESET→READY→M0、通道上下文和事件环、门铃；没有中断就轮询事件环 | `drivers/bus/mhi/host/*`（约 6–8 千行） | 高 |
| 5 | QRTR + QMI | IPCR 通道 20/21（各 64 项）上的 QRTR，QMI 编解码；WLFW 服务：host cap、内存请求与应答、M3 信息、下载板级数据和校准、wlan mode/cfg | `net/qrtr/*`、`drivers/soc/qcom/qmi_*`、`ath12k/qmi.c`（约 4 千行） | 高 |
| 6 | CE + HTC + WMI | 9 个 Copy Engine 环、HTC 端点、WMI 初始化、service ready、vdev 建立/启动、信道设置 | `ath12k/ce.c`、`htc.c`、`wmi.c`、`wifi7/*` | 很高（WMI 很大） |
| 7 | 数据通路 | HAL SRNG：TCL 发送环、REO/RXDMA 接收环、监听模式的状态环和目的环，HTT 配置接收环 | `ath12k/dp_*`、`hal*`、`wifi7/dp_*`、`hal_wcn7850.c` | 很高 |
| 8 | AWDL 所需 | 监听 vdev 收所有 AWDL 帧；用 AWDL 地址注入动作帧和数据帧；对发给自己的单播回 ACK（监听模式不回 ACK，要另开一个带该地址的 vdev 或找到固件开关）；16 ms 时隙内切信道 | 无现成参考；Owly issue #40 记录了失败 | **未知，可能做不到** |
| 9 | 还卡 | 停 DMA（寄存器代理的关闭序列）、SoC 复位、让 `qcwlan` 重新加载 | — | 中，风险高 |
| 10 | 同时上网 | 用户态 STA + WPA2，等于再写半个驱动 | — | 不做，只考虑按需接管 |

固件文件来自 linux-firmware 的 `ath12k/WCN7850/hw2.0/`（`amss.bin`、`m3.bin`、`board-2.bin`），许可允许再分发。
Windows 原厂驱动用的是另一套打包格式的固件，不建议拿来用。

## 4. 已核实的 Linux 参数

摘自主线 `ath12k`（`wifi7/hw.c`、`pci.c`、`mhi.c`、`wifi7/mhi.c`、`qmi.c`）：

- `hw_rev = ATH12K_HW_WCN7850_HW20`，固件目录 `WCN7850/hw2.0`，`single_pdev_only`，`max_radios = 1`。
- `interface_modes = STA | AP | P2P_DEVICE | P2P_CLIENT | P2P_GO`，`supports_monitor = true`。
- DMA：`ATH12K_PCI_DMA_MASK = 36`，一致性内存掩码 32 位。
- QMI：`qmi_max_chunk_size = SZ_512K`；分配失败且块大于 512 KiB 时设 `target_mem_delayed`，固件随后按小块重新请求；每块按 64 KiB 对齐（注释说未对齐的块太多会耗尽固件的 TLB）。
- MHI：`sbl_size = seg_len = 512 KiB`，`fbc_download = true`，超时 90 s；通道只有 IPCR 20/21；两个事件环（32 项和 256 项）。
- Copy Engine 9 个；`rddm_size = 0x780000`（崩溃转储 7.5 MiB）。

固件一共要多少主机内存，源码里看不出来（由固件运行时请求），需要在 Linux 下打开 QMI 调试日志实测。

## 5. 主要障碍汇总

1. **固件的 AWDL 能力（决定性，未知）。** 第 3 节第 8 行。先用 Linux 判定（第 1 节建议 2）。
2. **工作量。** 第 3 节第 4–7 行都是大块，且没有“单文件可移植”的参考。
3. **中断。** 寄存器代理只做寄存器读写；MHI 和 CE 都靠 MSI 通知，改成轮询可行但延迟和 CPU 占用要实测。代理每次往返约 31 µs（winawdl 实测）。
4. **配置空间。** ASPM 必须关的话，要扩展 UMDF 代理（UMDF 拿不到配置空间时，就只剩内核驱动一条路，见下一条）。
5. **签名。** 一旦需要内核驱动，开着安全启动就得走微软硬件门户签名（要 EV 证书），否则要关安全启动、开测试签名，这是用户的系统安全设置，项目不该要求。
6. **低端内存。** 189 GB 内存的机器上，4 GiB 以下空闲的 2 MiB 块会很少（winawdl 在长时间开机后只剩 1 块），一致性内存又要求在 4 GiB 以下。
7. **还卡。** 第 3 节第 9 行。

## 6. 换卡建议（开发机实测用）

按 nekodrop 的兼容表，下面这些已经有真机双向 AirDrop 记录：

| 选择 | 型号 | ID | 模式 | 备注 |
|------|------|-----|------|------|
| 首选：不用拆机 | Realtek RTL8832CU（USB，TP-Link） | `USB 2357:0150` | 按需接管 | nekodrop 评为 Gold，200 MB 双向实测。开发机平时走有线，按需接管期间这块 USB 卡不上网也没关系。内置 FastConnect 的蓝牙照常用于 BLE 唤醒。购买前核对 USB ID |
| 速度最好 | MediaTek MT7922 / AMD RZ616（M.2 2230 Key‑E） | `14C3:0616` / `7922` | 5 GHz 同时上网 / 按需 | nekodrop 评为 Diamond，发 47.8 MB/s、收 41.5 MB/s。要换掉板载的 NCM865 模组（在后 I/O 罩下面，拆之前确认保修） |
| 验证最广 | Intel AX210（M.2 2230 Key‑E） | `8086:2725` | 同时上网 / 按需 | 多位用户反馈双向可用。同样要换模组 |

换 M.2 模组后，蓝牙也换成新卡自带的，需要重新验证 FreeDrop 的 BLE 功能。

## 7. 参考

- nekodrop `docs/COMPATIBILITY.md`（高通一行）、`docs/HARDWARE.md`。
- winawdl `DESIGN-NOTES.md`：AWE 内存、Kernel DMA Protection 下的实测、寄存器代理往返时间、低端内存问题。
- Owly README 的网卡表：WCN7850（`ath12k_wifi7_pci`，`17cb:1107`）共享模式收不到手机的帧（#40）；WCN6855 建不了监听接口（#45）。
- Linux 主线 `drivers/net/wireless/ath/ath12k/`、`drivers/bus/mhi/host/`、`net/qrtr/`。
