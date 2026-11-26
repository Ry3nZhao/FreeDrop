# FreeDrop 应用图标

当前采用：**方案 A「水滴涟漪」**。三个方案都是原创图形，定义在 `build-icons.mjs` 里（1024×1024 画布，纯 SVG，无第三方依赖）。

## 三个方案

| 方案 | 图形 | 含义 | 评价 |
| --- | --- | --- | --- |
| **A 水滴涟漪**（推荐） | 一颗水滴 + 下方两道向上张开的弧 | “Drop”落下，弧线既是涟漪也是“附近”的雷达波 | 和产品名、底部导航的同心圆图标都呼应；剪影独特。细节在 16px 会糊，所以 16/24px 用单弧加粗的简化版 |
| B 抛物线投递 | 两个圆点 + 一道带箭头的抛物线 | 东西从一台设备抛到另一台 | “传送”含义最直白，但像通用的“重做/跳转”箭头，品牌辨识度弱 |
| C F 字标 | 粗体 F，中间一横断开弹出一个圆点 | 首字母 + 有东西被送出去 | 16px 下最清晰，但字母图标比较常见，和“投送”的联系要解释才懂 |

预览（`previews/`）：

- `comparison.png`：三行依次是 A / B / C，左浅色背景、右深色背景，每组为 256 / 96 / 48 / 32 / 16 px。
- `small-sizes-zoom.png`：三个方案真实渲染的 16px 和 32px，放大到像素级。
- `option-*.png`：各方案 512px 单图。
- `applied-check.png`：方案 A 落地后的检查图。第 1 行：Android 自适应图标（圆形遮罩、圆角方遮罩、前景层 + 黄色安全区圆、单色层）；第 2 行：Android 旧式方形/圆形图标；第 3 行：`icon.ico` 里的 16 / 24 / 32 / 48 px 层（放大与原始大小）；第 4 行：托盘单色图标 16 / 32 px 和 `32x32.png`。

## 文件

- `options/option-{a,b,c}-*.svg`：三个方案的完整图标。
- `src/`：当前方案的源文件（由脚本生成，不要手改，改 `build-icons.mjs`）。
  - `app-icon.svg` 主图标；`app-icon-small.svg` 16/24px 简化版；
  - `android-fg.svg` / `android-bg.svg` / `android-monochrome.svg` 自适应图标三层（前景缩到 0.70，落在 66/108 安全区内）；`android-legacy-round.svg` 旧式圆形图标；
  - `tray-light.svg` / `tray-dark.svg` 托盘单色图标（白色用于深色任务栏，深色用于浅色任务栏）；
  - `icon-manifest.json` 传给 `tauri icon` 的清单。

## 重新生成 / 切换方案

在 `apps/desktop` 下执行（需要 `cargo tauri`，本工程没有装 `@tauri-apps/cli`，所以用的是 `cargo tauri icon` 而不是 `pnpm tauri icon`）：

```sh
node design/icon/build-icons.mjs a --apply   # 换成 b 或 c 即切换方案
node design/icon/build-icons.mjs a --previews  # 只重新渲染预览图
```

`--apply` 做的事：

1. 重写 `design/icon/src/*` 和 `public/favicon.svg`；
2. `cargo tauri icon design/icon/src/icon-manifest.json` → `src-tauri/icons/`（png、icns、ico、Windows Store 徽标、iOS）以及 `src-tauri/gen/android/app/src/main/res/mipmap-*`（自适应图标的前景/背景/单色层和 `mipmap-anydpi-v26/ic_launcher.xml`）；
3. 用自己的版本覆盖 Android 旧式 `ic_launcher.png` / `ic_launcher_round.png`（tauri 合成的会把图形裁掉一圈）；
4. 把 `gen/android` 里的 mipmap 同步一份到 `src-tauri/icons/android/`（`gen/` 被重新生成后可以拷回去）；
5. 重新组装 `icon.ico`：16/24px 用简化版，32/48/64/256px 用标准版；
6. 渲染 `src-tauri/icons/tray/tray-{light,dark}-{16,32,64}.png`。

切换方案时有一处不会自动跟着变：Android 通知栏图标 `src-tauri/gen/android/app/src/main/res/drawable/ic_stat_freedrop.xml` 是手写的矢量（现在是方案 A 的水滴 + 两道弧），换方案需要手动改。

## 说明

- 托盘：`src-tauri/src/tray.rs` 目前直接复用窗口图标（`default_window_icon()`），没有单独的托盘图标。`icons/tray/` 下的单色图标是备用的，要用需要改 `tray.rs`（例如 `Image::from_bytes(include_bytes!("../icons/tray/tray-light-32.png"))`）。
- `gen/android/.../drawable/ic_launcher_background.xml` 和 `drawable-v24/ic_launcher_foreground.xml` 是 Android 脚手架留下的默认绿色机器人，已经没有任何地方引用（清单用的是 `@mipmap/ic_launcher`），可以删。
- 配色取自界面的 `--accent`（浅色 `#2f6df6`、深色 `#5b92ff`），底板渐变 `#62a4ff → #2a5cf0`。
