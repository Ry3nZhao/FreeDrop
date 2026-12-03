# FreeDrop 应用图标

当前采用：**方案 E「倒水滴」**。墨色圆角方底上一颗尖角朝下的几何水滴（圆在上、直角尖在下，像 Wi-Fi 的扇形信号），纸色描边，青绿色块从尖端往上涨到一半，对应界面里“传输进度是色块从图形底部往上涨”。

所有方案都按界面视觉方向 E 设计：暖纸色 `#FBFAF7`、墨色 `#1C1B18`，青绿是唯一的强调色（墨色底上用暗色版 `#2DD4BF`），包豪斯的几何形加无印良品的克制。图形全部定义在 `build-icons.mjs` 里（1024×1024 画布，纯 SVG，不用字体，无第三方依赖）。

## 方案

| 方案 | 图形 | 底板 | 说明 |
| --- | --- | --- | --- |
| a 水位 | 圆，纸色水位涨到一半 | 青绿 | 最贴近界面里“我的设备正在传输” |
| b 三形 | 2×2 网格：圆、圆角方、三角 + 涨起的色块 | 墨色 | 包豪斯味最浓，16px 下细节多 |
| c 交集 | 圆和圆角方叠在一起，重叠处留白 | 纸色 | 寓意共享剪贴板；浅色任务栏上偏弱 |
| d 水滴 | 尖角朝上的几何水滴，青绿涨起 | 墨色 | 延续旧图标的“滴” |
| **e 倒水滴**（采用） | d 倒过来，尖角朝下 | 墨色 | 用户选定 |

墨色底板带一圈很淡的亮边（`rgba(238,236,230,.16)`），免得在深色任务栏上和背景融在一起。

预览（`previews/`）：

- `comparison.png`：每行一个方案，左浅色背景、右深色背景；依次为 256 / 96 / 48 / 32 px 标准版，24 / 16 px 简化版，最后是 32px 单色托盘版。
- `small-sizes-zoom.png`：每行一个方案，真实渲染的 16 / 24 px 简化版、32 px 标准版、16 px 单色版，放大到像素级。
- `applied-check.png`：方案 e 落地后用 `src-tauri` 里实际生成的文件拼的检查图（左浅底、右深底）。第 1 行：Android 自适应图标（圆形、方圆、圆角方遮罩）、主题单色图标、旧式方形和圆形图标；第 2 行：`icon.ico` 里的 16 / 24 / 32 / 48 / 64 px 层，再把 16 / 24 / 32 放大；第 3 行：托盘单色图标 16 / 32 px（原大和放大）和 `32x32.png`；第 4 行：`icon.png`、`128x128.png`、`64x64.png`、`32x32.png`。由 `check-applied.mjs` 生成。

## 文件

- `options/option-{a..e}-*.svg`：各方案的完整图标。
- `src/`：当前方案的源文件（由脚本生成，不要手改，改 `build-icons.mjs`）。
  - `app-icon.svg` 主图标；`app-icon-small.svg` 16/24px 加粗简化版；
  - `android-fg.svg` / `android-bg.svg` / `android-monochrome.svg` 自适应图标三层（彩色前景缩到 0.70，落在 66/108 安全区内；单色层用加粗版缩到 0.56）；`android-legacy-round.svg` 旧式圆形图标；
  - `tray-light.svg` / `tray-dark.svg` 托盘单色图标（白色用于深色任务栏，墨色用于浅色任务栏和 macOS 模板图标）；
  - `icon-manifest.json` 传给 `tauri icon` 的清单。

## 重新生成 / 切换方案

在 `apps/desktop` 下执行（需要 `cargo tauri`，本工程没有装 `@tauri-apps/cli`，所以用的是 `cargo tauri icon` 而不是 `pnpm tauri icon`）：

```sh
node design/icon/build-icons.mjs e --apply      # 换成 a..d 即切换方案
node design/icon/build-icons.mjs e --previews   # 只重新渲染对比图
node design/icon/check-applied.mjs design/icon/previews/applied-check   # 落地检查图
```

`--apply` 做的事：

1. 重写 `design/icon/src/*` 和 `public/favicon.svg`；
2. `cargo tauri icon design/icon/src/icon-manifest.json` → `src-tauri/icons/`（png、icns、ico、Windows Store 徽标、iOS）以及 `src-tauri/gen/android/app/src/main/res/mipmap-*`（自适应图标的前景/背景/单色层和 `mipmap-anydpi-v26/ic_launcher.xml`）；
3. 用自己的版本覆盖 Android 旧式 `ic_launcher.png` / `ic_launcher_round.png`（tauri 合成的会把图形裁掉一圈）；
4. 把 `gen/android` 里的 mipmap 同步一份到 `src-tauri/icons/android/`（`gen/` 被重新生成后可以拷回去）；
5. 生成 Android 通知栏图标 `gen/android/.../drawable/ic_stat_freedrop.xml`（24dp 白色矢量，系统着色；只有定义了 `vector()` 的方案 d、e 会写）；
6. 重新组装 `icon.ico`：16/24px 用简化版，32/48/64/256px 用标准版；
7. 渲染 `src-tauri/icons/tray/tray-{light,dark}-{16,32,64}.png`。

## 说明

- 托盘：`src-tauri/src/tray.rs` 在 macOS 上用 `icons/tray/tray-dark-32.png` 作模板图标（系统着色），Windows / Linux 直接复用窗口图标（`default_window_icon()`，即彩色 `icon.ico` / png）。
- `gen/android/.../drawable/ic_launcher_background.xml` 和 `drawable-v24/ic_launcher_foreground.xml` 是 Android 脚手架留下的默认绿色机器人，已经没有任何地方引用（清单用的是 `@mipmap/ic_launcher`），可以删。
