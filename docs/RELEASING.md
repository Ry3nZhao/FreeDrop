# 发版流程

FreeDrop 的发版是“推标签 → CI 出草稿 → 人工检查 → 点发布”。用户从点“发布”的那一刻开始收到更新。

设计和原理见 [UPDATER-DESIGN.md](UPDATER-DESIGN.md)。本文只写要做的事。

- 第 1 节是**一次性准备**，由仓库所有者在自己的电脑上执行。所有钥匙和密码都只在你的电脑、GitHub Secrets 和离线备份里，不经过任何别人（包括 Claude）。
- 第 2 节起是每次发版的步骤。

---

## 1. 一次性准备

做完这一节之前，`release.yml` 会在第一步就停下，并说明缺什么。

下面的命令都是 PowerShell，在一个安全目录里执行，例如仓库外的 `$env:USERPROFILE\freedrop-keys`。生成的私钥文件不要提交进仓库。
也可以把密钥放在仓库根目录的 `.secrets/` 里：这个目录已被 git 忽略，不会被提交。这时把下面命令里的 `$env:USERPROFILE\freedrop-keys` 换成这个目录。

```powershell
New-Item -ItemType Directory -Force "$env:USERPROFILE\freedrop-keys"
```

```powershell
Set-Location "$env:USERPROFILE\freedrop-keys"
```

### 1.1 生成 Tauri 更新密钥

会提示设置密码。生成 `freedrop-updater.key`（私钥）和 `freedrop-updater.key.pub`（公钥）。

```powershell
npx --yes @tauri-apps/cli@^2 signer generate -w "$env:USERPROFILE\freedrop-keys\freedrop-updater.key"
```

### 1.2 把公钥写进 `tauri.conf.json`

公钥不是机密，会随应用一起分发。桌面和 Android 用的是同一把。在仓库根目录执行（把路径换成你的仓库位置）：

```powershell
node -e "const fs=require('fs');const p='apps/desktop/src-tauri/tauri.conf.json';const c=JSON.parse(fs.readFileSync(p,'utf8'));c.plugins.updater.pubkey=fs.readFileSync(process.argv[1],'utf8').trim();fs.writeFileSync(p,JSON.stringify(c,null,2)+'\n')" "$env:USERPROFILE\freedrop-keys\freedrop-updater.key.pub"
```

然后用 `git diff` 确认只改了 `pubkey` 这一行，再提交。

也可以交给维护者代为写入和提交：把 `freedrop-updater.key.pub` 的位置告诉维护者即可。只交公钥文件，私钥 `freedrop-updater.key` 和密码不交给任何人。

公钥写进去以后，本地构建的版本也能检查更新。没有公钥的构建（例如 fork）在设置里显示“这个版本没有内置更新密钥”，其余功能不受影响。

### 1.3 生成 Android 正式 keystore

PKCS12，RSA 4096，有效期 100 年。会提示设置密码（PKCS12 下钥匙密码与 keystore 密码相同）。

```powershell
& "$env:JAVA_HOME\bin\keytool.exe" -genkeypair -v -keystore freedrop-release.jks -storetype PKCS12 -alias freedrop -keyalg RSA -keysize 4096 -validity 36500 -dname "CN=FreeDrop, O=FreeDrop"
```

### 1.4 生成轮换记录（lineage）

1.1.0 及以前的 APK 都是用开发机的 `debug.keystore` 签的。轮换记录证明新钥匙是它的继任者，这样已安装的用户可以直接覆盖安装，数据保留（UPDATER-DESIGN.md 4.3，方案 A）。

先确认 debug keystore 就是签 1.1.0 的那一把（证书 SHA-256 应以 `f4dda471` 开头、以 `c25aee` 结尾）：

```powershell
& "$env:JAVA_HOME\bin\keytool.exe" -list -v -keystore "$env:USERPROFILE\.android\debug.keystore" -alias androiddebugkey -storepass android | Select-String "SHA256"
```

再生成轮换记录。会提示输入新 keystore 的密码：

```powershell
& "$env:ANDROID_HOME\build-tools\36.0.0\apksigner.bat" rotate --out freedrop.lineage --old-signer --ks "$env:USERPROFILE\.android\debug.keystore" --ks-key-alias androiddebugkey --ks-pass pass:android --new-signer --ks freedrop-release.jks --ks-key-alias freedrop
```

检查：应列出两张证书，第一张是 debug（`f4dda471…`），第二张是新钥匙。

```powershell
& "$env:ANDROID_HOME\build-tools\36.0.0\apksigner.bat" lineage --in freedrop.lineage --print-certs
```

`freedrop.lineage` 里只有两张证书和一个签名，不含私钥，**要提交进仓库**：

```powershell
Copy-Item freedrop.lineage <仓库路径>\apps\desktop\src-tauri\gen\android\signing\freedrop.lineage
```

也可以交给维护者代为复制和提交：把 `freedrop.lineage` 的位置告诉维护者即可，维护者提交前会用上面的 `lineage --print-certs` 核对第一张证书。只交 `freedrop.lineage`，`freedrop-release.jks`、`debug.keystore` 和密码不交给任何人。

### 1.5 写入 GitHub Secrets

`gh` 从标准输入读取值，不会留在命令历史里。不带值的写法会交互提示输入。

| Secret | 内容 |
|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | `freedrop-updater.key` 文件的**内容** |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | 1.1 设的密码 |
| `ANDROID_KEYSTORE_BASE64` | `freedrop-release.jks` 的 Base64 |
| `ANDROID_KEYSTORE_PASSWORD` | 1.3 设的密码 |
| `ANDROID_KEY_ALIAS` | `freedrop` |
| `ANDROID_OLD_KEYSTORE_BASE64` | `debug.keystore` 的 Base64 |
| `ANDROID_OLD_KEYSTORE_PASSWORD` | `android`（debug keystore 的默认密码） |

```powershell
Get-Content -Raw "$env:USERPROFILE\freedrop-keys\freedrop-updater.key" | gh secret set TAURI_SIGNING_PRIVATE_KEY --repo Ry3nZhao/FreeDrop
```

```powershell
gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD --repo Ry3nZhao/FreeDrop
```

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes("$env:USERPROFILE\freedrop-keys\freedrop-release.jks")) | gh secret set ANDROID_KEYSTORE_BASE64 --repo Ry3nZhao/FreeDrop
```

```powershell
gh secret set ANDROID_KEYSTORE_PASSWORD --repo Ry3nZhao/FreeDrop
```

```powershell
gh secret set ANDROID_KEY_ALIAS --repo Ry3nZhao/FreeDrop
```

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes("$env:USERPROFILE\.android\debug.keystore")) | gh secret set ANDROID_OLD_KEYSTORE_BASE64 --repo Ry3nZhao/FreeDrop
```

```powershell
gh secret set ANDROID_OLD_KEYSTORE_PASSWORD --repo Ry3nZhao/FreeDrop
```

检查（只列名字，不显示值）：

```powershell
gh secret list --repo Ry3nZhao/FreeDrop
```

### 1.6 备份（务必做）

离线备份两份，例如加密 U 盘和密码管理器：

- `freedrop-updater.key` 和它的密码；
- `freedrop-release.jks` 和它的密码；
- `debug.keystore`；
- `freedrop.lineage`（仓库里也有一份）。

丢了的后果：

- 丢更新私钥：已安装的桌面版和 Android 版都收不到应用内更新，只能手动重装换了公钥的新版本。
- 丢 Android 钥匙：所有 Android 用户只能卸载重装，数据丢失。

### 1.7 在真机上验证覆盖安装（第一次正式发版之前）

目的：确认带轮换记录签名的 APK 能直接覆盖手机上现有的 1.1.0（debug 签名），数据保留。

1. 手机上保持现在装着的 1.1.0，记下“我的设备”里有哪些设备。
2. 在仓库里构建未签名的 release APK（arm64）：

   ```powershell
   node apps/desktop/scripts/android-build.mjs --release --targets aarch64
   ```

3. 对齐并签名（与 CI 相同的命令；会提示两次密码，先 debug 的 `android`，再新 keystore 的）：

   ```powershell
   & "$env:ANDROID_HOME\build-tools\36.0.0\zipalign.exe" -P 16 -f 4 apps\desktop\src-tauri\gen\android\app\build\outputs\apk\arm64\release\app-arm64-release-unsigned.apk "$env:TEMP\freedrop-aligned.apk"
   ```

   ```powershell
   & "$env:ANDROID_HOME\build-tools\36.0.0\apksigner.bat" sign --ks "$env:USERPROFILE\.android\debug.keystore" --ks-key-alias androiddebugkey --next-signer --ks "$env:USERPROFILE\freedrop-keys\freedrop-release.jks" --ks-key-alias freedrop --lineage apps\desktop\src-tauri\gen\android\signing\freedrop.lineage --rotation-min-sdk-version 28 --out "$env:TEMP\freedrop-rotated.apk" "$env:TEMP\freedrop-aligned.apk"
   ```

4. 覆盖安装（`-r`，**不要**先卸载）：

   ```powershell
   adb install -r "$env:TEMP\freedrop-rotated.apk"
   ```

5. 打开 FreeDrop：版本号仍显示 1.1.0（versionCode 已变成 1001009），“我的设备”应与第 1 步一致，和已配对的电脑传一个文件试试。

如果第 4 步报 `INSTALL_FAILED_UPDATE_INCOMPATIBLE`，说明轮换没有生效：**不要发版**，保留输出，回来排查。

---

## 2. 每次发版

### 2.1 改版本号

版本号格式只能是 `X.Y.Z`（正式版）或 `X.Y.Z-pre.N`（测试版，N 为 1–8）。以下文件里的版本号一起改：

- `apps/desktop/src-tauri/tauri.conf.json`（CI 以它为准）
- `apps/desktop/src-tauri/Cargo.toml`、`Cargo.toml`（根目录）、`apps/desktop/package.json`
- 两个 `Cargo.lock`（本地构建一次就会跟着更新）

Android 的 versionCode 由版本号算出（主×1000000 + 次×1000 + 修订×10 + 序号；测试版序号为 N，正式版为 9），不用手改。

### 2.2 写发版说明（可选）

`docs/release-notes/<版本号>.md`，例如 `docs/release-notes/1.2.0.md`。有这个文件时：

- 它就是 Release 页面的正文；
- 它的前 12 个非空行会写进更新清单，应用里“更新内容”下面显示这几行。

没有这个文件时，Release 正文用 GitHub 自动生成的提交列表，应用里不显示说明。

### 2.3 合并、打标签

```powershell
git switch master
```

```powershell
git tag v1.2.0
```

```powershell
git push origin v1.2.0
```

标签推上去后，`Release` workflow 会：

1. 检查标签格式、与 `tauri.conf.json` 是否一致、公钥和轮换记录是否在；
2. 调用 `Bundle` 构建所有平台（缺任何一个签名 Secret 都会失败，而不是出一个没签名的包）；
3. 生成并签名 `latest.json`、`latest-android.json`，生成 `SHA256SUMS.txt`；
4. 建一个**草稿** Release（测试版标签自动标成预发布），挂上全部文件。

### 2.4 检查草稿

在 GitHub 的 Releases 页面打开草稿，逐项确认：

- [ ] 附件齐全：Windows 的 `-setup.exe` 和 `.msi`，Linux 的 `.AppImage` 和 `.deb`，macOS 的两个 `.dmg` 和两个 `.app.tar.gz`，Android 的 `android-arm64.apk` 和 `android-universal.apk`；每个安装包都有对应的 `.sig`。
- [ ] `latest.json`、`latest.json.sig`、`latest-android.json`、`latest-android.json.sig`、`SHA256SUMS.txt` 都在。
- [ ] 打开 `latest.json` 和 `latest-android.json`，`version` 是这次的版本号，`version_code` 符合规则。
- [ ] 测试版：草稿标着 “Pre-release”；正式版：没有标。
- [ ] 下载 arm64 APK，在手机上用“检查更新”之外的方式先装一次试试（可选，见 2.6）。

### 2.5 发布

点 “Publish release”。

- 正式版：`releases/latest` 立刻指向它，所有开着“自动检查更新”的用户在 24 小时内看到更新。
- 测试版：只有打开“接收测试版”的用户会看到。

### 2.6 发布后验证

在一台装着上一个版本的机器上，设置 → 关于与更新 → “检查更新”：

- 应显示新版本号和发版说明；
- Windows（安装版）：下载 → “重启并安装”，重启后版本号变成新的；
- Android：下载 → 安装 → 系统确认框 → 新版本启动，数据保留。

---

## 3. 发错了怎么办

- **草稿阶段：** 直接删掉草稿和标签（`git push origin :refs/tags/v1.2.0`），修好后重新打标签。
- **已发布的坏版本：** 把那个 Release 改成预发布或删除，`releases/latest` 会自动回到上一个正式版，还没更新的用户不会再拿到它。已经更新的用户只能等修复版：**发一个更高的版本号**。客户端不支持降级，这是有意的（UPDATER-DESIGN.md 第 5 节）。

---

## 4. 没有覆盖到的

- **macOS：** 只提示“去下载”，不在应用内安装（UPDATER-DESIGN.md 第 9 节，待发布流程在 Mac 上理顺后再做）。清单里已经有 macOS 的条目，届时客户端打开即可。
- **Windows 命令行工具：** 发版流程只挂了 macOS 的 `freedrop` 命令行工具（`freedrop-macos-aarch64`）。需要 Windows 版时手工上传到草稿。
