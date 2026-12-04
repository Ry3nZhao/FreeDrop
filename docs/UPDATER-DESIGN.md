# FreeDrop 更新机制设计：检查更新 + 一键安装

状态：**已拍板，实现中**（2026-12-05）。第 8 节是用户的决定。凡是正文与第 8 节不一致的地方，以第 8 节为准；正文已按决定改过的段落标了“（已定）”。所有涉及密钥的命令都由仓库所有者自己执行，见第 11 节。

## 0. 结论先行

- **只做“检查更新 + 一键安装”，不做热更新。** 应用不会从网络下载并执行任何脚本、前端包或插件；每次更新都是一个完整的、经过签名的安装包，由操作系统的安装机制装上。
- **桌面端**（Windows NSIS / MSI、Linux AppImage / deb）用 Tauri 2 官方的 `tauri-plugin-updater`。
  - 更新清单 `latest.json` 作为附件挂在 GitHub Release 上。
  - 安装包用一把专门的 Ed25519 更新密钥（minisign 格式）签名，应用内置公钥验签。
- **macOS（本期，Q6 暂缓）、命令行工具、从源码自己编的版本**：只提示“有新版本”，并打开 Release 页面，不自动安装。
- **渠道：** 正式版和测试版（GitHub prerelease）两个渠道；首次启动时询问是否检查更新；可选“自动更新”，退出时静默安装。
- **Android**（不走应用商店）：
  - 应用自己检查 GitHub 最新 Release，下载 APK 到私有目录。
  - 安装前依次校验：清单签名、SHA-256、更新密钥签名、APK 的签名证书。
  - 校验通过后，用 `PackageInstaller` 弹出系统的安装确认。
- **最关键的前提是 Android 的签名。** 我查过了：
  - 已发布的 APK 都是这台开发机上的 debug keystore 签的，不是 CI 打的。CI 目前根本不构建 Android。
  - 只要换一把签名钥匙，旧版就无法覆盖升级。
  - 已定用 **APK 签名方案 v3 的密钥轮换（key rotation）** 把 debug 钥匙“过继”给新的正式钥匙，这样**不用卸载重装**。minSdk 是 29，满足轮换要求的 Android 9+。
- **工作量粗估：** 约 10.5–11 个工作日，一次做完（见第 7 节）。不含等待真机测试的时间。

---

## 1. 现状（已核实）

| 项目 | 现状 | 依据 |
|---|---|---|
| 版本号来源 | `tauri.conf.json`、`Cargo.toml`、`package.json` 都是 `1.1.0` | 仓库 |
| 桌面安装包 | `bundle.yml` 在 `claude/release-*` 分支推送时构建。产物：Windows `msi,nsis`；macOS `dmg`（Apple Silicon + universal）；Linux `deb,appimage`。只上传为 workflow artifact | `.github/workflows/bundle.yml` |
| Release 发布 | 手工：从 workflow 下载产物，加上本地打的 APK、CLI，生成 `SHA256SUMS.txt`，再用 `gh release create` 发布 | v1.1.0 的附件列表 |
| Android 构建 | **不在 CI 里**，在开发机上用 `node scripts/android-build.mjs --targets aarch64` 打 **debug** 包 | `docs/ANDROID.md` 第 2 节 |
| Android release 构建类型 | 没有配置签名；R8 优化开着（`optimization.enable = true`），从没验证过 | `gen/android/app/build.gradle.kts`，`ANDROID.md` 第 10 节 |
| Android versionCode | 来自被 gitignore 的 `tauri.properties`，规则 `主×1000000 + 次×1000 + 修订`（1.1.0 → 1001000） | 项目记录 |
| 更新机制 | 无 | — |

### 1.1 debug keystore 是不是同一把（第 3 项的前置检查）

结论：**到目前为止是同一把，但这只是巧合，不是机制。**

已发布的 APK 都是这台开发机打的，用的是 `%USERPROFILE%\.android\debug.keystore`。这个文件由 Android Studio 在 2026-11-20 自动生成。

| 检查对象 | 签名证书 SHA-256 |
|---|---|
| 开发机 debug.keystore（`CN=Android Debug, O=Android, C=US`） | `f4dda471…c25aee` |
| 本机 6 个历史构建产物（2026-11-20 至 12-04，分布在多个 worktree） | 全部是 `f4dda471…c25aee` |
| Release v1.1.0 的 `FreeDrop_1.1.0_android-arm64-debug.apk` | 资产 SHA-256 `0bf200f4…` 与 `release-1.0.0` worktree 的本地产物逐字节相同，证书 `f4dda471…` |
| v1.0.0、v0.1.0-pre.2 的 APK | 本地已没有同字节的文件，**没有逐字节核对**。但它们都在同一台机器上、在这把钥匙生成之后构建，判断为同一把 |

（证书指纹是公开信息，不是密钥。）

**风险：**

1. **如果把 Android 构建搬进 CI 又沿用 debug 构建**，GitHub 的 runner 每次都是新机器，会临时生成一把新的 debug keystore。结果每个版本的签名都不同，用户永远无法覆盖升级。
2. **开发机重装、清理 `.android` 目录、换电脑**，都会丢掉这把钥匙。到那时，已安装的用户只能卸载重装，数据会丢。

所以无论做不做自动更新，Android 都应该尽快换成“受控的正式签名”（第 4 节）。在那之前，**请先把 `%USERPROFILE%\.android\debug.keystore` 离线备份一份**。它现在实际上就是 FreeDrop Android 版的发布钥匙。

---

## 2. 桌面端：tauri-plugin-updater

### 2.1 依赖与配置

- **Rust 依赖：** 在 `apps/desktop/src-tauri/Cargo.toml` 的非移动端依赖里加 `tauri-plugin-updater = "2"`。插件官方不支持 Android/iOS。截至本文，插件最新是 2.14.x，要求 Rust ≥ 1.94。
- **前端：** 加 `@tauri-apps/plugin-updater`，再加 capability `updater:default`。
  - 不过本设计把检查、下载、安装都放在 **Rust 侧**，前端只调用 FreeDrop 自己的命令。原因有两个：
    1. 端点、版本比较这类安全相关的 API，官方本来就只开放给 Rust；
    2. Android 和桌面可以共用一套“检查结果”数据结构。
- **`tauri.conf.json` 的改动：**

```jsonc
{
  "bundle": { "createUpdaterArtifacts": true },
  "plugins": {
    "updater": {
      "pubkey": "<用户生成的公钥文本，见 4.4>",
      "endpoints": ["https://github.com/Ry3nZhao/FreeDrop/releases/latest/download/latest.json"],
      "windows": { "installMode": "passive" }
    }
  }
}
```

`createUpdaterArtifacts: true` 是 v2 模式；`"v1Compatible"` 会打 zip，官方说 v3 会删掉，不用它。

### 2.2 更新清单：放在哪里

- **正式版渠道：**
  - 地址是 `https://github.com/Ry3nZhao/FreeDrop/releases/latest/download/latest.json`。
  - GitHub 的 `releases/latest` **只指向最新的非预发布、非草稿 Release**，所以正式版渠道是天然的，不需要任何服务器。
  - 全程 HTTPS：先到 github.com，再 302 跳到 objects.githubusercontent.com。插件在生产环境强制 TLS。
- **附件：** 每个 Release 多挂几个文件：
  - `latest.json`：桌面清单；
  - `latest.json.sig`：清单的签名，见 2.4；
  - `latest-android.json` 和 `latest-android.json.sig`：Android 清单，见第 3 节；
  - 各平台安装包对应的 `.sig`。

- **测试版渠道（已定，Q3）：** 就是 GitHub 的 prerelease。
  - 设置里勾选“接收测试版”的用户，改用 GitHub API `https://api.github.com/repos/Ry3nZhao/FreeDrop/releases?per_page=20` 列出最近的 Release。
  - 跳过草稿，在**带有 `latest.json` 附件**的 Release 里取版本号最高的一个，正式版和预发布都算。这样测试版用户也能收到之后发的正式版。
  - 然后从那个 Release 的附件地址下载清单和签名，后续流程与正式版渠道完全相同。
  - API 的响应没有签名，只用来找附件地址；真正被信任的是签过名的清单（2.4）。
  - 不带令牌时 API 限流是每个 IP 每小时 60 次，每天检查一次远远够用。

### 2.3 清单格式

沿用插件的静态 JSON 格式（必填：`version`、`platforms.<key>.url`、`platforms.<key>.signature`）：

```jsonc
{
  "version": "1.2.0",
  "notes": "Release 页面正文的前 N 行，或一句话摘要",
  "pub_date": "2026-12-20T12:00:00Z",
  "platforms": {
    "windows-x86_64":      { "url": ".../FreeDrop_1.2.0_x64-setup.exe",            "signature": "<.sig 文件内容>" },
    "windows-x86_64-nsis": { "url": ".../FreeDrop_1.2.0_x64-setup.exe",            "signature": "…" },
    "windows-x86_64-msi":  { "url": ".../FreeDrop_1.2.0_x64_en-US.msi",            "signature": "…" },
    "darwin-aarch64":      { "url": ".../FreeDrop_1.2.0_aarch64.app.tar.gz",       "signature": "…" },
    "darwin-x86_64":       { "url": ".../FreeDrop_1.2.0_universal.app.tar.gz",     "signature": "…" },
    "linux-x86_64":        { "url": ".../FreeDrop_1.2.0_amd64.AppImage",           "signature": "…" }
  }
}
```

说明：

- `signature` 是 `.sig` 文件的**内容**，不是路径或 URL。
- macOS 的 Apple Silicon 用 aarch64 包。Intel 机器用 universal 包，因为没有单独的 x86_64 包。
- **带安装方式后缀的键**（`-nsis`、`-msi`）：
  - 插件 2.10 的更新日志说已支持区分各种安装方式，但官方文档没写插件怎么按安装方式选键。**实现时要先用真包核实。**
  - 核实之前，FreeDrop 自己判断安装方式（2.5），然后通过 `updater_builder().target(...)` 显式指定键名。这样无论插件默认行为如何，都不会让 MSI 用户装上 NSIS 包（那样“程序和功能”里会出现两份 FreeDrop）。
- 清单由 CI 脚本生成（第 6 节），不手写。

### 2.4 签名与验签

**签名（CI）：**

- 构建时设置 `TAURI_SIGNING_PRIVATE_KEY` 和 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`。Tauri CLI 会为每个可更新的安装包生成 `.sig`（minisign 格式，Ed25519）。
- 清单生成后，再用 `tauri signer sign` 给 `latest.json` 签一次，得到 `latest.json.sig`。

**验签（客户端）：** 按顺序做三层：

1. **清单签名**（FreeDrop 自己加的一层）。
   - 插件本身只验安装包，不验清单。
   - FreeDrop 先自己下载 `latest.json` 和 `latest.json.sig`，用内置公钥验签（`minisign-verify` crate，纯 Rust、无依赖）。
   - 再把插件 `check()` 返回的 `version`、`download_url`、`signature` 与已验签的清单逐项比对。任何一项不一致，就当作被篡改，放弃这次更新。
   - 这样“只信任签名清单”就成立，同时堵住“中间人把 version 改大、URL 指向一个旧的但有合法签名的安装包”这种回滚攻击。
2. **版本绑定。**
   - 安装包 `.sig` 的“受信注释”里带着文件名（例如 `file:FreeDrop_1.2.0_x64-setup.exe`），而且这一行也在签名覆盖范围内。
   - FreeDrop 校验文件名里的版本号等于清单的 `version`。
   - 插件 2.14 的更新日志提到新增 `Update::verify` 和“签名绑定版本”的策略。实现时如果确认它做的是同一件事，就直接用它，省掉自写的这一步。
3. **安装包签名。** 插件下载后用 `plugins.updater.pubkey` 验签，验不过就拒绝安装。这一步官方不允许关闭。

**公钥：** 写死在 `tauri.conf.json`，随应用一起签名分发。私钥只存在于用户的离线备份和 GitHub Secrets 里。

### 2.5 各平台情况

先判断“这份 FreeDrop 是怎么装的”，再决定能不能自动装：

| 运行方式 | 怎么判断 | 更新方式 |
|---|---|---|
| Windows NSIS（`*-setup.exe`） | 插件或 Tauri 提供的安装方式信息；没有的话，查 `HKCU\…\Uninstall` 下 NSIS 写的卸载项 | **自动安装** |
| Windows MSI | 同上，查 MSI 产品码 | **自动安装**，会弹 UAC |
| Windows 直接运行的 exe（自己编的、CLI） | 以上都不是 | 只提示 |
| macOS `.app`（从 dmg 拖进去的） | 平台本身 | **只提示**（已定，Q6 暂缓：等用户在专用 Mac 上理顺发布流程后再决定） |
| Linux AppImage | 环境变量 `APPIMAGE` 存在 | **自动安装** |
| Linux deb | 不是 AppImage，且程序位于 `/usr/bin` | **应用内安装**（已定，Q5）：插件经 pkexec 弹出管理员密码框后调用 dpkg。所以 deb 的安装总要用户点一下，不会在退出时静默安装 |
| Linux rpm | 目前不打 rpm 包 | 预留，与 deb 相同 |
| 命令行工具 `freedrop` | — | 不检查。以后可以加 `freedrop --check-update`，不在本期 |

**Windows（NSIS / MSI）：**

- `installMode: "passive"`：只显示一个进度条，不需要点任何按钮，这也是官方默认推荐。
- 安装器运行时应用会被强制退出，这是 Windows 安装器的限制。所以：
  - **有传输正在进行时不允许开始安装**，按钮变灰并说明原因；
  - 在 `on_before_exit` 里停掉网络节点、保存设置。
- 两种安装包的区别：
  - NSIS 默认按当前用户安装（`currentUser`），**不需要管理员权限**；
  - MSI 是按机器安装，**会弹 UAC**。用户点“否”就安装失败，旧版保持不变。
- 安装包没有 Authenticode 签名。不过更新是应用自己下载的，文件不带“网络标记”（Mark of the Web），**预计**不会触发 SmartScreen。**未测。**
- 我遇到 UAC 弹窗会停下来汇报，不会自己点。

**macOS（`.app.tar.gz`，包没有公证）：**

- 插件下载 `.app.tar.gz`，验签后原子替换 `/Applications/FreeDrop.app`。插件 2.13.2 起，替换失败会恢复旧版。
- 预期的后果（**均未测**，实现后要在用户的 M1 Mac 上实测）：
  1. **Gatekeeper：** 应用自己下载的文件不带隔离属性（`com.apple.quarantine`），**预计**更新后启动不会再弹“无法验证开发者”。首次安装时用户已经按 `MACOS.md` 放行过一次。
  2. **权限（TCC）：**
     - 现在是 ad-hoc 签名（`signingIdentity: "-"`），没有 Team ID，系统按代码哈希认这个应用。
     - 每个新版本的哈希都不同，所以**每次更新后，蓝牙、本地网络等权限很可能要重新授予**；最坏的情况是旧授权条目残留，导致新版本静默失败。
     - 这是不公证带来的主要代价。界面上要提示：“更新后如果搜不到设备，请到 系统设置 → 隐私与安全性 重新允许”。
  3. 如果 `/Applications` 对当前用户不可写（非管理员账户），插件 2.5 起有专门的处理，可能会要求输入管理员密码。
  4. 以后配好 Apple 密钥、改成 Developer ID 签名的那一次更新，TCC 也会重新询问一次；之后就稳定了。
- 建议：macOS 的自动安装先在用户的 Mac 上实测通过再打开。没测通之前，macOS 退回“只提示”。

**Linux：**

- **AppImage：** 插件直接替换 `$APPIMAGE` 指向的文件。要求这个文件对当前用户可写，例如放在 `~/Applications` 下。不可写时插件会报错，FreeDrop 就退回“只提示”。
- **deb 和 rpm（已定，Q5：应用内安装）：**
  - 插件 2.10 起支持装 deb/rpm，经 pkexec 取得 root。
  - 清单里用 `linux-x86_64-deb` 键，签名文件是 deb 的 `.sig`。如果 Tauri CLI 不给 deb 生成 `.sig`，就由 CI 用 `tauri signer sign` 补签。
  - 安装总要用户输入管理员密码，所以即使开了“自动更新”，deb 也只自动下载，安装仍要用户点一下。
  - 项目目前不打 rpm（`bundles: deb,appimage`），所以 rpm 只是预留。

### 2.6 什么时候检查、界面怎么提示、能不能关

**检查时机：**

- 启动 60 秒后检查一次（避开启动高峰），之后应用运行期间每 24 小时检查一次。
- “设置 → 关于与更新 → 立即检查”：手动检查，不受开关影响。
- 上次检查的时间存在设置里。重启不会重置计时，所以频繁重启不会频繁请求。
- 请求只发往 github.com：
  - 不带设备标识，User-Agent 只写 `FreeDrop/<版本>`；
  - 不做任何统计。
  - README 的隐私说明里要写清楚。

**提示：**

- 发现新版本时：
  - 设置页顶部出现一条横幅：“FreeDrop 1.2.0 可用 · 查看更新内容 · 更新”。
  - 同时发一条系统通知（已有 `tauri-plugin-notification`），**每个版本只通知一次**。
- 点“更新”之后：
  1. 后台下载，显示进度；
  2. 验签；
  3. 按钮变成“重启并安装”；
  4. 用户点了才安装。
  - 不会在用户不知情的时候退出应用。
- “跳过这个版本”：不再为这个版本提醒，更高的版本照常提醒。
- 只提示的安装方式：横幅上的按钮是“前往下载”，打开 Release 页面。

**开关（已定）：**

- **首次启动时询问（Q4）：** 第一次打开窗口时弹出一张卡片：“要让 FreeDrop 每天检查一次更新吗？只会访问 github.com。”，选项是“检查”和“不检查”。
  - 用户选择之前**不发任何更新请求**。
  - 已有用户升级到这一版后，也会在第一次打开时被问一次。
- “设置 → 关于与更新”下有三个开关：
  - “自动检查更新”：值来自首次询问的答案，可以随时改。
  - “自动更新”（Q8）：默认关。
    - 打开后，发现新版本就在后台下载，并在**退出应用时静默安装**；下次启动就是新版本。
    - 关着的话，要点“重启并安装”。
    - 例外：Windows MSI 会弹 UAC，Linux deb 要输管理员密码，所以这两种在退出时不装，等用户点。macOS 本期只提示。Android 的系统总要用户确认，所以 Android 上“自动更新”的含义是：在不计流量的网络下自动下载，下载完通知用户去点安装。
  - “接收测试版”（Q3）：默认关，见 2.2。
- 关掉“自动检查更新”后**不发任何更新相关的网络请求**，只有手动点“立即检查”才会请求。
- 打包方以后如果要做发行版仓库的包，可以在构建时传一个编译开关（例如 `FREEDROP_DISABLE_UPDATER=1`），把整个检查都去掉。这是预留，不在本期。

---

## 3. Android：自更新（不走应用商店）

### 3.1 流程

```
检查（Kotlin，HTTPS）
  GET https://github.com/Ry3nZhao/FreeDrop/releases/latest/download/latest-android.json
  GET 同一位置的 latest-android.json.sig
  ↓
验清单（Rust，经 JNI）：用内置公钥验 minisign 签名
  ↓
比较：清单 versionCode > 当前 versionCode，否则视为没有更新
  ↓
提示（应用内横幅 + 通知；用户点“更新”才下载，移动数据下先显示大小）
  ↓
下载（Kotlin，HttpURLConnection）→ 应用私有目录 cacheDir/updates/FreeDrop_<ver>.apk
  ↓
校验，任何一步失败都删掉文件并报错：
  1. SHA-256 等于清单中的值
  2. 更新密钥签名（minisign，与桌面同一把公钥）通过，并且受信注释里的文件名与版本一致
  3. PackageManager.getPackageArchiveInfo(GET_SIGNING_CERTIFICATES)：
     - 包名是 app.freedrop.android
     - versionCode 等于清单中的值
     - 签名证书（或其轮换历史）包含当前已安装应用的证书
  ↓
安装：PackageInstaller 会话写入这份已校验的文件 → 系统弹出安装确认 → 用户点“更新”
```

`latest-android.json` 的格式（与桌面清单分开，避免插件对多余字段报错）：

```jsonc
{
  "version": "1.2.0",
  "version_code": 1002000,
  "min_sdk": 29,
  "notes": "…",
  "pub_date": "2026-12-20T12:00:00Z",
  "apks": [
    {
      "abi": "arm64-v8a",
      "url": "https://github.com/Ry3nZhao/FreeDrop/releases/download/v1.2.0/FreeDrop_1.2.0_android-arm64.apk",
      "size": 66887112,
      "sha256": "…",
      "signature": "<APK 的 minisign .sig 内容>"
    },
    {
      "abi": "universal",
      "url": ".../FreeDrop_1.2.0_android-universal.apk",
      "size": 114429186,
      "sha256": "…",
      "signature": "…"
    }
  ]
}
```

**选包（已定，Q10：arm64 包和通用包并存）：**

- 设备的首选 ABI（`Build.SUPPORTED_ABIS[0]`）是 `arm64-v8a`，并且清单里有这个 ABI 的包：用 arm64 包，体积小一半。
- 其他情况用 `universal` 包。
- 两种包的包名和签名相同，可以互相覆盖安装。
- 签名证书不写进清单，而是直接与已安装应用的证书比对（3.1 第 3 步），这样密钥轮换后也不用改清单格式。

**分工：**

- 签名验证放在 Rust 侧，复用桌面端的同一份验签代码（`minisign-verify`）。原因是 Android 10–12 的系统 Java 库没有可靠的 Ed25519 实现。
- 下载和安装放在 Kotlin 侧，不给 Android 的 Rust 库引入 HTTP 客户端，以免增大体积。

### 3.2 权限与系统设置

- **新增权限：** `<uses-permission android:name="android.permission.REQUEST_INSTALL_PACKAGES" />`。
  - 只在应用商店上架时才受审查，侧载没有问题。
- **“安装未知应用”的开关由用户自己在系统里打开：**
  - 安装前先调用 `packageManager.canRequestPackageInstalls()`。
  - 如果是 `false`，就说明原因，然后用 `Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES`（带 `package:app.freedrop.android`）把用户带到 FreeDrop 自己的那个开关。用户回到应用后再继续。
  - FreeDrop 不会、也不能替用户打开这个开关。

### 3.3 安装

- 用 `PackageInstaller.Session` 安装：
  - 系统返回 `STATUS_PENDING_USER_ACTION` 时，启动它给的确认界面；
  - 用户确认或取消的结果通过 `PendingIntent` 回到 FreeDrop。
- 第一次自更新时，“安装来源”记录的是浏览器、文件管理器或 adb，所以一定会弹确认。
  - Android 12 起，以后的更新可能允许 FreeDrop 免确认安装。
  - 本设计**不请求免确认**，因为用户已经点过“更新”，再确认一次也合理。
- **安装会结束 FreeDrop 进程**，包括前台服务和 FreeDrop 输入法：
  - 有传输正在进行时不允许开始安装；
  - 注册 `ACTION_MY_PACKAGE_REPLACED` 广播。更新完成后，如果用户原来开着“后台保持可见”，就重新拉起前台服务，避免更新后设备默默离线；
  - 如果正在用 FreeDrop 输入法，安装期间键盘会消失片刻，系统会在更新后重新绑定。**未测。**
- **厂商系统：** HyperOS / MIUI 有自己的安装器，可能会插入“安全检查”或要求登录小米账号才能装未知来源应用。这是系统行为，FreeDrop 只能在界面上说明。**未测**，实现后要在小米 15S Pro 上实测。
- **下载文件的清理：** 安装成功、失败或取消后都删掉。下次启动时也会清掉残留。

### 3.4 检查时机与开关

- 与桌面相同：
  - 应用进入前台时，距上次检查超过 24 小时才检查；
  - 设置里有“自动检查更新”开关和“立即检查”按钮。
- 只自动**检查**（几 KB），**不自动下载**。APK 大约 65 MB，要等用户点“更新”才下载。
- 不在后台定时检查，不为此加 WorkManager。

---

## 4. 签名前提：Android 迁移到正式签名

### 4.1 为什么必须先做

Android 只允许**签名证书相同**（或者新证书在旧证书的轮换链上）的 APK 覆盖安装。现状见 1.1：签名钥匙是一台电脑上自动生成的 debug 钥匙，CI 里也重建不出来。不先解决这个问题，Android 的自动更新就不成立。

### 4.2 三个方案

| | A. 密钥轮换（推荐） | B. 把 debug 钥匙直接当正式钥匙 | C. 换新钥匙，卸载重装一次 |
|---|---|---|---|
| 做法 | 新生成一把正式钥匙。用 `apksigner rotate` 生成一份“轮换记录”（lineage），由旧的 debug 钥匙签名，证明新钥匙是它的继任。之后的 APK 用新钥匙签名，并带上这份记录 | 把现在的 `debug.keystore` 放进 Secrets，CI 用它签 release 包 | 新钥匙，不做轮换 |
| 已安装用户 | **直接覆盖升级，数据保留**。条件：Android 9+（minSdk 29 已满足） | 直接覆盖升级，数据保留 | **必须卸载重装一次，本地数据全丢**：身份密钥（其他设备会把它当成新设备）、已配对 / 信任的设备、设置、输入法词频 |
| 一次性成本 | 用户在本机执行一条 `apksigner rotate`；CI 签名步骤稍复杂 | 最低 | 发一版“请卸载后重装”的说明，所有用户手动迁移 |
| 长期 | 正规的正式钥匙，证书名是 FreeDrop | 证书写着 `CN=Android Debug`，密码是公开的 `android`，安全性全靠这个文件不外泄；不好看，也不规范 | 正规 |
| 风险 | 轮换在 Android 9+ 上是系统功能，但 FreeDrop 没实测过。**要在真机上先验证一次 1.1.0 → 轮换后的测试包能覆盖安装**（由用户装，我不往手机装东西） | 低 | 用户流失、数据丢失 |

**推荐 A。** 如果 A 在真机验证中出问题，退到 B，不选 C。

### 4.3 方案 A 的细节

**（1）一次性，由用户在本机执行。** 先生成正式钥匙，命令见 4.4。然后生成轮换记录：

```powershell
& "$env:ANDROID_HOME\build-tools\36.0.0\apksigner.bat" rotate --out freedrop.lineage --old-signer --ks "$env:USERPROFILE\.android\debug.keystore" --ks-key-alias androiddebugkey --ks-pass pass:android --new-signer --ks freedrop-release.jks --ks-key-alias freedrop
```

- 新钥匙的密码在执行时交互输入，不写在命令里。
- `freedrop.lineage` 里只有两张证书和一个签名，**不含私钥**，可以提交进仓库，例如放在 `apps/desktop/src-tauri/gen/android/signing/freedrop.lineage`。

**（2）每次发布（CI）：**

1. Gradle 构建**未签名**的 release APK。
2. `zipalign`。
3. 用 `apksigner sign` 签名：

```bash
apksigner sign \
  --ks debug.keystore --ks-key-alias androiddebugkey --ks-pass env:ANDROID_OLD_KEYSTORE_PASSWORD \
  --next-signer --ks release.jks --ks-key-alias "$ANDROID_KEY_ALIAS" --ks-pass env:ANDROID_KEYSTORE_PASSWORD \
  --lineage freedrop.lineage --rotation-min-sdk-version 28 \
  --out FreeDrop_<ver>_android-arm64.apk unsigned-aligned.apk
apksigner verify --print-certs --verbose FreeDrop_<ver>_android-arm64.apk   # 检查轮换链
```

- `--rotation-min-sdk-version 28`：新版 apksigner 默认只在 Android 13+ 上启用轮换（v3.1）。我们需要在 Android 10–12 上也生效，所以显式写 28。
- 按 apksigner 官方的轮换示例，签名时同时给出旧、新两把钥匙。这意味着 debug 钥匙也要放进 Secrets。
- 实现时核实：既然 minSdk ≥ 28，是否可以只用新钥匙加轮换记录签名。如果可以，debug 钥匙就只在生成轮换记录时用一次，不必长期放在 CI。
- 不走 Gradle 自带的 `signingConfigs`，因为它不支持轮换记录。

**（3）release 构建类型第一次投入使用，要补的事：**

- R8 开着，JNI 回调、AIDL、Shizuku 相关的类可能被裁掉。要补 keep 规则，或者先关掉 R8，等验证后再开。**推荐先关**，减少变量。
- `usesCleartextTraffic` 在 release 下是 `false`。要确认没有功能依赖明文 HTTP。
- 不再 `isDebuggable`：已安装的 debug 版可以被它覆盖，Android 不禁止。
- 文件名从 `*_android-arm64-debug.apk` 改成 `*_android-arm64.apk`。
- **生成 `tauri.properties`：** 这个文件被 gitignore 了，CI 里没有。不生成的话 versionCode 会变成 1，导致降级安装失败。CI 要从 `tauri.conf.json` 的版本号算出 versionCode，写进这个文件。

**（4）给旧用户的过渡：**

- 1.1.0 及以前没有更新功能，所以**第一版带更新功能的 APK 还得用户手动下载安装一次**。只要轮换生效，这一次是覆盖安装，数据保留。
- 之后的版本就能在应用里一键更新了。

### 4.4 需要用户生成并放进 GitHub Secrets 的项目

所有值由用户生成、保管、填写，Claude 不接触。

| Secret 名 | 内容 | 用途 |
|---|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | 更新私钥文件的**内容** | 给桌面安装包、两个清单、APK 签更新签名 |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | 上面私钥的密码 | 同上 |
| `ANDROID_KEYSTORE_BASE64` | `freedrop-release.jks` 的 Base64 | APK 正式签名 |
| `ANDROID_KEYSTORE_PASSWORD` | keystore 密码（PKCS12 下钥匙密码与它相同） | 同上 |
| `ANDROID_KEY_ALIAS` | 钥匙别名，例如 `freedrop`（不算机密，也可以放 Variables） | 同上 |
| `ANDROID_OLD_KEYSTORE_BASE64` | 开发机 `debug.keystore` 的 Base64（仅方案 A / B） | 轮换签名中的旧签名者 |
| `ANDROID_OLD_KEYSTORE_PASSWORD` | `android`（debug keystore 的默认密码，公开值，放 Secrets 只是为了统一） | 同上 |

**生成命令（PowerShell，在仓库外的安全目录执行）：**

```powershell
# 1. Tauri 更新密钥：会提示设置密码，生成 freedrop-updater.key（私钥）和 freedrop-updater.key.pub（公钥）
cd apps\desktop
pnpm tauri signer generate -w "$env:USERPROFILE\.tauri\freedrop-updater.key"
```

```powershell
# 2. Android 正式 keystore（PKCS12，RSA 4096，有效期 100 年）：会提示设置密码
& "$env:JAVA_HOME\bin\keytool.exe" -genkeypair -v -keystore freedrop-release.jks -storetype PKCS12 -alias freedrop -keyalg RSA -keysize 4096 -validity 36500 -dname "CN=FreeDrop, O=FreeDrop"
```

```powershell
# 3. 写入 Secrets（gh 会从标准输入读取值，不留在命令历史里）
Get-Content -Raw "$env:USERPROFILE\.tauri\freedrop-updater.key" | gh secret set TAURI_SIGNING_PRIVATE_KEY --repo Ry3nZhao/FreeDrop
```

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes("freedrop-release.jks")) | gh secret set ANDROID_KEYSTORE_BASE64 --repo Ry3nZhao/FreeDrop
```

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes("$env:USERPROFILE\.android\debug.keystore")) | gh secret set ANDROID_OLD_KEYSTORE_BASE64 --repo Ry3nZhao/FreeDrop
```

```powershell
gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD --repo Ry3nZhao/FreeDrop
```

密码类的 Secret（`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`、`ANDROID_KEYSTORE_PASSWORD`、`ANDROID_OLD_KEYSTORE_PASSWORD`）用上面最后一条这种不带值的写法，`gh` 会交互提示输入。`ANDROID_KEY_ALIAS` 同理。

**公钥：** 把 `freedrop-updater.key.pub` 的内容告诉 Claude（公钥不是机密），由 Claude 写进 `tauri.conf.json`。Android 端用的是同一把公钥。

**备份（务必做）：** 把以下文件离线备份两份，例如加密 U 盘加密码管理器：

- `freedrop-updater.key` 和它的密码；
- `freedrop-release.jks` 和它的密码；
- `debug.keystore`。

丢了它们的后果：

- 丢更新私钥：所有已安装的桌面版再也收不到自动更新，只能手动重装，换一把新公钥。
- 丢 Android 钥匙：所有用户卸载重装。

---

## 5. 安全

- **不做热更新：**
  - 不远程下发任何代码，包括 JS、WASM、Rust 动态库和词库以外的脚本。
  - 前端资源永远打包在应用里（Tauri 的 `frontendDist`）。
  - 每次变更都走“新版本安装包 → 系统安装”。
- **只信任签名清单：** 清单与安装包用同一把离线生成的 Ed25519 钥匙签名，客户端内置公钥（2.4、3.1）。
  - 清单验签失败、清单与插件结果不一致、受信注释里的版本对不上，都按“被篡改”处理：不安装，并在界面上显示“更新校验失败”。
- **拒绝降级：**
  - 桌面：只接受 `清单 version > 当前 version`（插件默认的比较方式，不覆盖它，也不开 `allowDowngrades`），版本号与签名绑定。
  - Android：要求 `version_code` 大于当前值。系统本身也拒绝 versionCode 降级。
  - 万一发布方出了坏版本，修复办法永远是“发更高的版本”，不让客户端回退。
- **HTTPS：** 所有端点都是 `https://github.com/...`；插件在生产环境强制 TLS，Android 侧也只允许 https。不开 `dangerousInsecureTransportProtocol`。
- **失败回退：**

| 失败点 | 结果 |
|---|---|
| 检查失败（断网、GitHub 不可达、限流） | 静默，下个周期再试；手动检查时显示错误 |
| 下载中断 | 删掉半截文件，可以重试；当前版本不受影响 |
| 验签 / 哈希 / 证书不对 | 删文件，报“校验失败”。同一版本在下个周期之前不再自动重试 |
| Windows 安装器失败或 UAC 被拒 | 旧版保持不变。NSIS 中途失败的极端情况下，可能需要重新下载安装包手动安装，界面给出 Release 链接 |
| macOS 替换失败 | 插件恢复旧 `.app` |
| Android 用户取消或安装失败 | `PackageInstaller` 是原子操作，旧版不受影响 |
| 发布了坏版本 | 维护者把那个 Release 改成预发布或删掉，`releases/latest` 自动回到上一个正式版。已更新的用户等修复版；未更新的不会再拿到坏版本 |

- **更新密钥与发布权限：**
  - 私钥只在 GitHub Secrets 和离线备份里。
  - Release workflow 只在推送 `v*` 标签时运行，并且发布成**草稿**。要等人工检查后点“发布”，`releases/latest` 才会指向新版本，见第 6 节。人工这一步就是最后一道闸门。
- **测试版渠道（已定，Q3：开，就用 GitHub prerelease）：**
  - 正式版渠道天然排除预发布；测试版渠道的取法见 2.2。
  - 预发布的版本号格式固定为 `X.Y.Z-pre.N`，N 取 1–8。CI 拒绝其他格式的标签。
  - **Android versionCode 新规则：** `主×1000000 + 次×1000 + 修订×10 + 序号`。预发布 pre.N 的序号取 N，正式版取 9。
    - 例子：`1.2.0-pre.1` → 1002001，`1.2.0` → 1002009，`1.2.1` → 1002019。
    - 新规则下的任何版本都大于已发布 1.1.0 的 1001000，可以平滑切换。
    - 这个值由 `scripts/android-build.mjs` 从 `tauri.conf.json` 的版本号算出，写进 `tauri.properties`。本地构建和 CI 都一样，不再依赖手工拷贝这个文件。
  - 桌面端用语义化版本比较，`1.2.0-pre.1 < 1.2.0`，所以正式版能自然覆盖同号的测试版。

---

## 6. CI 与发布流程改动清单（已实现，CI 尚未实际跑过）

| # | 改动 | 文件 |
|---|---|---|
| 1 | 依赖：`tauri-plugin-updater`、`reqwest`、`rustls`、`os_info`（仅桌面）；`minisign-verify`、`semver`、`sha2`、`regex`、`percent-encoding`（全平台）。更新命令都在 Rust 里，前端不直接调插件，所以不需要 capability 和 npm 包 | `Cargo.toml` |
| 2 | `plugins.updater`（pubkey、正式版 endpoint、`requireSignedVersion`、Windows `passive`）。`createUpdaterArtifacts` **不**写进基础配置，只在 CI 有私钥时用 `--config` 打开；`build.rs` 把 pubkey 编进程序，空着就是“没有更新密钥”的构建 | `tauri.conf.json`、`build.rs` |
| 3 | `Updater signing setup`：有私钥且有公钥才签；否则普通分支只警告，`release: true` 时报错 | `bundle.yml`、`.github/scripts/updater-signing.sh` |
| 4 | `Collect bundles` 多收集 `.sig`；macOS 的 `FreeDrop.app.tar.gz` 按版本和架构改名（两个 macOS 构建同名）；CLI 没签的安装包（可能是 `.deb`）由 `sign-missing` 补签，带 `--app-version` | 同上 |
| 5 | **Android job**（ubuntu）：JDK 17、SDK 36、NDK 30.0.16248370、四个 Rust 目标；`android-build.mjs --release` 先打 arm64 再打 universal；`zipalign -P 16`；`apksigner sign`（旧、新两把钥匙 + 轮换记录，`--rotation-min-sdk-version 28`），verify 并打印 lineage；再签更新签名。缺 Secret 时出 `-unsigned.apk` 并警告 | `bundle.yml`、`.github/scripts/android-signing.sh` |
| 6 | `android-build.mjs` 写 `tauri.properties`（versionName、versionCode）；release 构建类型不配签名（输出未签名 APK），R8 先关 | `scripts/android-build.mjs`、`build.gradle.kts` |
| 7 | **`release.yml`**（`v*` 标签）：检查标签格式、与 `tauri.conf.json` 一致、公钥与轮换记录存在 → 以 `workflow_call` 调 `bundle.yml`（`release: true`，`secrets: inherit`）→ 生成并签名清单、`SHA256SUMS.txt` → `gh release create --draft`（测试版加 `--prerelease`）。发版说明取 `docs/release-notes/<版本>.md`，没有就用 GitHub 自动生成 | `.github/workflows/release.yml` |
| 8 | **清单生成脚本**：按文件名找齐 8 个安装包和各自的 `.sig`，检查每个签名的受信注释里 `version:` 等于本次版本（APK 还要求 `file:` 等于文件名），写 `latest.json` 与 `latest-android.json`。清单签名在 workflow 里做 | `.github/scripts/make-update-manifest.mjs` |
| 9 | macOS 的 `freedrop` 命令行工具改名为 `freedrop-macos-aarch64` 挂进草稿；Windows 命令行工具仍需手工上传 | `release.yml` |
| 10 | 发版文档：一次性准备（生成钥匙、轮换记录、Secrets、公钥、备份、真机覆盖安装验证）、发版步骤、草稿检查清单、撤回坏版本 | `docs/RELEASING.md` |
| 11 | Rust：`update/verify.rs`（验签、清单、测试版选取、APK 选取与校验、versionCode）、`update/mod.rs`（检查、下载、安装、退出时安装、传输中禁止安装、通知）、`feedback.rs`；设置项 `updateCheck`（首次为空，问一次）、`updateAuto`、`updateBeta`、上次检查时间、跳过的版本 | `src-tauri/src/` |
| 12 | 前端：设置页“关于与更新”（状态、进度、三个开关、反馈）、首次启动询问、设置标签上的提示点、反馈预览；中英文文案 | `UpdateSection.vue`、`FeedbackSheet.vue`、`App.vue`、`i18n/*` |
| 13 | Android：`REQUEST_INSTALL_PACKAGES`；`Updater.kt`（下载、读 APK 包名/versionCode/签名、PackageInstaller、通知、诊断）；`MY_PACKAGE_REPLACED` 接收器；Ed25519 验签在 Rust 里做 | `AndroidManifest.xml`、`Updater.kt`、`android.rs` |
| 14 | README 隐私说明（中英） | `README.md`、`README.en.md` |

**与 2.3 的差异：** 没有用 `updater_builder().target(...)`。插件 2.14 会先查 `{os}-{arch}-{安装方式}` 再查 `{os}-{arch}`，安装方式来自打包时写进程序的标记；清单里两种键都写了，MSI 用户拿到的是 `-msi` 那一条。仍需用真包确认（第 12 节）。

发版流程改动前后的对比：

- **现在：** 推 `claude/release-*` 分支 → 下载 artifact → 本地打 APK → 手工 `gh release create`。
- **以后：**
  1. 合并到 master；
  2. 打 `vX.Y.Z` 标签并推送；
  3. CI 产出一个附件齐全的草稿 Release；
  4. 人工核对（附件、清单版本、`SHA256SUMS`），在一台旧版机器上试一次检查更新；
  5. 点“发布”。用户从这一刻开始收到更新。

---

## 7. 工作量估计（粗估，单人工作日，已按决定调整）

| 块 | 估计 | 备注 |
|---|---|---|
| Android 正式签名迁移（轮换记录、CI Android job、arm64 与通用两种包、release 构建跑通、R8 / 明文 HTTP 检查、新 versionCode 规则） | 2.5 | 外加用户在真机上验证覆盖安装的时间 |
| 桌面更新（插件接入、清单验签、安装方式识别、测试版渠道、自动更新与退出时静默安装、deb 经 pkexec 安装、首次询问、设置项、界面） | 3 | |
| Android 自更新（Kotlin 下载与安装、按 ABI 选包、JNI 验签、界面、更新后重启服务） | 2 | |
| 问题反馈（预填 issue、诊断摘要与脱敏） | 0.5 | |
| CI：release workflow、清单脚本、草稿发布 | 1 | |
| 实测：Windows NSIS / MSI、Linux AppImage / deb、Android（含 HyperOS），以及一次完整的“旧版 → 新版”演练 | 1.5–2 | 要用户的 Linux 机器和手机配合；macOS 本期只提示，只需确认提示正常 |
| **合计** | **约 10.5–11** | 一次做完（Q2） |

---

## 8. 决定（2026-12-05 用户拍板）

| # | 问题 | 决定 |
|---|---|---|
| Q1 | Android 签名怎么迁移 | **A 密钥轮换。** 由用户在真机上装测试包，验证覆盖安装 |
| Q2 | 分不分期 | **一次做完** |
| Q3 | 是否开预发布渠道 | **开，就用 GitHub 的 prerelease。** 设置里可选“接收测试版”；versionCode 新规则见第 5 节。同时完善问题反馈，见第 10 节 |
| Q4 | 自动检查的默认值 | **首次启动时询问** |
| Q5 | Linux deb 怎么更新 | **应用内安装**，经 pkexec 弹管理员密码 |
| Q6 | macOS 自动安装 | **暂缓。** 等用户在一台专门的 Mac 上理顺发布流程后再定；在那之前 macOS 只提示去下载 |
| Q7 | MSI 用户的更新 | **继续用 MSI 升级**（会弹 UAC） |
| Q8 | 退出时是否安装已下载的更新 | **开了“自动更新”就在退出时静默安装；关着就要点“重启并安装”。** MSI、deb、Android 的例外见 2.6 |
| Q9 | 是否保留“草稿 → 发布” | **保留** |
| Q10 | Android 是否加通用 APK | **加。** 通用包（四个 ABI）与 arm64 包并存，清单按 `abi` 字段选包 |

## 9. 不在本期 / 待办

- **应用内直接提交问题反馈**：与用户的个人站联动后再做。本期只做“在浏览器打开预填好的 GitHub issue”（第 10 节）。
- **macOS 自动安装**（Q6 暂缓）：用户换一台专门的 Mac 理顺发布流程（含公证）后再定。
- 增量更新（差分包）。
- 应用商店上架（Play、F-Droid）。F-Droid 自己构建、自己签名，届时要关掉应用内更新。
- 命令行工具自更新。
- Windows Authenticode 签名、macOS 公证。两者独立推进；公证配好后，macOS 的自动更新体验会好很多（不再反复要权限）。

## 10. 问题反馈：预填的 GitHub issue（已定，Q3 补充）

- 入口：“设置 → 关于与更新 → 反馈问题”。点了之后，在系统浏览器打开 `https://github.com/Ry3nZhao/FreeDrop/issues/new?template=bug_report.yml&…`，用 issue 表单的预填参数填好以下字段：
  - `version`：版本号、渠道（正式版或测试版）、安装方式，例如 `1.2.0（正式版，NSIS）`；
  - `devices`：本机的平台和系统版本，例如 `Windows 11 (10.0.26100), x86_64`；
  - `logs`：脱敏后的诊断摘要。
- `what` 和 `steps` 两栏留空，由用户自己写。提交按钮在 GitHub 页面上，由用户自己点；FreeDrop 不代替用户提交，也不需要用户在应用里登录。
- **诊断摘要的内容**（只取应用自己知道的状态，不读其他应用的数据）：
  - 可见性模式、在线设备数和已配对设备数；
  - 剪贴板共享的状态、后端和原因，蓝牙发现的模式和支持情况；
  - 上次更新检查的时间和错误；
  - 桌面端：`startup-error.log` 的最后几行；
  - Android：本进程 logcat 里最近的警告和错误行。读本进程的日志不需要任何权限。
- **脱敏规则**（发出前在本机完成）：
  - 替换成占位符：IPv4 / IPv6 地址、MAC 地址、邮箱、文件路径、本机名称和所有已知设备的名称、16 位以上的十六进制串（设备 ID、密钥指纹等）、引号里的内容（文件名、剪贴板预览）；
  - 永远不包含：身份密钥、配对码、剪贴板内容、文件内容；
  - 总长度截断到约 4000 个字符，保证 URL 不超长。
- 浏览器打开前，应用会先显示将要预填的文本，用户确认后再打开。

## 11. 需要用户执行的步骤

清单单独放在 `docs/RELEASING.md` 的“一次性准备”一节：生成钥匙、生成轮换记录、写入 Secrets、把公钥写进 `tauri.conf.json`、备份、在真机上验证覆盖安装。本文第 4.3、4.4 节是这些步骤的原理说明。公钥由用户自己写入（RELEASING.md 1.2 有一条命令），不经过 Claude。

## 12. 已实现但还没验证的部分

本机验证过的：Rust 单元测试（验签、清单、测试版选取、APK 选取与校验、versionCode、脱敏、URL 编码），桌面 clippy，前端类型检查与构建，演示后端下的界面流程，清单生成脚本（用临时测试密钥签的假文件）。

还没验证的：

- **轮换签名的覆盖安装**：要用户在真机上做（RELEASING.md 1.7）。也包括“只用新钥匙 + 轮换记录签名是否够用”（4.3），目前按官方示例两把都用。
- **CI 从未跑过**：`bundle.yml` 的更新签名步骤、Android job（Linux 上的 `android-build.mjs --release`、`zipalign -P 16`、`apksigner`）、`release.yml` 全程。workflow 只做过 YAML 解析检查，没有跑 actionlint。
- **Tauri CLI 的签名产物**：`.deb` 是否自带 `.sig`（没有就补签），macOS `.app.tar.gz` 的路径。
- **插件按安装方式选键**（第 6 节末尾），以及 NSIS 用 `/S` 静默安装时与 `passive` 的 `/P` 并存是否正常。
- **Android 实机**：`getPackageArchiveInfo` 对未安装 APK 读签名历史、PackageInstaller 确认框（HyperOS）、“安装未知应用”授权后返回、`MY_PACKAGE_REPLACED`、下载通知；关掉 R8 的 release 构建能否正常运行（第一次用 release 构建类型）。
- **桌面实机**：真实的检查、下载、“重启并安装”和退出时安装；deb 通过 pkexec 安装；AppImage 替换。
- **macOS**：只显示“去下载”，没在 Mac 上看过。
