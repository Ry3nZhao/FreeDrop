# AirDrop 网卡程序（GPL-2.0-only）

FreeDrop 的 AirDrop 服务（`crates/freedrop-airdropd`）接管网卡后，启动这里构建的程序来驱动网卡收发 802.11 帧。
它们是**独立的程序**：服务启动它们，经命名管道（`radio_link` v3，`\\.\pipe\winawdl-radio`）交换帧，
不链接进 FreeDrop 的任何部分。FreeDrop 本身是 GPL-3.0-only，这些程序保持上游的 GPL-2.0-only。

| 程序 | 网卡 | 上游源码（nekodrop 内） |
|------|------|------------------------|
| `freedrop-radio-iwx.exe` | Intel AX200、AX201、AX210/AX211/AX411、AX203、BE200/BE201（实验） | `iwxradio/`（源自 ForbiddenItlwm） |
| `freedrop-radio-iwm.exe` | Intel Wireless-AC 9560（8086:A370） | `iwmradio/` |
| `freedrop-radio-rtl.exe` | Realtek RTL8852CE/BE、RTL8822CE、RTL8821CE；USB 的 RTL8832CU、RTL8821CU、RTL8811CU | winawdl 的 `radio/`（源自 devourer） |
| `freedrop-radio-rtw89.exe` | Realtek RTL8922AE | `rtw89radio/` |
| `freedrop-radio-mt7925.exe` | MediaTek MT7902、MT7925、MT7927 | `mtradio/`（源自 Linux mt76） |
| `freedrop-radio-mt792x.exe` | MediaTek MT7920、MT7921、MT7922 | `mtkradio/` |

网卡和程序的对应关系在 `crates/freedrop-airdropd/src/catalog.rs`，命令行沿用 nekodrop 的格式（`<信道> --width <宽度>` 加芯片参数）。

## 构建

```powershell
radios\build.ps1                       # 全部
radios\build.ps1 -Only iwx,rtl         # 只构建其中几个
installer\airdrop\stage.ps1            # 连同服务、驱动包、wintun.dll、安装脚本一起拼成安装来源
```

`build.ps1` 克隆 `manifest.json` 固定的 nekodrop 提交，运行它自己的 `scripts/fetch-deps.ps1`
（取 winawdl、devourer、ForbiddenItlwm、linux-firmware 和 WDK 等）和各个 `build-radio*.ps1`，只把产物改名。
它会下载工具链和固件，**在构建机或 CI 上跑**（`.github/workflows/airdrop.yml` 的 `stage` 任务，手动触发），
不要在日常使用的电脑上跑。它不安装、不签名、不绑定任何设备。

## 许可和源码

- `LICENSE`：GPL-2.0 全文，构建时复制到 `radios\licenses\GPL-2.0.txt`。
- 固件许可证（`LICENCE.iwlwifi_firmware`、`LICENCE.mediatek`、`LICENCE.rtlwifi_firmware.txt` 等）和 `LICENSE.mt76` 一起放进 `radios\licenses\`。
- `radios\SOURCES.txt` 写明对应源码：上游仓库、提交号、每个程序由哪个脚本构建（GPL-2.0 第 3 条）。
- 升级上游：改 `manifest.json` 的 `commit`，在 CI 里跑一次 `stage`，核对 `SOURCES.txt` 和 `NOTICE`。
