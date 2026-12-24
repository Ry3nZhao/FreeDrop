# FreeDrop 传输与握手安全审计（协议版本 2）

本文逐条检查 FreeDrop 的每一条传输和握手路线：哪些部分加密了，双方怎样认证对方，有没有防重放，
明文部分泄露了什么，中间人能做到什么。审计对象是 v1.1.0（master `0dce640`），以及本分支在它之上做的补齐。

协议细节以 `docs/PROTOCOL.md` 为准，本文只讲安全性质。“v2”指本分支引入的协议版本 2。

## 1. 结论

- **用户数据只走一种通道：QUIC + TLS 1.3，双向证书认证。** 文件、文本、剪贴板内容、配对和组同步都在这条通道里。
  它在 v1.1.0 里已经是“双向加密 + 相互认证 + 拨号方钉住对方身份”，没有任何退回明文的路径。
  本分支只做了收紧：握手签名只接受 Ed25519，并补了中间人测试。
- **真正的缺口在侧信道。** 蓝牙 GATT 引见和 Wi‑Fi Direct 凭据交接在 v1 里都没有认证（凭据虽然加密，用的是匿名 DH）：
  - 主动中间人可以截下成员的敲门令牌，换上自己的密钥，拿到对方 Wi‑Fi Direct 组的密码；
  - 中间人也可以冒充被问的一方，把发起方引到别的地址或网络上；
  - 旁听者能看到对方的局域网地址。

  **v2 改为：**
  - 应答用发起方的一次性密钥加密，并由应答方的设备长期密钥签名；
  - 敲门令牌绑定到发起方的密钥上；
  - 宣告支持 v2 的设备，如果回了明文应答，就当作被篡改，直接拒绝。
- **只能明文的广播（mDNS、单播补发、BLE 广告）** 在“仅我的设备”模式下本来就只带轮换的信标，不带名字和稳定标识，
  这一点比 LocalSend 强，v2 没有改。“所有人”模式按设计公开身份，10 分钟后自动回落。
- **和 v1.1.0 互通：** 用户已决定**默认拒绝**旧版（1.1 及更早）的蓝牙引见和直连交接，双向都拒绝，
  界面提示对方是旧版、请升级对方。设置页“发现”里有开关“允许旧版 FreeDrop 经蓝牙连接”，打开后按旧格式互通。
  mDNS 局域网发现和 QUIC 传输不受影响，和旧版照常互通。
- **本机进程间：** 输入法的剪贴板来源改用 HMAC 认证；桌面和 Android 界面加了严格的 CSP（第 8 节）。

## 2. 威胁模型

- 同一局域网或蓝牙范围内的任何人，都可能是被动旁听者或主动中间人：
  - 能伪造 mDNS 记录、伪造发往 25353 的单播包；
  - 能伪造或重放 BLE 广告；
  - 能在 GATT 上转发、篡改；
  - 能抢先建 Wi‑Fi 网络。
- 不防：
  - 已经以同一用户身份在本机运行的恶意程序；
  - 被配对进组的设备本身作恶（组成员等同于“你自己”，见 `PROTOCOL.md` 第 10 节）；
  - 物理拿到解锁的设备。
- 目标是：用户数据只在**双方都确认过身份**的加密通道里传输；广播里不出现可长期跟踪的标识（“所有人”模式除外）；
  侧信道最多只能被拿来拒绝服务。

## 3. 审计总表

“v1”指 v1.1.0 的现状，“v2”指本分支的现状。

| # | 路线 | 加密 | 认证 | 防重放 | 明文泄露 | 主动中间人能做什么 |
|---|------|------|------|--------|----------|--------------------|
| 1 | mDNS 发现（5353 组播） | 无（广播性质） | 无 | 不适用 | “仅我的设备”：协议版本、24 字节轮换信标、端口、IP。“所有人”：另有设备 ID、设备名、设备类型 | 伪造或重放记录，让对方拨错地址：TLS 钉住了设备 ID，握手会失败，只能造成拒绝服务；伪造 `p=1` 的配对候选，由 SPAKE2 挡住 |
| 2 | 单播补发（UDP 25353 和 5353） | 无 | 无（只收本机网段来的包） | 不适用 | 和第 1 行相同（同一份记录） | 同第 1 行 |
| 3 | BLE 广告 | 无 | 无 | 不适用 | “仅我的设备”：20 字节短信标（随信标轮换）、协议版本、配对位。“所有人”：完整设备 ID 和类型。蓝牙地址：Android 和 macOS 用随机地址；Linux 默认用固定公共地址；Windows 服务广播的地址待确认 | 重放广告，或篡改其中的版本字节，见第 6.3 节 |
| 4 | GATT 引见（问地址） | v1 无。**v2 应答加密** | v1 无。**v2 应答由设备密钥签名；“仅我的设备”下请求凭绑定的敲门令牌认证** | 敲门令牌一次性；v2 应答只对本次的一次性密钥有效 | v1：应答里的全部局域网地址。v2：只剩请求的形状（一次性公钥、不透明的令牌、是否要直连） | v1：给出假地址，TLS 会挡住，所以只是拒绝服务。v2：读不到、改不了、伪造不了；剥掉保护会被识破（第 6.3 节） |
| 5 | Wi‑Fi Direct 凭据交接 | 凭据用 X25519 + ChaCha20‑Poly1305 加密（v1 起）。v2 外面再包一层签名信封 | v1：匿名 DH，无认证。**v2：应答方签名，发起方的密钥被敲门令牌绑定** | 同上 | 请求里的能力位 | v1：在“仅我的设备”下换钥拿到组密码；冒充建组方。v2：都做不到（第 4.5 节） |
| 6 | Wi‑Fi Direct 网络本身 | WPA2‑PSK，密码 16 位随机（约 90 位） | 只认密码 | Wi‑Fi 层自带 | 网络名（`DIRECT-xy-FreeDrop`）、两端 MAC | 只有拿到密码才能入网。入网后和同一 Wi‑Fi 里的陌生人一样，数据仍走 TLS |
| 7 | 局域网 QUIC 传输 | TLS 1.3（ChaCha20 或 AES‑GCM），不用 0‑RTT | 双向证书：Ed25519 自签，身份 = 公钥指纹（设备 ID）；拨号方钉住设备 ID；监听方按设备 ID 授权 | TLS 1.3 自带 | SNI 里的敲门令牌（一次性），以及 ALPN `freedrop/1`。证书在 TLS 1.3 里是加密的 | 冒充不了钉住的设备。“仅我的设备”下不敲门拿不到证书。残余：抢先重放 ClientHello 可以换到一次服务端证书（`PROTOCOL.md` 第 10 节） |
| 8 | 共享剪贴板 0x0040–0x0042 | 在第 7 行的连接里 | 只处理和发给“当前组成员”，按握手认证的设备 ID 判定 | 由 TLS 保证；通知带 TTL | 无 | 无 |
| 9 | 配对和信任（六位码） | 在第 7 行的连接里 | SPAKE2，以码为口令。双方身份取**握手里看到的 TLS 公钥**，并写进 transcript | 每次尝试都是新的 SPAKE2；3 次失败后码作废 | 显示码期间对任何人放行，证书和设备名对外可见，最长 5 分钟 | 冒充显示方或加入方：两侧公钥不同，确认值对不上。在线猜码成功率不超过 3/10⁶ |
| 10 | 网页或二维码兜底 | — | — | — | — | **不存在**（仓库里没有这条路线）。以后要加，见第 8 节残余风险第 5 项 |
| 11 | CLI（`freedrop`） | 和桌面、手机同一个核心、同一条 QUIC 通道 | 同上 | 同上 | 隐藏命令 `link-host` 会在本机终端打印组密码（手工测试用） | 同第 7 行。CLI 没有关闭加密的开关 |
| 12 | Tauri 前端 ↔ Rust 核心 | 进程内 IPC，不出本机 | Tauri 能力表（capabilities）；**v2 起有严格 CSP**：脚本和样式只许本应用自身，图片另许 `data:`，连接只许本应用和 Tauri IPC | 不适用 | 不适用 | 只有本机网页注入能利用。设备名、文件名都按文本渲染（Vue 转义），唯一的 `v-html` 只渲染内置图标。CSP 是纵深防御：即使出现注入点，内联脚本、内联样式和外部资源都会被拦下（第 8 节） |
| 13 | Android 输入法 `:ime` ↔ FreeDrop 主进程 | 同一应用（同一 UID）：私有目录 `filesDir/ime/` 里的文件，加上系统剪贴板 | 私有目录靠系统沙箱；剪贴板交接 v1 只按标签 `FreeDrop` 识别，**v2 起要求 HMAC**（密钥在私有目录） | 重放同一条剪贴板只会重复一段已同步过的文本 | 剪贴板本来就对有权读取它的程序可见；MAC 本身不泄露密钥 | v1：任何能写剪贴板的应用都能伪造一条标签为 `FreeDrop` 的内容，让它在输入法的剪贴板面板里显示成“来自其他设备”。v2：伪造不了（第 8 节） |

其他检查过、没有问题的地方：
- Android 的导出组件：`MainActivity` 只接收分享（SEND），由用户选择目标设备；`ClipProvider`、`FreeDropService`、`ActionReceiver` 都不导出；
  `ShizukuProvider` 导出，但受 `INTERACT_ACROSS_USERS_FULL` 保护；输入法服务受 `BIND_INPUT_METHOD` 保护。
- 主进程和输入法之间没有 Binder 或 Socket 接口。

## 4. 各路线细节

### 4.1 发现：mDNS、单播补发、BLE 广告

这三者都只能明文，所以只能做到“少带信息、能轮换”：

- **“仅我的设备”（默认）：**
  - mDNS TXT 只有 `v` 和 `b`（信标），BLE 只有短信标；
  - 信标是组密钥上的 MAC，每次轮换都换内容（至少每 15 分钟一次），组外的人看到的是随机字节；
  - 实例名、主机名随信标一起换。
- **“所有人”：** 公开设备 ID、名字和类型，否则陌生人没法选你。10 分钟后自动回落到“仅我的设备”。
- **配对期间（最长 5 分钟）：** 带 `p=1`。

残余的跟踪面（不是协议能单独解决的）：
- 一次运行期间 QUIC 的 UDP 端口和 IP 不变；
- Linux 上 BlueZ 默认用固定公共地址，要在系统里设 `Privacy = device`，FreeDrop 不替用户改系统设置；
- Windows 服务广播用的地址尚未确认。

这些发现信息**只决定“去哪里连”，从不决定“对方是谁”**。设备 ID 只是一个声明，连上以后由 TLS 证书证明；
地址被伪造、记录被重放，最坏只能造成拒绝服务。

### 4.2 QUIC / TLS（承载全部用户数据）

实现在 `crates/freedrop-net/src/quic.rs`：

- **只用 TLS 1.3，不用 0‑RTT**，ALPN 为 `freedrop/1`。
- **证书：** 双方都出示用设备的 Ed25519 长期密钥自签的证书，只信其中的公钥。设备 ID 是这把公钥的 SHA‑256 截断。
- **拨号方钉住对方：** `PinnedDevice` 在服务端证书的公钥算出的设备 ID 与期望不符时，握手失败。TLS 1.3 的客户端证书在验证服务端之后才发送，
  所以本机身份不会交给冒充者（测试 `a_pinned_dial_refuses_any_other_device`）。
  唯一不钉的情况是加入配对、而对方只广播了 `p=1`，这时由 SPAKE2 把关。
- **监听方：** `AnyDevice` 接受任何格式正确的 Ed25519 客户端证书，由上层按设备 ID 决定：
  - 是组成员才自动接受；
  - “所有人”模式下的陌生设备，需要用户确认；
  - 剪贴板只对组成员开放。
- **敲门：** “仅我的设备”下，不敲门不给证书，`GatedResolver` 不选证书，握手失败（测试 `the_gate_withholds_the_certificate`）。
- **v2 收紧：** 握手签名的校验算法表裁剪到只剩 Ed25519（`ed25519_only`），之前是 ring 提供的全部算法，只靠证书检查兜底。
- **完整性：** 传输末尾另有 BLAKE3 校验，用来兜住两端实现和读盘过程中的错误，并不是安全边界。

### 4.3 配对

用六位码作 SPAKE2 的口令；双方身份就是 TLS 握手里各自看到的对端公钥，并写进确认值。
中间人两侧的 TLS 公钥不同，确认值必然对不上，所以这一步就是“首次配对核对短码”，而且比肉眼核对指纹更强：
码是一次性的，不能离线穷举。配对成功后，组状态是带签名的 CRDT，只在已认证的通道里同步。

### 4.4 GATT 引见（v2 已补）

v1 的问题：
- 请求和应答都是明文、不认证；
- 应答里列出全部局域网地址，旁听者能看到；
- 中间人可以给出假地址（连过去会被 TLS 挡住，只能拒绝服务）。

v2 的做法（`crates/freedrop-core/src/intro.rs`）：
1. 发起方每次请求生成一把一次性 X25519 密钥，放进请求的字段 5。
2. “仅我的设备”下，敲门令牌改为**绑定令牌**：MAC 额外覆盖字段 5 的密钥和直连请求（`beacon::make_bound_knock`，绑定内容为 `Request::binding`）。
   绑定令牌和普通令牌互不通用。
3. 应答方在**放行之后**才用状态 2 回一个信封，格式如下：
   ```
   一次性公钥 || nonce || ChaCha20-Poly1305( 原应答 || 签名者公钥 || Ed25519 签名 )
   ```
   签名覆盖固定上下文串、双方的一次性公钥和原应答。
4. **拒绝永远用明文回：** 如果把拒绝也签上名，就等于把身份告诉了每一个来问的人。
5. 发起方校验三件事：能解密，签名有效，签名者就是自己期望的设备 ID。

### 4.5 Wi‑Fi Direct 凭据（v2 已补）

v1 已经把凭据用一次性 X25519 加密，但双方都没有认证：
- 在“仅我的设备”下，中间人可以截下成员的请求（里面有一次性的敲门令牌），换上自己的 X25519 公钥再转发给对方，
  于是拿到发给自己的组密码，进入这个临时网络；
- 冒充被问方，可以让发起方加入攻击者的网络。

两者都碰不到用户数据（之后的 QUIC 仍然钉住身份），但属于“握手没有双向认证”。

v2 的补法：
- 直连请求里的 X25519 公钥被绑定令牌覆盖，换钥会让令牌失效，应答方直接拒绝（测试 `a_knock_cannot_be_moved_to_another_key`）；
- 整个应答（包括里面的密封凭据）都在 4.4 的签名信封里，冒充被问方会被识破（测试 `an_impostor_cannot_answer_for_a_device`）。

### 4.6 共享剪贴板

`ClipboardAnnounce`、`ClipboardFetch`、`ClipboardData` 全部走 4.2 的连接：
- 只接收、只回应当前组成员，按握手认证的设备 ID 判定；
- 通知只通过钉住了对方设备 ID 的连接发出；
- 内容另附 BLAKE3。

没有发现问题。

## 5. 借鉴 LocalSend：比较与取舍

LocalSend 协议 v2（据其公开的协议文档 v2.2）：
- **发现：** 组播 224.0.0.167:53317，报文里有别名、设备型号、类型、`fingerprint`、端口、`http`/`https`。
  另有逐个 IP 发 `register` 请求的兜底。
- **加密：** 有 HTTPS 和 HTTP 两种模式。HTTPS 下 `fingerprint` 是证书的 SHA‑256；HTTP 下是一个随机串，**允许不加密**。
- **认证：** 文档没有规定客户端要用 `fingerprint` 校验服务端证书；没有客户端证书。接收方看到的发送方信息全是对方自报的。
- **其他：** 接收可以要求 PIN；有 `sessionId` 和每个文件的 `token`。文档没有规定首次接触时的核对、信任设备列表或版本协商。

| 方面 | LocalSend | FreeDrop v1 | 取舍（v2） |
|------|-----------|-------------|------------|
| 长期身份 | 每台设备一张自签证书，指纹 = 证书哈希 | 每台设备一把 Ed25519 密钥，设备 ID = 公钥哈希，证书只是它的载体 | 保持。等价，并且同一把钥匙还用于组记录签名 |
| TLS 证书绑定身份 | 证书指纹写在发现报文里，拨号方是否校验由实现决定 | 拨号方**强制**钉住设备 ID | 保持（更严） |
| 相互认证 | 没有，发送方身份是自报的 | TLS 双向证书，接收方知道是谁在发 | 保持（更严） |
| 明文模式 | 有（HTTP） | 没有 | 保持“没有”，不做任何回落 |
| 首次核对 | 没有规定（可选 PIN） | 配对用一次性六位码 + SPAKE2 | 保持，并**借鉴“指纹”概念给用户看**：接收陌生设备的请求时，确认框显示对方指纹（设备 ID 前 10 位，50 位）；设置页显示本机指纹 |
| 发现报文 | 总是带别名、型号、指纹（可长期跟踪） | “仅我的设备”只带轮换信标；“所有人”带 ID 和名字，10 分钟后回落 | 保持（更少） |
| 侧信道 | 无 | BLE 引见和直连凭据都没有认证 | **v2 补齐**（第 4.4、4.5 节） |
| 版本 | 报文里有 `version` 字段，没有协商规则 | `Hello` 带 `v_min`/`v_max`，发现时宣告 `v` | v2 沿用，并用宣告的版本防降级（第 6 节） |

关于指纹的长度：
- 为什么不像蓝牙数字比较那样，显示一个由双方密钥算出的 6 位码？因为双方都是长期公钥，中间人可以离线大量生成密钥，
  凑出两段连接上码相同的组合（约 2²⁰ 次就够）。
- 显示**对方自己的**指纹（50 位）时，冒充者必须生成前 50 位相同的密钥，约 2⁵⁰ 次，不现实。
- 所以选“核对对方指纹”，而不是“核对共同短码”。真正建立长期信任的仍然是配对（SPAKE2）。

## 6. 协议版本 2 与兼容

### 6.1 改了什么

- `PROTOCOL_VERSION` 从 1 改为 2，`PROTOCOL_VERSION_MIN` 仍为 1。
- mDNS 的 `v`、BLE 广告第 2 字节和 `Hello.v_max` 都变成 2。
- **QUIC 上的帧和消息没有变化**，v1 和 v2 连接时协商到 1，行为与以前完全相同。
- 只有 GATT 引见有变化：请求字段 5、绑定令牌、应答状态 2 的信封。格式见 `PROTOCOL.md` 11.3.1。
- 新设置 `allow_legacy_peers`，**默认 `false`**（用户决定）：
  - 存在 `settings.json`，旧文件里没有这一项时也按 `false` 读，所以从 1.1 升级上来的设备同样默认拒绝；
  - 命令行：`freedrop settings --legacy-peers on|off`；
  - 设置页“发现”一节有开关“允许旧版 FreeDrop 经蓝牙连接”，附说明（只在支持蓝牙发现的平台显示，其他平台用不到这条路）。
- 被拒绝时，核心返回的原因含 `older FreeDrop`，界面据此显示本地化文案：
  “对方是旧版 FreeDrop（1.1 或更早），蓝牙握手不加密，已按安全设置拒绝。请在对方设备上升级 FreeDrop；如确需连接，可在‘设置 → 发现’里允许旧版。”
  发送失败的提示、记录页和接收失败的浮层都用这段文案（`apps/desktop/src/stores/app.ts` 的 `coreReason`）。

### 6.2 互通矩阵（只涉及蓝牙引见和直连；mDNS 发现和 QUIC 传输一律互通）

| 发起方 → 被问方 | 允许旧设备（需手动打开） | 不允许旧设备（默认） |
|-----------------|--------------------|--------------|
| v2 → v2 | 加密 + 签名 + 绑定令牌 | 同左 |
| v2 → v1.1.0 | 按旧格式发请求（普通令牌、不带字段 5），接受明文应答 | 不发请求，直接失败，提示“对方是旧版 FreeDrop（1.1 或更早），蓝牙引见未加密，已按安全设置拒绝……” |
| v1.1.0 → v2 | v2 按旧格式明文应答 | v2 拒绝（旧设备看到的是“对方拒绝了引见”） |

### 6.3 防降级

- 发起方按对方**宣告的版本**决定要求什么：宣告 ≥ 2 的设备回了明文应答，就当作被剥了保护，拒绝连接（测试 `a_stripped_answer_from_a_current_device_is_refused`）。
- 签名应答里的签名者必须是期望的设备（测试 `an_impostor_cannot_answer_for_a_device`）。
- 残余风险：广告本身没有认证，攻击者可以重放某台 v2 设备的广告，同时把版本字节改成 1，诱使发起方按旧格式交谈。这时攻击者能做到的，就是 v1 本来就有的事：
  - 给出假地址或假网络，之后 TLS 会失败，只能造成拒绝服务；
  - 在“仅我的设备”下换钥拿到临时 Wi‑Fi 的密码，所得不超过同一 Wi‑Fi 下的陌生人，碰不到用户数据。

  默认（`allow_legacy_peers` 关）下，这条路没有了：发起方根本不按旧格式交谈，只会提示对方是旧版。

## 7. 和 Apple 平台的配合（给 iOS / iPadOS / macOS 会话）

v2 没有引入任何需要特殊端口或后台权限的东西：

- **密码学原语：** Ed25519、X25519、ChaCha20‑Poly1305、HKDF‑SHA256、HMAC‑SHA256，在 CryptoKit 里都有：
  `Curve25519.Signing`、`Curve25519.KeyAgreement`、`ChaChaPoly`、`HKDF<SHA256>`、`HMAC<SHA256>`。
  - CryptoKit 的 Ed25519 签名是随机化的，但仍是标准 Ed25519，核心用 `verify_strict` 验证没有问题。
  - 更省事的做法是直接把 Rust 核心编进 iOS 应用。
- **QUIC / TLS：** 双向证书都是 Ed25519。Apple 的 Security 框架（`SecKey`/`SecIdentity`）不支持 Ed25519 证书，
  所以 Network.framework 原生的 QUIC 很可能做不了客户端证书。**建议 iOS 用 Rust 核心里的 quinn + rustls**：
  它跑在普通的 UDP 套接字上，前台可用，端口是临时分配的。
- **发现：**
  - iOS 上自己开 5353 组播套接字需要 `com.apple.developer.networking.multicast` 授权（要向 Apple 申请）。
    应改用 Bonjour（`NWBrowser`/`NWListener` 或 `NetService`），在 `NSBonjourServices` 里声明 `_freedrop._udp`，
    并加上 `NSLocalNetworkUsageDescription`；TXT 键和 `PROTOCOL.md` 第 3 节相同。
  - 25353 单播补发在 iOS 上可以不做：它只是为了应付单向组播的网络，iOS 只在前台监听。
- **BLE：** iOS 的 `CBPeripheralManager` 广播只能带本地名和服务 UUID，**带不了厂商数据**，
  所以 iOS 发不出 `PROTOCOL.md` 11.1 的广告。iOS 可以扫描别人的广告，也能当 GATT 客户端或服务端，所以 v2 的引见在 iOS 上照样能实现。
  “iOS 被别人经蓝牙发现”需要另行设计（例如广播服务 UUID，再用一个可读特征给出载荷）。这超出本任务，留给 Apple 会话提出。
- **Wi‑Fi Direct：** iOS 不能建组。可以用 `NEHotspotConfiguration` 按网络名和密码加入别人建的 Windows“传统模式”组或 Android 组，
  需要 Hotspot Configuration 授权，并且会弹一次系统确认。所以 iOS 在“直连”里只能当加入方，凭据交接仍走 v2 的签名信封。
- **后台：** iOS 挂起后不监听，这和 LocalSend 一样。v2 不依赖后台。
- **界面：** 指纹 = 设备 ID 文本的前 10 个字符，转成大写，按 5 + 5 分组（`ABCDE-FGHIJ`），见 `apps/desktop/src/utils/format.ts` 的 `fingerprint`。

## 8. 本机进程间的补齐，以及残余风险

已补（用户决定修）：

1. **输入法剪贴板来源（第 3 节第 13 行）。**
   - v1 的问题：输入法只看剪贴板标签 `FreeDrop`，任何应用都能伪造。
   - v2：主进程把别的设备同步来的文本写进剪贴板时，在 `ClipDescription.extras` 的 `app.freedrop.clip.mac` 里放
     `HMAC-SHA256(密钥, "freedrop/clip-origin/v1\0" || 文本的 UTF-8)`，Base64 不补位。
     密钥是 32 字节随机数，由主进程第一次写剪贴板时生成，存在应用私有目录的 `clip-origin.key`（先写临时文件再改名）。
     输入法（`:ime` 进程，同一应用、同一 UID）只读不建；没有密钥、没有 MAC 或校验不通过，都不当作“已同步”。
   - 读得到剪贴板的应用只能拿到这一段文本的 MAC，做不出别的文本的 MAC；原样再复制一遍，也只是重复一段同步过的文本。
   - 主进程自己判断“这是我写的剪贴板、不要回传”时仍只看标签：伪造标签只会让那条内容不被同步，属于对方自找，而读正文去算 MAC 会触发系统的“已读取剪贴板”提示。
   - 实现：`ClipMac.kt`（新文件），`ClipboardBridge.setText` 调 `ClipMac.mark`，`FreeDropIme.onClipChanged` 调 `ClipMac.verify`（一行）。
     JVM 单元测试 `ClipMacTest` 覆盖：正确 MAC、没有 MAC、换文本、换密钥、篡改、截断、乱码、UTF‑8。
2. **Tauri CSP（第 3 节第 12 行）。** `tauri.conf.json` 从 `null` 改为：
   ```
   default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self';
   connect-src 'self' ipc: http://ipc.localhost; media-src 'none'; object-src 'none'; frame-src 'none';
   worker-src 'none'; base-uri 'none'; form-action 'none'
   ```
   - `ipc:`（macOS、Linux）和 `http://ipc.localhost`（Windows、Android）是 Tauri IPC 的地址；`data:` 只用于接收确认框里的缩略图。
   - 样式不放 `'unsafe-inline'`：Vite 产物的样式全在一个 CSS 文件里，Vue 的 `:style` 绑定走 CSSOM，不受 `style-src` 限制。
     Tauri 会给它自己注入的脚本自动加 nonce。
   - 字体全用系统字体，没有远程资源。`frame-ancestors` 没加：Linux 上 CSP 经 `<meta>` 下发，那里不支持这一项。
   - 开发模式另有 `devCsp`，额外允许内联样式和 `ws:`/`http:` 连接，供 Vite 热更新用。

残余风险：

1. **SNI 里的敲门令牌可被抢先重放**，从而换到一次服务端证书。这是已记录的残余风险（`PROTOCOL.md` 第 10 节）。
   彻底解决需要 ECH，quinn/rustls 的服务端 ECH 还不成熟。
2. **配对期间（最长 5 分钟），任何连上来的人都能看到证书和设备名。** 加入方在只看到 `p=1` 时，会把自己的证书交给任何显示方。
   这是 SPAKE2 之前不得不接受的代价。
3. **身份密钥存储：** Linux、Android 和 macOS 上，种子是 `0600` 的明文文件。macOS 可以加钥匙串方案，Android 可以用 Keystore 包裹（`PROTOCOL.md` 第 10 节已列）。
4. **Linux 的 BLE 地址固定**（第 4.1 节）。在文档和设置页里提示用户开 `Privacy = device`。
5. **以后加网页或二维码兜底时：**
   - 必须是 HTTPS 自签证书，二维码里带证书指纹和一次性令牌；
   - 不能开放成明文 HTTP 上传（LocalSend 的下载模式就是明文 HTTP，FreeDrop 不应照搬）。

## 9. 用户的决定

1. **默认拒绝旧版（v1.1.0 及更早）的蓝牙引见和直连交接。** 后果：
   - 混用新旧版本时，只能经蓝牙找到的旧版设备连不上，界面提示升级对方；需要时可在设置里打开“允许旧版”；
   - mDNS 局域网发现和 QUIC 传输不受影响（它们本来就加密、双向认证）；
   - 旧版设备来问时，它看到的只是“对方拒绝了引见”（旧版界面没有更具体的文案，这一点改不了）。
2. **第 8 节的输入法剪贴板 MAC 和 Tauri CSP 都修。**

## 10. 测试

| 测试 | 覆盖 |
|------|------|
| `beacon::bound_knocks_only_verify_with_their_binding` | 换钥、去掉绑定、拿普通令牌冒充绑定令牌，都失败 |
| `intro::sealed_answers_open_for_the_asker_and_name_the_signer` | 最长应答也放得进 512 字节；签名者正确 |
| `intro::sealed_answers_are_unreadable_to_others` | 旁听者打不开；密文里没有地址和公钥 |
| `intro::tampered_sealed_answers_are_rejected` | 改任意一段都失败；截断也失败 |
| `intro::an_impostor_cannot_answer_for_the_expected_device` | 正确加密、正确签名，但签名的是别的设备，被拒 |
| `intro::an_answer_for_one_request_does_not_open_for_another` | 旧应答重放给新请求，打不开 |
| `intro::the_binding_covers_key_and_link_offer` | 绑定覆盖密钥和直连请求 |
| `quic::a_pinned_dial_refuses_any_other_device` | TLS 中间人或冒充者完不成握手；服务端拿不到客户端证书 |
| `quic::the_gate_withholds_the_certificate` | 不放行就不给证书 |
| `quic::only_ed25519_is_offered_and_verified` | 签名算法只剩 Ed25519 |
| `e2e::side_channel_security::answers_are_sealed_and_show_nothing_in_the_clear` | 完整走一遍（配对 + “仅我的设备”传输），所有应答都加密，侧信道上看不到地址 |
| `e2e::…::a_knock_cannot_be_moved_to_another_key` | 截下成员的令牌并换钥，被拒 |
| `e2e::…::a_stripped_answer_from_a_current_device_is_refused` | 降级：剥掉密钥后拿到明文应答，被识破 |
| `e2e::…::an_impostor_cannot_answer_for_a_device` | 冒充应答 |
| `e2e::…::older_devices_work_unless_refused` | 默认拒绝旧版且一个请求都不发；打开开关后互通；被问方默认拒绝明文请求 |
| `e2e::…::older_paired_devices_are_still_introduced` | 允许旧版时，“仅我的设备”下和旧设备仍走普通令牌；拒绝时一个请求都不发 |
| `store::older_devices_are_refused_unless_allowed` | 默认值为拒绝；1.1 存下的设置文件（没有这一项）也读成拒绝 |
| `ClipMacTest`（Android JVM 单元测试） | 输入法剪贴板来源的 MAC：伪造、换文本、换密钥、篡改都不通过 |
| 浏览器内 CSP 回归（手工） | 生产构建配上同一份 CSP 头，用模拟后端点遍各页、接收确认（`data:` 缩略图）、进度条、配对页、设置开关：没有一条 CSP 违规；注入的内联 `<style>` 被拦下 |

已有的相关测试：
- `strangers_cannot_connect_in_mine_mode_or_pair_without_a_code`
- `pairing_with_wrong_and_right_code`
- `code_is_burned_after_three_wrong_attempts`
- `hostile_sender_cannot_*`
- `strangers_are_neither_told_nor_served`（剪贴板）

没有在真机上验证的部分：
- v2 引见经真实蓝牙 GATT 的实测，包括应答变长（约 390 字节）在各平台 GATT 长读写上的表现；
- 新旧版本混合的真机互通；
- 设置页和确认框里的指纹显示，以及新的“允许旧版”开关，只在浏览器里用模拟后端看过，没在真机界面上看过；
- CSP 只在浏览器（Chromium）里用模拟后端回归过，没有在真正的 Tauri 外壳里跑过（Windows WebView2、macOS WKWebView、Linux WebKitGTK、Android WebView），所以 Tauri IPC 在 CSP 下的表现没有实测；
- 输入法剪贴板 MAC 只编译通过并跑了 JVM 单元测试，`ClipDescription.extras` 在真机上跨进程传递没有实测。
