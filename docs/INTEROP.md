# 与其他厂商分享协议互通（设计）

本文说明 FreeDrop 怎样和不装 FreeDrop 的设备互传文件：LocalSend、Google Quick Share、小米互传、
OPPO 互传（互传联盟）、华为分享。原生 AirDrop 由另一条分支负责（`claude/native-airdrop-*`）。
各协议共用的接口、数据模型、雷达显示和安全规则在 `docs/EXTERNAL-PROTOCOLS.md`（以它为准），本文只写各协议自己的部分。

状态标记：**已实现** = 代码在本分支、有自动测试；**设计** = 只有本文；**未测** = 没有在真机上验证。
所有“真机”结论都标明了出处；没有标出处的协议细节来自下表的上游代码，未经本项目在真机上复核。

---

## 1. 原则

1. **每个协议都是可选模块，默认关。** 设置页“互通”里逐个打开。关着的模块不开端口、不发广播、不连任何服务器。
2. **外部设备发来的东西，每次都要用户确认**，不管可见性和“我的设备”怎么设置（`EXTERNAL-PROTOCOLS.md` 第 7 节）。
   确认框写明协议名和该协议的认证强度（第 3 节）。以后如果加“总是接收这台设备”，只能按协议可验证的身份（例如 LocalSend 的证书指纹），不能按名字。
3. **绝不在 FreeDrop 设备之间退回外部协议。** 判定和做法见第 4 节。
4. **只走加密的路线。** 协议本身有明文模式的（LocalSend 的 HTTP 模式、下载 API），FreeDrop 不实现、也不接受。
5. **账号信息只存在本机。** 唯一需要账号的是小米互传；FreeDrop 只和小米自己的账号服务器通信，不经任何第三方（第 6.3 节、第 9 节）。
6. **代码来源：** 只用授权兼容 GPL-3.0-only 的上游（MIT、Apache-2.0、GPL-3.0）。nekodrop（GPL-2.0-only）只读文档做对照，**不拷贝、不链接**它的代码，
   因此不需要独立进程。每份参考或引入的代码在 `NOTICE` 和 `licenses/` 里写明（第 10 节）。

---

## 2. 总体结构

```
freedrop-core   ── 现有：身份、组、FreeDrop 协议、传输状态机、Node 门面
                   external.rs：外部协议接口（AirDrop 会话，EXTERNAL-PROTOCOLS.md）
freedrop-net    ── 现有：mDNS + QUIC；新：共享 mDNS 中心 MdnsHub（第 12 节）
freedrop-interop  ── 新：各协议的适配器（本分支），实现 core 的 ExternalProtocol
   ├─ host       测试和命令行用的简易宿主（落盘到一个文件夹）
   ├─ known      各协议“见过的设备”（钉证书、换证书提醒）
   ├─ localsend  LocalSend v2.x（HTTPS）
   ├─ quickshare Quick Share（mDNS + UKEY2 + SecureMessage）
   ├─ mta        互传联盟 MTA（OPPO / 一加 / realme / vivo / 小米 …，BLE GATT + Wi-Fi Direct 上的 HTTPS/WSS）
   ├─ xiaomi     小米互传 Lyra（mDNS + KCP + 账号证书）
   └─ huawei     华为分享（CoAP 发现 + RSA 身份 + AES-GCM + DFile）
```

- 每个模块是 `freedrop-interop` 里的一个 Cargo feature，桌面和 Android 构建按平台开关。
- 全部在 FreeDrop 主进程里运行：上游都是 MIT 或 GPL-3.0，没有 GPL-2.0 代码，不需要独立进程。
  如果以后确需借用 nekodrop 自己写的代码（GPL-2.0-only），只能放进单独的可执行文件，经管道通信，单独列在 `licenses/` 里；目前没有这样的部分。
- 模块之间不共享连接或密钥。每个模块有自己的长期身份文件，放在数据目录的 `interop/<协议>/` 下，
  Windows 用 DPAPI 包裹，其他平台 `0600`（与 `identity.key` 的做法一致）。FreeDrop 自己的 Ed25519 身份**不**拿去给外部协议用，免得外部协议的弱点牵连到它。

---

## 3. 安全等级

FreeDrop 自己的通道是“双向加密 + 双向认证 + 钉住身份”（`docs/SECURITY-TRANSPORT.md`）。外部协议做不到这么强，
安全性由对方协议决定。界面按下面的等级显示徽标和提示。代码里对应 `freedrop_core::external::PeerAuth`
（A = `Verified`，B = `Pinned`，C = `CompareCode`，D = `None`），随 `ExternalPeer.auth`、`ExternalIncoming.auth` 报给宿主：

| 等级 | 含义 | 界面 |
|------|------|------|
| A | 加密，双方都由可信根认证（例如厂商账号签发的证书） | 普通徽标，不额外提示 |
| B | 加密，首次接触信任（TOFU）后钉住对方证书；首次接触可被同网段的主动攻击者冒充 | 同名设备换了证书时，确认框标红“身份已变化”（`identity_changed`） |
| C | 加密，但不认证对方；协议提供**核对码**，用户核对一致才算安全 | 确认框里大字显示核对码，提示“请确认对方屏幕上的数字相同” |
| D | 加密，不认证，也没有核对码；同一网络或蓝牙范围内的主动攻击者可以冒充或做中间人 | 橙色提示：“此协议无法确认对方身份，只在你信任的网络中使用” |
| — | 明文 | 不实现 |

各协议的等级（详见第 6 节）：

| 协议 | 链路加密 | 认证 | 等级 |
|------|----------|------|------|
| LocalSend v2（HTTPS） | TLS 1.2/1.3 | 服务端证书指纹由组播报文自报，首次信任后钉住；客户端证书 FreeDrop 会要，但官方 LocalSend 不一定给 | B（FreeDrop 发送时）；接收时对方没给客户端证书则为 D |
| Quick Share | UKEY2（P-256 ECDH）→ AES-256-CBC + HMAC-SHA256 | 匿名；4 位核对码（由握手密钥导出） | C |
| 互传联盟 MTA | BLE 上 P-256 ECDH（双方临时密钥）加密 Wi-Fi Direct 组的名称和密码（AES-256-CTR，固定 IV）；传输走组内 HTTPS（每次新生成的自签证书）+ WSS，接收方把下载钉到 WSS 时看到的证书 | 无 | D |
| 小米互传 Lyra（已登录） | KCP 之上的认证加密会话，MiShare 文件流 AES-128-GCM | 双方出示小米账号签发的设备证书（同账号） | A |
| 小米互传 Lyra（所有人可见） | 临时 P-256 ECDH → AES-256-GCM 会话；文件流 AES-128-GCM | 无 | D |
| 华为分享（兼容路径） | AES-GCM（会话密钥由 RSA 交换） | 对方 RSA 公钥首次信任；华为“标准路径”要求华为根证书，FreeDrop 拿不到，所以只能走对苹果/PC 开放的兼容路径 | D（经核实后可能是 B，见 6.5） |

> 说明：上表 MTA、Lyra、华为的细节来自上游代码（mtapy / CatShare、HyperClix、anDrop），尚未由本项目在真机上复核。

---

## 4. 不在 FreeDrop 设备之间降级

1. **发送选路：** 同一台物理设备如果既以 FreeDrop 身份出现、又以外部协议出现，雷达只显示 FreeDrop 那一项，发送一律走 FreeDrop 协议。
   判定“同一台设备”：
   - FreeDrop 打开某个外部模块时，在该协议允许附加字段的地方带上标记（LocalSend 报文里的 `"freedrop": 1`，官方实现会忽略未知字段）。
     带标记的外部设备不进雷达。
   - 没有地方放标记的协议（Quick Share、MTA、华为），用地址判定：外部设备的 IP 与某台在线 FreeDrop 设备的已知地址相同，就隐藏外部项。
     这一步要宿主做（只有 Node 知道 FreeDrop 设备的地址），**未实现**，见第 12 节。
   - `EXTERNAL-PROTOCOLS.md` 第 2、5 节说同名设备不合并、分开显示。两者不冲突：那里说的是不同的物理设备不按名字合并，
     这里说的是同一台装了 FreeDrop 的设备不再以外部协议出现。
2. **接收：** 外部协议发来的东西永远按“外部设备”处理，不会被当成“我的设备”自动接收，哪怕名字一样。
3. **标记不是认证。** 攻击者可以去掉标记冒充一台外部设备，但这只会让它以“外部设备 + 弱认证提示”的身份出现，碰不到 FreeDrop 的信任关系。
4. FreeDrop 自己的协议不会因为外部模块的存在而改变：不加任何回落开关，外部模块失败也不影响 FreeDrop 通道。

---

## 5. 外部设备抽象层

以 `docs/EXTERNAL-PROTOCOLS.md` 为准（AirDrop 会话起草，代码在 `crates/freedrop-core/src/external.rs`）。
本分支早先的草案（`ShareProtocol`、`InteropEvent` 等）已经删掉，各协议直接实现 core 的 `ExternalProtocol`。要点：

- 外部设备并入现有的 `Device`（合成 `DeviceId`，带 `protocol`、`model`、`caps`），不另发事件；宿主按 ID 路由发送。
- 适配器经 `ExternalHost` 报告发现、状态和来件；**落盘只由宿主做**：适配器拿到的是 `IncomingSink`，文件名清洗、重名编号、
  `.part` 和改名都在宿主。适配器只把对方给的相对路径拆成分量交过去。
- 可见性：“仅我的设备”= `Presence::Hidden`，各适配器拒收来件、尽量不广播；“所有人（10 分钟）”= `Presence::Everyone`。

本分支为适配器加的字段（全部新增，记在 `EXTERNAL-PROTOCOLS.md` 第 12 节，等 AirDrop 会话确认）：

| 字段 | 用途 |
|------|------|
| `PeerAuth`（`Verified` / `Pinned` / `CompareCode` / `None`），`ExternalPeer.auth`、`Device.auth` | 第 3 节的 A–D 级，界面据此显示提示 |
| `ExternalIncoming.auth` | 这一次来件实际的认证强度（例如 LocalSend 对方没给客户端证书时比发现时弱） |
| `ExternalIncoming.verification_code`、`IncomingRequest.verification_code` | Quick Share 的 4 位核对码 |
| `ExternalIncoming.identity_changed`、`IncomingRequest.identity_changed` | 同名设备换了证书 |
| `TransferCtl::verification_code(code)` | 发送方显示核对码 |

宿主侧（Node 把这些带进 `IncomingRequest`、发前端事件、界面显示）由 AirDrop 会话接。

---

## 6. 各协议

### 6.1 LocalSend v2（**已实现**：适配器、发现、接收、发送，回环测试通过；未测官方客户端）

依据：官方公开的协议文档（`localsend/protocol` 的 README，v2.2）。按文档自行实现，未参考任何实现代码。

- **发现：** UDP 组播 `224.0.0.167:53317`，JSON 报文（`alias`、`version`、`deviceModel`、`deviceType`、`fingerprint`、`port`、`protocol`、`download`、`announce`）。
  收到 `announce: true` 的报文后，用 `POST /api/localsend/v2/register` 回应对方（失败时退回组播应答）。
  FreeDrop 在报文里多带 `"freedrop": 1`。
- **可见性：** “所有人”时才回应别人的发现报文、回答 `register`、接受 `prepare-upload`；“仅我的设备”时这些一律 403，
  但仍记下别人报来的设备。打开发送面板（`set_browsing(true)`）时会主动广播一次，好让对方回应——这会让对方看到本机，
  这是 LocalSend 发现方式决定的（`EXTERNAL-PROTOCOLS.md` 第 4.1 节也这样写）。
- **传输：** 接收方开 HTTPS 服务，发送方 `prepare-upload` → 每个文件 `upload?sessionId&fileId&token` → 可 `cancel`。
  文本用 LocalSend 的惯例：`fileType: text/plain` 加 `preview` 字段放正文（不落盘）。
- **加密与认证：**
  - 只用 HTTPS。`protocol: "http"` 的设备在雷达里显示为“不加密，FreeDrop 不支持”，不能发送；对方用 HTTP 发来的请求根本到不了（FreeDrop 不开 HTTP 端口）。
  - 本机证书：自签 ECDSA P-256，长期保存；指纹 = 证书 DER 的 SHA-256（大写十六进制，与官方一致）。
  - 发送时：拨号方钉住对方组播报文里自报的指纹，TLS 握手里的服务端证书对不上就中止。第一次见到的指纹记入“已知设备”，
    以后同一别名/地址换了指纹就警告（B 级）。
  - 接收时：服务端**请求**客户端证书但不强制。对方给了证书（FreeDrop 对 FreeDrop 时会给），就用证书指纹认出对方、按 B 级处理；
    没给（官方 LocalSend 的行为以实测为准），只能凭 IP 对应到组播里见过的设备，按 D 级提示。
  - `prepare-upload` 里的 `token` 每个文件一个、随机 128 位；上传必须来自同一个 IP，否则 403。
- **PIN：** 协议有可选 PIN。FreeDrop 接收时不设 PIN（改用确认框）；发送时对方要求 PIN（401）目前报错“对方要求 PIN”，输入 PIN 的界面未做。
- **失败处理：** 任何一个文件上传失败（大小不符、SHA-256 不符、对方取消、本机取消），整次接收作废，宿主删除未完成的文件。
- **端口冲突：** 53317 是固定端口。本机已有官方 LocalSend 在跑时绑定会失败，设置页提示“本机已有 LocalSend 在运行”。
- **不实现：** 下载 API（第 5 节，明文 HTTP）、HTTP 模式、逐 IP 扫描的“遗留发现”（会对整个网段发请求，默认不做；以后可以加成手动“扫描”按钮）。

### 6.2 Google Quick Share（**已实现**：适配器、UKEY2、加密帧、mDNS 名字编码、接收与发送，回环测试通过；未测真机）

依据：`adityatelange/quickshare-cli-py`（MIT，提交见 `licenses/`），其中的 `.proto` 文件来自 Google（Apache-2.0）。按它的结构用 Rust 重写。

- **发现：** mDNS 服务类型 `_FC9F5ED42C8A._tcp`（`SHA-256("NearbySharing")` 前 6 字节）。实例名是 10 字节结构
  （版本/PCP、4 字符 endpoint id、服务 ID 哈希 3 字节、两个 0）的 URL 安全 Base64；TXT `n` 是 endpoint info（设备类型、随机盐和元数据键、设备名）。
- **手机 → 电脑：** 手机经 mDNS 看到电脑，直接连电脑的 TCP 端口。电脑端只在“所有人”可见时注册 mDNS 服务；“仅我的设备”时撤回，连进来的连接直接断开。
- **文本和链接：** 发送时 `http(s)` 链接标为 URL 类型，接收时 URL 类型交给宿主的 `IncomingSink::link`（只显示，不自动打开），其他文本走 `text`。
- **电脑 → 手机：** 手机平时**不在 mDNS 上广播**，要靠 BLE 广告（服务 UUID `0xFE2C`）“叫醒”它，手机才开始广播。
  FreeDrop 已有 BLE 广播（Windows / Linux / Android），需要在 `freedrop-ble` 里加一种广告内容。**设计，未实现**。
- **传输：** TCP，4 字节大端长度前缀 + protobuf。`ConnectionRequest` → UKEY2（ClientInit / ServerInit / ClientFinished）→
  双方 `ConnectionResponse` → 之后每帧包进 SecureMessage（AES-256-CBC 加密，HMAC-SHA256 签名，先加密后 MAC），帧内带递增序号。
  应用层：`PairedKeyEncryption` → `Introduction`（文件元数据）→ 接收方 `ConsentResponse` → 分块 `PayloadTransfer`。
- **加密与认证：** 匿名 ECDH，**C 级**。双方由握手的认证串算出同一个 4 位核对码，FreeDrop 在确认框里显示，用户核对手机上的数字。
  FreeDrop 比上游多做的：校验对方帧序号严格递增（防重放和重排）；帧长上限 5 MiB。
- **“仅联系人”可见性** 需要谷歌账号证书，FreeDrop 不做，只做“所有人”可见。
- **小米 HyperOS 国内版没有谷歌服务，自带的分享里一般没有 Quick Share**，用户的测试手机大概率测不了这一项（需要用户确认手机上有没有 Quick Share）。

### 6.3 小米互传 Lyra（**“所有人可见”和同账号两种模式都已接进适配器，未经真机验证**）

依据：`ZeroFormStudio/HyperClix`（MIT，提交 `94b9a26`）的协议定义和线上行为；anDrop（GPL-3.0-only）的 `lyra_*.py` 作对照。
代码在 `crates/freedrop-interop/src/xiaomi/`。

**已实现：账号（`xiaomi::account`）**
- 扫码登录：
  - `GET account.xiaomi.com/pass/serviceLogin?sid=miconnect&_json=true` 拿到签名参数；
  - `GET /longPolling/loginUrl` 拿到二维码图片和长轮询地址；
  - 长轮询等手机确认，得到用户 ID 和 `ssecurity`；
  - 跟随回调地址，从 Cookie 拿到 `serviceToken`。
- 设备证书：向设备身份服务发两次加密请求，先 `lv2Cert` 取账号证书，再 `lyra/getCert` 交 CSR 取本机设备证书。
  - 请求体用 AES-256-GCM 加密，密钥是 `SHA-256(ssecurity ‖ nonce)`；nonce 是 8 个随机字节加分钟数，请求另附 SHA-256 签名。
  - CSR 的 CN 是 `lyra.<账号散列>.<设备散列>.4`（设备类型 4 = PC），密钥是本机生成的 P-256，私钥不出本机。
- 本机存储：
  - Windows 上令牌和私钥用 DPAPI 加密；其他平台文件权限 `0600`（`freedrop_core::secret`）。
  - “退出登录并删除”删掉全部文件。
- 校验对端：手机的设备证书要由同一张账号证书签发、在有效期内，且 CN 里的账号散列与本机账号一致。设备类型也要对得上。
- 设置页里有“登录小米账号”（选地区、显示二维码）和“退出登录并删除”。
- 测试用本地 HTTPS 模拟小米的两个服务器，走完整个流程，包括签名核对和 CSR 签发。**尚未对真实小米账号试过。**

**传输有两种模式**，手机端的可见范围决定能用哪种：

- **“所有人可见”模式（不用账号，D 级）：** 依据 anDrop（GPL-3.0-only，提交 `5c808fc`）的 `lyra_*.py`，移植在 `wire.rs`、`session.rs`、`express.rs`。
  - 会话：物理同步 → 约定信任模式 48（所有人）→ 双方各出一把临时 P-256 密钥，HKDF-SHA256（固定盐，双方 nonce 作 info）得到 AES-256-GCM 会话密钥 → 在加密通道里请求分享服务。
  - **不认证身份**：同一网络里的人可以冒充手机或做中间人。所以是 D 级，界面要有橙色提示。
  - 文件流：接收方定一把随机的 AES-128-GCM 数据密钥和一个 TCP 端口；文件数据按 256 KiB 一块加密，每块带流号、偏移和长度，接收方逐项核对；对方给了 SHA-256 就核对。
  - 我们发送时，事件走会话里的代理帧；手机发给我们时，手机另开一条 KCP 通道（自带密钥）。
  - 已在本机两端对测：我们发给“手机”、“手机”发给我们（3 个文件，含空文件和 700 KB 文件）、对方拒收。**未在真手机上试过。**
- **账号模式（同账号，A 级）：** `auth.rs` 证书握手（配对和缓存证书两种）已接进 `session.rs`，依据 HyperClix 的逻辑通道流程。
  - 两种模式用的是同一个逻辑通道：逻辑同步（信任级别 48，即分享服务）之后的“认证”槽位里，所有人模式放匿名临时密钥协商，同账号模式放证书握手。HyperClix 和 anDrop 在这一点上吻合。
  - 登录后：物理同步里报本机证书的短 ID 和设备类型（4 = PC）；逻辑同步带 uid 特征（8 字节随机 nonce 和 `SHA-256(nonce ‖ SHA-256(uid))`，陌生人看不出是哪个账号）。
  - 对方回的同步里 uid 特征和本账号一致，就做证书握手：双方各出示小米账号证书签发的设备证书，核对签发者、账号散列、设备类型和短 ID，会话密钥由握手导出。手机就此确认无误，雷达上和来件里都标为“已验证”。
  - 对方不是同账号（uid 特征不符或没有）：只有它是“所有人可见”、我们也可被发现时才走所有人模式，否则直接关掉逻辑通道（发 close，对方不用等超时）。
  - 我们接收时，手机若一开始就出示证书（缓存证书握手），用上次配对时存下的手机证书核对（`interop/xiaomi/peers/<短 ID>.der`，每次读取都重新校验）；没配对过的手机要先由电脑发一次，完成配对。
  - 手机把服务请求夹在握手里带来（HyperClix 叫 QuickConnect）时，从握手的私有数据里取出。
  - 登录后 mDNS 里的 4 字节标识改用证书短 ID，和物理同步里的一致。
  - 本机测过：同账号双向（会话层和适配器两层，收发各 3 个文件，雷达标为已验证，手机证书存档）；别的账号在隐藏时被拒、所有人可见时走所有人模式且不标验证；同账号 ID 但证书来自别的签发者时握手失败。
  - **待真机确认：** 小米手机在同账号时回的信任级别（HyperClix 作服务端回 16）、是否接受我们在物理同步里报的设备类型 4；手机先开口时是否总用缓存证书握手。
  - 其余底层：`pb.rs` 帧定义、`link.rs` KCP 链路（会话号 `0x12345678`，窗口 4096，nodelay 10 ms）。
- 适配器（`lan.rs`）：
  - 浏览 mDNS `_lyra-mdns._udp`，按 `AppData`（类型、4 字节标识、分享开关、名字、KCP 端口）和 `MediumType` 列出手机；没登录时分享开关关掉的从雷达上去掉，登录后保留（可能是同账号的手机，连上才知道；不是的话发送时报“这台手机既不是所有人可见，也没登录你的小米账号”）。
  - 本机“可被发现”时才在 mDNS 上广播自己（设备类型 21、名字最多 15 字节、UDP 端口），隐藏时撤掉，也不接受连接。
  - 一次只接一个传输，每次换一个新的 UDP 端口并重新广播。
  - 手机发来时，如果它不在 mDNS 列表里，就以“Xiaomi phone”这个名字临时列出。
  - 没登录时设置里显示“部分可用”，原因写明只支持“所有人可见”、不核实身份；登录后显示“可用”，同账号手机标“已验证”，其余手机照旧标“身份未验证”。
  - 本机测过：适配器收一台模拟手机发来的 3 个文件、再发回给它。**未在真手机上试过。**

- **账号：** 用户在 FreeDrop 设置里点“登录小米账号”，FreeDrop 显示小米官方的扫码登录二维码（`account.xiaomi.com` 的长轮询登录），
  用户用手机上已登录的小米账号扫码确认。之后 FreeDrop 在本机生成 P-256 设备密钥，把证书签名请求（CSR）发给小米的设备身份服务
  （`idm.api.io.mi.com`，按账号地区可能是 `de-` / `sg-` / `us-` / `ru-` / `i2-` 前缀）换回设备证书。
  - 私钥只在本机生成、只存本机（DPAPI / `0600`），从不上传。
  - 存在本机的还有：账号 UID、登录换来的服务令牌（用于证书续期）、设备证书。都在 `interop/xiaomi/` 下，可在设置里“退出登录并删除”。
  - 之后局域网直传**不再连小米服务器**；只在证书快到期时续期一次。
- **发现：** mDNS（小米的服务类型和 AppData TXT 字段，按 HyperClix 的定义）。
- **传输：** UDP 上的 KCP 可靠传输，账号证书双向认证（同一个小米账号），MiShare/MiExpress 文件流 AES-128-GCM。**A 级**。
- **范围：** 只做同账号的文件互传。HyperClix 里的投屏、通话、相机、剪贴板都不做。
- **不登录的路线：** 小米手机也是互传联盟成员，可以走 6.4 的 MTA（D 级，无需账号）。所以“登录小米账号”是可选的增强，不登录也能和小米手机互传。

### 6.4 互传联盟 MTA：OPPO / 一加 / realme（及 vivo、小米等成员）（**协议层和 Windows 无线层已实现，未经真机验证**）

依据：`kmod-midori/CatShare`（MIT，提交 `034a52b`，Android 上的 MTA 实现），代码在 `crates/freedrop-interop/src/mta/`；
`est/mtapy`（GPL-3.0）只作对照阅读。

- **发现：** 接收方广播 BLE 服务 `00003331-0000-1000-8000-008123456789`，带两段服务数据：
  - 6 字节一段，UUID 里带品牌号和“支持 5 GHz”；
  - 27 字节一段，带 2 字节随机 ID 和最多 15 字节的名字。

  发送方扫描到它，在雷达上显示，型号一栏是品牌：OPPO、realme、vivo、小米、一加、魅族、三星、联想。
- **协商：** 发送方连接接收方的 GATT 服务 `9955`。
  - 读状态特征 `9954`：接收方的 `DeviceInfo`，内含 P-256 临时公钥。
  - 建一个 Wi-Fi Direct 组，把组名、密码、MAC 用 ECDH 导出的密钥加密，连同 HTTPS 端口和自己的公钥写进特征 `9953`。
  - 加密是 AES-256-CTR，密钥是 ECDH 原始共享秘密，IV 固定为 ASCII `0102030405060708`。

  **没有“同一局域网”的模式：** 早先设计里写的“v2：同一局域网”在 CatShare 和 mtapy 里都找不到，已删去。每次传输都要 Wi-Fi Direct。
- **传输：** 接收方加入组，连 `wss://<组主>:<端口>/websocket`。
  - WebSocket 消息格式是 `action:<id>:<name>?<json>` / `ack:…`。顺序是 `versionNegotiation`，然后 `sendRequest`（任务号、发送方名字、首个文件名、文件数、总大小），用户同意后接收方 `GET /download?taskId=…`。
  - 下载内容是一个 ZIP 流，每个文件一项，名为 `<序号>/<文件名>`：deflate，带数据描述符，大文件用 ZIP64，和 Java `ZipOutputStream` 一样。
  - 结束时接收方发 `status`：`1 ok`、`2` 出错、`3 user refuse` 拒绝。
  - CatShare 之间还能用 `catShareText` 字段传文字；FreeDrop 收发都支持，同时附一个 `sharedText.txt`，给只收文件的手机。
- **手机只保留文件名：** 文件夹由宿主展开成文件（`caps.folders = false`），收到的路径去掉序号后按原样交给宿主。
- **加密与认证：**
  - BLE 上的 ECDH 是匿名的，只防旁听者拿到组密码。
  - HTTPS 证书每次新造，无从校验；FreeDrop 接收时把下载钉到 WSS 时看到的同一张证书。
  - 所以是 **D 级**：界面提示“对方身份未经验证”，每次来件都要确认。
- **一次一件：** 正在接收时，第二个发送方的请求会被忽略；隐藏（不是“所有人可见”）时不广播，写进来的请求也忽略。
- **平台无线层（`mta::Radio`）：**
  - 与平台无关的部分在 `mta/radio.rs`，有单元测试：
    - 广播按 Android 的排法拆成数据段（服务 UUID 和标志段放广播包，名字段放扫描响应），各 31 字节；
    - 扫描时按蓝牙地址把广播包和扫描响应拼回一台手机（`Sightings`）；
    - GATT 长写按偏移拼回（`Reassembly`），拼出一个完整 JSON 才算一次写入；
    - 组主地址：Android 组主固定在 `.1`（通常 `192.168.49.1`）。

    `tests/mta.rs` 的模拟无线层也走这些代码：广播拆成两段再拼回，GATT 写按 20 字节分片再拼回。
  - **Windows（`mta/winrt.rs`，只编译、未实际运行）：**
    - 扫描：`BluetoothLEAdvertisementWatcher` 主动扫描（名字在扫描响应里）；
    - GATT 客户端：按地址直连、不配对，读 `9954`、写 `9953`；长读长写由 Windows 自己做；
    - GATT 服务端：`GattServiceProvider` 提供 `9955` 服务，可连接地广播；读请求按偏移回应，写请求经 `Reassembly` 拼完整后交给协议层；
    - 广播：Windows 的 `BluetoothLEAdvertisementPublisher` **不能发扫描响应**，所以 MTA 广播拆成两条普通广播发出（服务 UUID + 标志段一条，名字段一条）。手机能否把两条拼起来要真机确认；CatShare 是从同一个扫描结果里读两段的，很可能拼不上，所以设置里 MTA 在 Windows 上显示“部分可用”并写明原因。**电脑发给手机不受影响**（手机广播、电脑扫描、电脑建组）；
    - 建组（电脑发送）：沿用 `freedrop-link` 的传统模式 Wi-Fi Direct 组，组名 `DIRECT-xy-FreeDrop`、16 位密码；频段由 Windows 决定（`prefer_5ghz` 忽略）；MAC 填占位 `02:00:00:00:00:00`；
    - 入组（电脑接收）：`WiFiAdapter` 扫描找到手机的 `DIRECT-` 网络，用密码连接（`WiFiReconnectionKind::Manual`），在新出现的地址里优先取 `192.168.49.x`，组主取 `.1`；结束时 `Disconnect()`，Windows 自己回到原来的网络。**入组期间电脑离开原来的 Wi-Fi**，除非网卡支持并发；Windows 会为这个网络留下一个 WLAN 配置文件；`WiFiAdapter::RequestAccessAsync` 需要系统的位置权限，没开时报错说明。
  - Linux：BlueZ GATT 和 `wpa_supplicant` P2P，暂不做；没有无线层时模块在设置里显示为“不可用”。
  - CLI：`--with oppo`（仅 Windows 有无线层）。
- **待真机确认：** OPPO/vivo/小米原生互传的细节以 CatShare 为准，CatShare 自己说和这些手机互通，FreeDrop 尚未实测：
  - Windows 拆成两条的广播手机是否认；手机是否接受 Windows 传统模式组和占位 MAC；
  - 手机的 GATT 写是否超过默认 MTU（Windows 服务端按偏移拼）；
  - 广播里的品牌号；
  - 原生手机对 `catShareText` 的处理；
  - 原生手机发来的 ZIP 是否带子目录。

### 6.5 华为分享（**设计**）

依据：`TakeruF/androp`（GPL-3.0-only，提交 `e16323d` 之后的版本）里的 `huawei_runtime.py`、`HuaweiLANDiscovery.swift` 和它的实机调查记录 `docs/huawei-share-research.md`。

- **发现：** CoAP（UDP）组播/广播发现，交换设备信息。
- **身份与会话：** 每台设备一把 RSA 长期密钥；会话密钥经 RSA 交换后用 AES-GCM 加密控制和数据；文件走 DFile 传输（动态端口）。
- **认证：** anDrop 的调查记录显示，华为的“标准接收路径”在“所有人可见”时要求华为根证书签发的证书链，第三方拿不到；
  能用的是华为对 Mac/苹果设备开放的兼容路径，它只做密钥交换、不验证证书链。所以对 FreeDrop 而言是**未认证（D 级）**；
  如果实测确认对方 RSA 公钥能长期固定，可在首次信任后钉住，升为 B 级。
- **已知限制**（来自 anDrop 的记录，未复核）：鸿蒙 4.2 及更早版本可能互相发现不了；熄屏/锁屏时的发现未完成。
- **授权：** anDrop 是 GPL-3.0-only，与 FreeDrop 相同，可以直接移植进主进程，文件头保留原作者版权。

---

## 7. 平台可行性

✔ = 计划做；△ = 能做但有前提；✗ = 不做或做不到。括号里是前提或理由。

| 协议 | Windows | Linux | Android（FreeDrop App） | macOS | iOS |
|------|---------|-------|------------------------|-------|-----|
| LocalSend v2 | ✔ | ✔ | ✔（需组播锁；与官方 App 抢 53317 端口） | ✔ | △（另一会话；需本地网络权限） |
| Quick Share 收（手机→电脑） | ✔ | ✔ | ✗（系统自带 Quick Share，重复） | ✔ | ✗ |
| Quick Share 发（电脑→手机） | △（BLE 叫醒，开发机蓝牙支持外设广播） | △（BlueZ 广播） | ✗ | △ | ✗ |
| 小米 Lyra（登录后） | ✔ | ✔ | ✗（小米手机自带；其他手机冒充小米 PC 意义不大） | △ | ✗ |
| 互传联盟 MTA（BLE + Wi-Fi Direct） | △（WinRT GATT；网卡要能当组主；入组时离开原 Wi-Fi） | ✗（暂无 Wi-Fi Direct） | ✗（手机自带） | ✗ | ✗ |
| 华为分享（兼容路径） | ✔ | ✔ | ✗（华为手机自带） | ✔ | ✗ |
| 原生 AirDrop | 见 AirDrop 会话 | | | | |

Android 列的理由：这些协议在对应品牌的手机上都是系统自带的，FreeDrop App 在 Android 上再实现一遍，只对“非该品牌的 Android 手机”有意义，
而这些手机能装 FreeDrop 时直接用 FreeDrop 协议更安全。LocalSend 是例外：任何平台的 LocalSend 用户都可能需要，所以 Android 上也做。

---

## 8. 接收确认

- 外部设备每次发来都要确认（`EXTERNAL-PROTOCOLS.md` 第 7 节；限流、60 秒超时由宿主做）。确认框显示协议、设备名、型号、认证强度提示；
  C 级大字显示核对码；D 级显示橙色提示。
- 各适配器在 `interop/<协议>/known.json` 记下接收过的设备（键、名字、首次时间），只用来判断“同名换了证书”（`identity_changed`），
  不用来自动接收。

---

## 9. 隐私：FreeDrop 会连哪些厂商服务器

只有一处：**小米账号登录和设备证书续期**。

| 什么时候 | 连哪里 | 发送什么 |
|----------|--------|----------|
| 用户在设置里点“登录小米账号”并扫码 | `account.xiaomi.com`（扫码登录） | 登录请求本身；用户在手机上确认 |
| 登录成功后、证书快到期时 | `idm.api.io.mi.com`（或同一服务的地区节点） | 本机生成的证书签名请求（只含公钥和设备标识）、登录令牌 |

- 其他协议全部只在局域网或蓝牙范围内通信，不连互联网。
- 不经过任何第三方服务器，FreeDrop 没有自己的服务器。
- 账号令牌、设备证书和私钥只存本机；“退出登录并删除”会删掉这些文件。
- 每个模块关着时不发任何包。打开时会在局域网里广播设备名（各协议都需要，界面写明）。

---

## 10. 授权与出处

| 上游 | 授权 | 用法 | 在 FreeDrop 里 |
|------|------|------|----------------|
| LocalSend 协议文档（`localsend/protocol`） | 仓库未声明授权 | 只读文档，自行实现 | `crates/freedrop-interop/src/localsend/` |
| adityatelange/quickshare-cli-py | MIT | 参考结构，用 Rust 重写 | `crates/freedrop-interop/src/quickshare/`；许可证 `licenses/quickshare-cli-py-MIT.txt` |
| Google Nearby 的 `.proto`（经 quickshare-cli-py） | Apache-2.0 | 消息定义，手写成 Rust 结构 | 同上；`licenses/google-nearby-Apache-2.0.txt` |
| ZeroFormStudio/HyperClix | MIT | 小米账号登录、设备证书（提交 `94b9a26`），用 Rust 重写；传输部分计划中 | `crates/freedrop-interop/src/xiaomi/`；`licenses/HyperClix-MIT.txt` |
| kmod-midori/CatShare | MIT | MTA 协议，用 Rust 重写（提交 `034a52b`） | `crates/freedrop-interop/src/mta/`；`licenses/CatShare-MIT.txt` |
| est/mtapy | GPL-3.0 | 只作对照阅读，未用其代码 | `NOTICE` 记出处 |
| TakeruF/androp | GPL-3.0-only | 小米互传“所有人可见”模式（已移植）；华为分享移植（计划） | `xiaomi/{wire,session,express}.rs`、`huawei/`；出处和版权写进 `NOTICE` |
| zheznanohana/nekodrop | GPL-2.0-only | 只读文档做对照，**不使用其代码** | — |

已引入代码的许可证文本在 `licenses/`，`NOTICE` 列出了出处；其余上游在实际引入时补上。

---

## 11. 需要用户配合

1. 真机：小米（用户已有，HyperOS / Android 16）可测 LocalSend（装官方 App）、MTA、小米 Lyra；
   OPPO / 一加 / realme、华为 / 荣耀、一台带谷歌服务的 Android（Pixel 或三星）分别需要借到。
2. 小米账号扫码登录：做到 6.3 时需要用户在 FreeDrop 里扫一次码。
3. 防火墙：外部模块会监听 UDP 53317（LocalSend）、动态 TCP 端口（Quick Share、MTA、华为）、mDNS 和 CoAP。
   Windows 第一次打开某个模块会弹防火墙提示，需要用户放行（FreeDrop 不会自己改防火墙）。

---

## 12. 进度与未完成

| 项 | 状态 |
|----|------|
| LocalSend 适配器 | 已实现，回环测试（双向、文件夹、文本、链接、拒绝、隐藏、取消清理、换证书、FreeDrop 标记），也在真实 `Node` 里测过（`tests/node.rs`）；未测官方客户端 |
| Quick Share 适配器（局域网） | 已实现，回环测试（双向、文件夹、核对码一致、文本和链接、拒绝、隐藏、取消清理），也在真实 `Node` 里测过；未测真机 |
| Quick Share 电脑 → 手机的 BLE 叫醒（`0xFE2C` 广告） | 未做；要经 `freedrop-ble` 的广告调度（`EXTERNAL-PROTOCOLS.md` 第 9 节）。没有它，只能发给正打开着 Quick Share 的手机 |
| 共享 mDNS 中心（`freedrop-net` 的 `MdnsHub`） | 已实现：一个响应器，同一服务类型只浏览一次、分发给所有订阅者，晚来的订阅者先收到已解析的实例。`NetConfig.mdns_hub` 让 FreeDrop 自己的发现用它，`QuickShare::with_hub` 让 Quick Share 用它。桌面端和 CLI 已经这样接好。没有真实网络上的测试（真起响应器会触发 Windows 防火墙提示） |
| 按地址隐藏已是 FreeDrop 的外部设备（第 4 节） | 未做，需要宿主侧 |
| LocalSend 私钥在 Windows 上用 DPAPI 包裹 | 未做，现在是数据目录里的普通文件（其他平台 `0600` 也未做） |
| LocalSend 发送时输入对方 PIN | 未做 |
| 互传联盟 MTA 协议层 | 已实现（第 6.4 节）。回环测试用模拟的无线层：双向、文件夹展开、文字、拒绝、隐藏、接收方取消后清理、空口上看不到组密码；ZIP 读写与 Python `zipfile`、`unzip` 互认。原生手机未测 |
| 互传联盟 MTA 平台无线层（`mta::Radio`） | Windows 已写（`mta/winrt.rs`，第 6.4 节），只编译未运行，未在开发机上建组或连网；平台无关部分（广播拆段与拼回、GATT 长写拼回）有单元测试，模拟无线层也走这些代码。Windows 发不了扫描响应，设置里显示“部分可用”。Linux、安卓未做 |
| 小米 Lyra 账号 | 已实现（第 6.3 节）：扫码登录、设备证书、对端证书校验、退出删除；设置页登录界面。只对本地模拟服务器测过 |
| 小米 Lyra 传输 | 两种模式都已接进适配器（发现、广播、监听、收发）：“所有人可见”移植自 anDrop；同账号按 HyperClix 的流程把证书握手放进会话。本机测过，未做真机测试 |
| 华为分享 | 只有设计（第 6.5 节） |
| Node 宿主侧、来件提示和协议标记 | AirDrop 会话已做（`EXTERNAL-PROTOCOLS.md` 第 12 节） |
| 应用接线（开关） | 已做。`freedrop_interop::switch::Switchable` 包住每个适配器：关着时报 `Off`，在设置里打开或关闭时当场建起或停掉真正的适配器，不用重启节点；关掉时它找到的设备一并报丢失。`standard_modules` 建出 LocalSend 和 Quick Share 两个开关；桌面端另加 AirDrop 的开关（`freedrop-proto-airdrop`，没有 awdl0 接口时显示为不可用及原因）。桌面端：`ui.json` 的 `protocols`（`ProtocolId → bool`，缺省为关），设置页“其他互传应用”一节每个协议一个开关和状态行（来自 `get_protocols` 和 `protocols_changed`），雷达页在屏且窗口可见时 `set_browsing(true)`。CLI：`--with localsend,quickshare,oppo,xiaomi`，`devices`、`send`、`send-text` 期间浏览，发送方打印比对码；设备列表在外部设备后注明“via 协议”，不核实身份的再注明“(identity not checked)”。`standard_modules` 另建 MTA（Windows 上带 WinRT 无线层，其他平台显示不可用）和小米互传两个开关。安卓端暂不接（`android.rs` 起节点时不带外部协议） |
