# 外部协议设备：抽象层设计

本文定义 FreeDrop 怎样接入“别家的互传协议”：Apple AirDrop、LocalSend、Google Quick Share、小米互传、OPPO 互传、华为分享，
以及以后可能加入的其他协议。目标是**所有外部协议共用一套接口、一套数据模型、一套雷达显示和安全规则**，
每个协议只写一个适配器，不各自去改核心和界面。

AirDrop 部分的具体设计见 `docs/AIRDROP.md`。本文只讲各协议共用的那一层。

状态：设计已定，代码在 `crates/freedrop-core/src/external.rs`（本分支 `claude/native-airdrop-93fca1` 开始实现）。

## 1. 名词

| 名词 | 含义 |
|------|------|
| 协议（protocol） | 一种互传协议。用短字符串 `ProtocolId` 标识：`freedrop`（自家）、`airdrop`、`localsend`、`quickshare`、`xiaomi`、`oppo`、`huawei` |
| 外部设备（external peer） | 通过非 `freedrop` 协议发现的设备 |
| 适配器（adapter） | 实现 `ExternalProtocol` 接口的一段代码，负责一个协议的发现、广播、握手和收发 |
| 宿主（host） | FreeDrop 核心（`Node`），负责设备列表、确认框、落盘、记录和事件 |
| 工作进程（worker） | 跑在独立进程里的适配器，用于许可证和 GPL-3.0 不兼容、或者需要隔离的代码，经 JSON Lines 和宿主通信 |

## 2. 设计原则

1. **核心只认一个设备列表。** 外部设备和 FreeDrop 设备都是 `Device`，前端的雷达、发送面板、记录页不分两套。
2. **外部设备永远是陌生人。** 它们没有经过 FreeDrop 的 TLS 双向认证和 SPAKE2 配对，身份全是对方自报的。
   所以永远不是“我的设备”、不自动接受、不参与剪贴板、不参与配对（第 7 节）。
3. **落盘只由宿主做。** 适配器拿到的是宿主给的写入句柄，文件名清洗、重名编号、原子写入、空间检查都由核心统一处理，
   和 FreeDrop 自己的传输共用 `sanitize.rs`。
4. **许可证边界清楚。** 和 GPL-3.0-only 兼容的代码（MIT、Apache-2.0、BSD、GPL-3.0）可以写成进程内适配器；
   GPL-2.0-only 等不兼容的代码只能放进工作进程（第 6 节）。
5. **不自动合并设备。** 同一台手机可能同时出现在 FreeDrop 和 Quick Share 里，但两边没有共同的可信标识，按名字合并会被同名冒充利用，
   所以分开显示、带协议角标（第 5 节）。

## 3. 数据模型

### 3.1 `Device` 的扩展

在 `crates/freedrop-core/src/model.rs` 的 `Device` 上加字段，全部可选，旧前端忽略它们也能工作：

```rust
pub struct Device {
    pub id: DeviceId,          // 外部设备用合成 ID，见 3.2
    pub name: String,          // 对方自报的名字
    pub kind: DeviceKind,      // 新增 Ios、Ipados、Harmonyos
    pub trust: Trust,          // 外部设备只会是 Stranger（或 Known，见 7）
    pub online: bool,
    /// 走哪个协议。`freedrop` 时不序列化，旧数据照常读。
    #[serde(default, skip_serializing_if = "ProtocolId::is_freedrop")]
    pub protocol: ProtocolId,
    /// 对方自报的型号，比如 "iPhone15,2"、"Pixel 8"，只用于显示和图标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 这台设备在这个协议下能收什么。FreeDrop 设备不填（全都能）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<PeerCaps>,
    /// 协议能证明到什么程度（第 7.1 节）。FreeDrop 设备不填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<PeerAuth>,
}

pub struct PeerCaps {
    pub files: bool,
    pub folders: bool,   // 不支持时，发文件夹会被宿主展开或拒绝
    pub text: bool,      // 纯文本
    pub links: bool,     // URL 单独成项（AirDrop、Quick Share 会在对方打开浏览器）
}
```

前端 JSON 示例：

```json
{ "id": "k3v…", "name": "Ryen 的 iPhone", "kind": "ios", "trust": "stranger", "online": true,
  "protocol": "airdrop", "model": "iPhone16,1",
  "caps": { "files": true, "folders": false, "text": true, "links": true } }
```

`Transfer` 同样加 `protocol`（`freedrop` 时省略）。`IncomingRequest.peer` 就是上面的 `Device`。

`DeviceKind` 新增 `ios`、`ipados`、`harmonyos`。老版本把不认识的值读成 `unknown`（已有 `#[serde(other)]`），不会出错。

### 3.2 外部设备的 ID

外部设备没有 Ed25519 公钥，但核心和前端处处用 `DeviceId`（发送、记录、确认框）。所以给它合成一个：

```
DeviceId = SHA-256("freedrop/external/v1" || protocol || 0x00 || peer_key)[..20]
```

- `peer_key` 由适配器给出，要求**在一次可见期内稳定**：AirDrop 用 mDNS 服务实例名，LocalSend 用 `fingerprint`，
  Quick Share 用 endpoint ID，等等。重启后变了没关系，只是会显示成一台新设备。
- 加了协议前缀和域分隔串，合成 ID 不可能和真正的 FreeDrop 设备 ID 撞上，也不可能跨协议撞上。
- 宿主维护 `DeviceId → (protocol, peer_key)` 的映射，`send_files(device)` 据此路由到适配器。

### 3.3 协议状态

每个协议有一个状态，前端在设置页和雷达底部显示：

```rust
pub enum ProtocolState {
    Off,                         // 用户在设置里关了
    Unavailable { reason: String }, // 例如“这张网卡不支持 AirDrop”“未安装网卡组件”
    Starting,
    Ready,                       // 能发现、能发送；能否被发现看可见性
    Degraded { reason: String }, // 例如 AirDrop 按需模式下网卡还在 Windows 手里
}
```

新事件 `Event::ProtocolsChanged(Vec<ProtocolStatus>)`，`ProtocolStatus { protocol, state, discoverable: bool }`。

## 4. 适配器接口

### 4.1 进程内适配器（Rust trait）

```rust
#[async_trait]
pub trait ExternalProtocol: Send + Sync + 'static {
    fn id(&self) -> ProtocolId;

    /// 启动。之后通过 host 回报发现、来件和状态。
    async fn start(&self, host: Arc<dyn ExternalHost>) -> Result<()>;

    /// 可见性变了（见第 8 节）。`Hidden` 时不得接受陌生来件，并尽量不广播。
    async fn set_presence(&self, presence: Presence);

    /// 前端打开或关闭了发送面板。需要主动扫描、扫描有代价（AirDrop 要接管网卡、
    /// LocalSend 扫描会暴露自己）的协议，只在 `true` 期间扫描。
    async fn set_browsing(&self, on: bool);

    /// 发给 `peer`（适配器自己给出的 peer_key）。
    /// 返回时传输已结束：成功、被拒、取消或失败。进度经 `ctl` 汇报。
    async fn send(&self, peer: &str, offer: OutgoingOffer, ctl: TransferCtl) -> Result<SendOutcome>;

    async fn shutdown(&self);
}

pub enum Presence {
    Hidden,
    Everyone { name: String, kind: DeviceKind, until: Option<u64> },
}

pub struct OutgoingOffer {
    pub items: Vec<OutgoingItem>,
    pub thumbnail: Option<Thumbnail>,   // 宿主已生成的预览图，AirDrop 等协议会带给对方
}

pub enum OutgoingItem {
    File { path: PathBuf, name: String, size: u64, mime: Option<String> },
    Folder { path: PathBuf, name: String },    // caps.folders == false 时宿主先展开
    Text(String),
    Link(String),
}

pub enum SendOutcome { Done, Declined, Cancelled }
```

### 4.2 宿主回调

```rust
#[async_trait]
pub trait ExternalHost: Send + Sync + 'static {
    fn peer_found(&self, peer: ExternalPeer);              // 同 key 再报一次就是更新
    fn peer_lost(&self, protocol: ProtocolId, key: &str);
    fn state(&self, protocol: ProtocolId, state: ProtocolState);

    /// 有陌生设备要发东西来。宿主弹确认框，等用户决定。
    /// 同意时返回 `IncomingSink`，适配器把内容写进去；拒绝或超时返回 `None`。
    async fn incoming(&self, request: ExternalIncoming) -> Option<IncomingSink>;
}

pub struct ExternalPeer {
    pub protocol: ProtocolId,
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    pub model: Option<String>,
    pub caps: PeerCaps,
    pub auth: PeerAuth,
}

pub struct ExternalIncoming {
    pub protocol: ProtocolId,
    pub key: String,              // 若对方没被发现过，适配器先 peer_found 再报来件
    pub items: Vec<TransferItem>, // 对方声明的清单（名字、大小、类型）
    pub text_preview: Option<String>,
    pub thumbnail: Option<Thumbnail>,
}
```

`IncomingSink` 是宿主实现的写入句柄：

```rust
impl IncomingSink {
    /// 新建一个文件。`path` 是对方给的相对路径分量，宿主负责清洗和重名编号。
    pub async fn file(&mut self, path: &[String], size: Option<u64>) -> Result<IncomingFile>;
    pub async fn text(&mut self, text: String) -> Result<()>;
    pub async fn link(&mut self, url: String) -> Result<()>;
    /// 全部写完。宿主把 `.part` 原子改名、更新记录、发事件。
    pub async fn finish(self) -> Result<()>;
    /// 失败或对方取消：宿主删掉未完成的文件。
    pub async fn fail(self, reason: &str);
    /// 用户在本机点了取消时变为就绪，适配器应尽快断开。
    pub fn cancelled(&self) -> impl Future<Output = ()>;
}
// IncomingFile 实现 AsyncWrite，写入的字节自动计入进度。
```

`TransferCtl`（发送侧）提供 `waiting()`（等对方确认中）、`progress(bytes_done)`、`cancelled()`。

### 4.3 宿主怎样用

- `Node::start` 的 `Backends` 增加 `external: Vec<Arc<dyn ExternalProtocol>>`。
- `list_devices()` 返回 FreeDrop 设备在前、外部设备在后的合并列表；`DevicesChanged` 事件同理。
- `send_files` / `send_text` 按 `DeviceId` 查映射：是外部设备就转给对应适配器，由宿主建 `Transfer` 记录、发进度事件。
- `respond_incoming` / `cancel_transfer` 对外部来件同样有效：宿主把决定交还给挂起的 `incoming()` 调用。
- 设置里加 `protocols: BTreeMap<ProtocolId, bool>`，关掉就 `shutdown` 对应适配器。

## 5. 雷达与列表

- **一台设备一个气泡，带协议角标。** FreeDrop 设备没有角标；外部设备右下角显示协议小图标（AirDrop 用通用的“无线”图形，不用苹果的商标图）。
- **排序：** 我的设备 → FreeDrop 陌生设备 → 外部设备。外部设备之间按协议、再按名字。
- **同名不合并：** 两个同名设备都显示，靠角标区分。确认框里写明“通过 AirDrop / Quick Share / …，未经 FreeDrop 验证”。
- **离线：** 外部设备丢失后 30 秒从雷达移除（FreeDrop 设备的规则不变）。外部设备不进“我的设备”页，也不能被“移除”。
- **能力：** 发送面板按 `caps` 灰掉不支持的内容（例如对方不收文件夹，宿主先展开成文件；不收文本就把文本存成 `.txt` 发过去或者灰掉，由适配器在 caps 里声明）。
- **状态：** 某协议 `Degraded`/`Unavailable` 时，雷达底部给一行提示，例如“AirDrop 需要接管网卡，点击开始”。

## 6. 进程外适配器（工作进程）

GPL-2.0-only 的代码（例如 nekodrop 自己写的协议实现）不能链接进 FreeDrop。这类适配器做成独立程序 `freedrop-worker-<protocol>`，
宿主用一个通用的进程内适配器 `WorkerProtocol` 包住它，对核心来说和进程内适配器没有区别。

**通信：** 子进程的 stdin/stdout，每行一个 JSON 对象（JSON Lines），UTF-8。stderr 只用于日志。

| 方向 | `op` | 字段 | 对应 |
|------|------|------|------|
| 宿主 → 工作进程 | `hello` | `worker_api`（=1）、`device_name`、`kind`、`staging_root` | `start` |
| | `presence` | `mode`（`hidden`/`everyone`）、`until` | `set_presence` |
| | `browse` | `on` | `set_browsing` |
| | `send` | `transfer`（宿主生成的 ID）、`peer`、`items`（含本机绝对路径）、`thumbnail`（base64） | `send` |
| | `decision` | `request`、`accept`、`staging_dir`（同意时） | `incoming` 的返回 |
| | `cancel` | `transfer` 或 `request` | 取消 |
| | `shutdown` | — | `shutdown` |
| 工作进程 → 宿主 | `ready` | `worker_api`、`protocol`、`caps` | — |
| | `peer` / `peer_lost` | `ExternalPeer` 的字段（含 `auth`）/ `key` | `peer_found` / `peer_lost` |
| | `state` | `ProtocolState` | `state` |
| | `incoming` | `request`（工作进程生成的 ID）、`ExternalIncoming` 的字段（含 `auth`、`verification_code`、`identity_changed`） | `incoming` |
| | `verification_code` | `transfer`、`code` | `TransferCtl::verification_code` |
| | `progress` | `transfer` 或 `request`、`bytes` | 进度 |
| | `received` | `request`、`files`（相对 `staging_dir` 的路径）、`texts`、`links` | `IncomingSink::finish` |
| | `result` | `transfer` 或 `request`、`outcome`（`done`/`declined`/`cancelled`/`failed`）、`reason` | 结束 |

接收时，工作进程只往宿主为这次来件新建的 `staging_dir` 里写；`received` 之后，宿主逐个清洗文件名、搬到下载目录，
`staging_dir` 之外的任何路径一律不认。这样工作进程本身也可以放进低权限沙箱（Windows AppContainer / Linux 无特权用户）。

工作进程崩溃时，宿主把它的设备全部标为离线、进行中的传输标为失败，按退避重启（1 s、5 s、30 s，之后停在 `Unavailable`）。

## 7. 安全规则（所有协议必须遵守）

   以后可以有 `Known`（“以前收发过”），**永远不会是 `Mine`**。
0. **认证强度（`PeerAuth`）：** `Verified`（证书链到可信根）、`Pinned`（首次接触后钉住密钥）、`CompareCode`（两边显示短码让用户比对）、
   `None`（任何人都能冒充）。适配器按协议实际做到的如实填，拿不准就填 `None`（默认值）。
   - 界面对 `CompareCode` 和 `None` 给出明确警告；`CompareCode` 的来件和发送都把比对码显示出来。
   - 判断用 `PeerAuth::warns()`，不要靠枚举的大小顺序。
   - `identity_changed`（同名设备换了密钥）时，确认框醒目提示，并且这次不允许“总是接受”。
   - 即使是 `Verified`，外部设备也仍然是陌生人，下面各条照样适用。
1. 外部设备的 `trust` 只会是 `Stranger`。
2. **不自动接受**外部来件，不管设置里对“我的设备”怎么配。以后如果加“总是接受这台设备”，也只能按协议给出的、可验证的身份
   （例如 LocalSend 的证书指纹），不能按名字和型号（winawdl 的 README 也写明了按名字接受会被同名设备利用）。
3. 外部设备不参与剪贴板同步、配对、组同步、Wi‑Fi Direct 凭据交接、蓝牙引见。
4. 确认框、通知里一律注明协议和“未经 FreeDrop 验证”，名字按纯文本渲染（Vue 默认转义）。
5. **防骚扰：** 每个外部设备同时最多一个待确认来件，全部外部来件同时最多三个，多出的直接拒绝；确认框 60 秒没人理就按拒绝处理。
6. 收到的文件只存不开。`Link` 只显示，用户点了才用系统浏览器打开，只接受 `http`/`https`。
7. 大小：对方声明的总大小超过磁盘剩余空间时直接拒绝；实际写入超过声明大小时中止。
8. 各协议自身的加密照用协议规定（AirDrop 是 TLS，LocalSend 是 HTTPS 或明文 HTTP），FreeDrop 不降低它，也不声称比它更强。
   **明文协议（例如 LocalSend 的 HTTP 模式）默认不接受**，设置里单独开关。具体见各协议文档和 `docs/SECURITY-TRANSPORT.md`。

## 8. 可见性映射

FreeDrop 的可见性（“仅我的设备” / “所有人（10 分钟）”）同时控制所有外部协议：

| FreeDrop | 外部协议 |
|----------|----------|
| 仅我的设备（默认） | `Presence::Hidden`：不广播、不接收陌生来件。打开发送面板时仍可扫描和发送 |
| 所有人（10 分钟） | `Presence::Everyone`：各协议都可被发现、可以接收；10 分钟后随 FreeDrop 一起回落 |

这和 AirDrop 自己的“所有人（10 分钟）”语义一致。AirDrop 的“仅限联系人”需要 Apple ID，本期不做。

## 9. 共享资源

- **mDNS：** AirDrop、Quick Share、小米互传、华为分享、FreeDrop 自己都用 mDNS。**不要各自在 5353 上开套接字**
  （Windows 上和系统的 mDNS 抢端口，Mac 上会被 mDNSResponder 收走，开发笔记里已经踩过）。
  局域网上的协议共用 `freedrop-net` 里一个 mDNS 中心（注册服务、订阅浏览），由 interop 会话实现。
  AirDrop 例外：它的 mDNS 只在 `awdl0` 这一块虚拟网卡上跑，由 AirDrop 适配器自己管（见 `AIRDROP.md`）。
- **BLE：** AirDrop、Quick Share、OPPO 互传都要发 BLE 广告。经 `freedrop-ble` 的广告调度统一发，避免互相覆盖（各平台同时能发的广告数有限）。
- **端口：** 每个协议在自己的文档里列出端口和防火墙规则，安装程序统一放行。已知：FreeDrop QUIC（随机 UDP）、单播补发 UDP 25353、
  AirDrop TCP 8771（只在 `awdl0` 上）、LocalSend 53317。

## 10. 代码位置和许可

| 位置 | 内容 | 许可 |
|------|------|------|
| `crates/freedrop-core/src/external.rs` | 本文的 trait、模型、ID 派生、`WorkerProtocol` | GPL-3.0-only |
| `crates/freedrop-proto-<name>/` | 进程内适配器，每个协议一个 crate | GPL-3.0-only（本项目代码）+ 上游许可 |
| `workers/<name>/` | 工作进程源码，自带 `LICENSE` | 按上游，例如 GPL-2.0-only |
| `NOTICE`、`licenses/` | 每一份引入的代码：出处、提交号、许可全文 | — |

## 11. 分工

- **AirDrop 会话（本分支）：** `external.rs` 的 trait、模型、合成 ID、`Node` 接线、前端协议角标和 `DeviceKind` 扩展、AirDrop 适配器。
- **interop 会话：** LocalSend、Quick Share、小米、OPPO、华为五个适配器（实现 `ExternalProtocol`，或做成工作进程），共享 mDNS 中心。
  需要扩展接口时，改本文并在这里记一笔，两边对齐后再改代码。

## 12. 变更记录

- 2026-12-23：初版（AirDrop 会话）。
- 2026-12-23（interop 会话，分支 `claude/interop-protocols-e30443`，提交 c430d17；AirDrop 会话已确认）：加认证强度和比对码，全部是新增字段。
  - `external.rs`：新枚举 `PeerAuth { Verified, Pinned, CompareCode, None }`（对应 `docs/INTEROP.md` 第 3 节的 A/B/C/D）；
    `ExternalPeer.auth`；`ExternalIncoming.auth`、`verification_code: Option<String>`、`identity_changed: bool`；
    `TransferCtl::verification_code(&self, code)`（默认空实现，发送方显示比对码用）。
  - `model.rs`：`Device.auth: Option<PeerAuth>`（FreeDrop 设备为 `None`，不序列化）；`IncomingRequest.verification_code`、
    `identity_changed`（空时不序列化）。
  - 原因：Quick Share 两边都显示 4 位比对码，用户比对后才算认证；LocalSend 是首次信任后钉住证书，同名换证书要醒目提示；
    任务要求界面对弱认证协议（`CompareCode`、`None`）给出明确警告。AirDrop 不带联系人时可填 `None`。
  - 还没做（宿主侧，AirDrop 会话）：`Node` 把 `ExternalIncoming` 的这三项带进 `IncomingRequest`；`TransferCtl::verification_code`
    发一个事件给前端；前端显示警告、比对码和“身份已变化”。
- 2026-12-24（AirDrop 会话）：确认上一条，原样收进 `claude/native-airdrop-93fca1`（cherry-pick 为 39b3348），并补充：
  - `PeerAuth::warns()`：`CompareCode`、`None` 为真，界面据此警告，不靠枚举顺序；
  - 发送方的比对码放进 `Transfer.verification_code`（空时不序列化），宿主收到 `TransferCtl::verification_code` 后更新它并发 `TransferUpdated`，
    前端不用新增事件；
  - 工作进程协议（第 6 节）加上 `auth`、`verification_code`、`identity_changed` 字段和 `verification_code` 消息；
  - 第 7 节加第 0 条（认证强度的用法）。AirDrop“所有人”模式填 `None`：发送时钉住接收方证书只防中途换人，不算 `Pinned`。
- 2026-12-24（AirDrop 会话）：宿主侧接好，代码在 `crates/freedrop-core/src/node/ext.rs`，用假适配器测过（`crates/freedrop-core/tests/external.rs`）。
  - 接入：`Backends.external: Vec<Arc<dyn ExternalProtocol>>`；`freedrop_net::NetConfig.external` 原样传进去，默认空。
    `Node::start` 逐个 `start`，失败的协议记为 `Unavailable`，不影响节点启动。
  - 新事件 `Event::ProtocolsChanged(Vec<ProtocolStatus>)`（第 3.3 节），新方法 `Node::protocol_statuses()`、`Node::set_browsing(on)`。
    桌面端转成 `protocols_changed` 事件。
  - 可见性：`set_visibility` 和定时器里都会同步 `Presence`，只在变化时调用适配器的 `set_presence`。“所有人”到期后自动变 `Hidden`。
  - 列表：外部设备排在 FreeDrop 设备后面，按协议、名字排序；丢失 30 秒后才移除。
  - 发送：`send_files`、`send_text`、`resend_transfer` 遇到外部设备 ID 时交给适配器。对端不收文件夹（`caps.folders` 为假）时，宿主先展开成文件
    （最多 1000 个，不跟随链接）。单个 http(s) 链接且对端 `caps.links` 时作为 `Link` 发。`send_open_files`（安卓无路径文件）暂不支持外部协议。
  - 接收：只在“所有人”可见时受理，发送方必须先 `peer_found` 报过；每个对端同时最多 1 个、总共最多 3 个等待中的请求；60 秒不答视为拒绝。
    提示里的 `peer.auth` 用本次请求的 `auth` 覆盖（可能比发现时弱）。缩略图只收 64 KiB 以内的 JPEG 或 PNG。
  - 写盘（`IncomingSink`）：顶层名字用 `reserve_unique` 占位，不覆盖已有文件；子路径走 `PathMapper` 和 `safe_join`；
    数据先写 `.freedrop-part`，`finish` 时改名；写入量超过声明的总大小就报错；`fail` 或适配器中途丢掉 sink 时删掉已写和已占位的内容。
  - 前端：传输带 `protocol`、`verificationCode`，请求另带 `identityChanged`、`unverified`（即 `auth.warns()`）。
    接收卡片显示“经 AirDrop”、弱认证提示、醒目的“身份已变化”警告和比对码；发送方等待时头像下显示比对码。
