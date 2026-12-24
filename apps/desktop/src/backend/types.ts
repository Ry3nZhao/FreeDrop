// Shared data contract between the UI and any Backend implementation.
// Field names are camelCase on the wire (the Rust side uses serde rename_all = "camelCase").
// Fields marked "optional extension" are additions the UI can live without.

/** 'unknown' is a platform this UI build has no icon for. */
export type DeviceKind = 'windows' | 'linux' | 'android' | 'macos' | 'ios' | 'ipados' | 'harmonyos' | 'unknown'
export type Trust = 'mine' | 'known' | 'stranger'
/** Transfer protocol, see docs/EXTERNAL-PROTOCOLS.md. Absent means FreeDrop's own. */
export type Protocol = 'freedrop' | 'airdrop' | 'localsend' | 'quickshare' | 'xiaomi' | 'oppo' | 'huawei' | 'unknown'

export interface PeerCaps {
  files: boolean
  folders: boolean
  text: boolean
  links: boolean
}

export interface Device {
  id: string
  name: string
  kind: DeviceKind
  trust: Trust
  online: boolean
  /** optional extension: set for devices found over another vendor's protocol (always strangers) */
  protocol?: Protocol
  /** optional extension: model as the device states it, e.g. "iPhone16,1" */
  model?: string
  /** optional extension: what an external device accepts; absent means everything */
  caps?: PeerCaps
}

/** True for devices reached over another vendor's protocol (AirDrop, LocalSend, ...). */
export function isExternal(device: Device): boolean {
  return !!device.protocol && device.protocol !== 'freedrop'
}

export type ItemKind = 'file' | 'folder' | 'image' | 'text'

export interface TransferItem {
  name: string
  size: number
  kind: ItemKind
  /** optional extension: full text for kind === 'text' */
  text?: string
  /** optional extension: number of files inside (1 for a file, recursive count for a folder) */
  fileCount?: number
}

export type TransferState =
  | 'waiting'
  | 'transferring'
  | 'done'
  | 'declined'
  | 'cancelled'
  | 'failed'

export interface Transfer {
  id: string
  direction: 'send' | 'receive'
  peerId: string
  items: TransferItem[]
  state: TransferState
  bytesDone: number
  bytesTotal: number
  /** optional extension: display name of the peer (history keeps working after the peer is removed) */
  peerName?: string
  /** optional extension: epoch ms */
  createdAt?: number
  /** optional extension: image preview (data URL) shown on the incoming card */
  thumbnail?: string
  /** optional extension: where received items were saved */
  savedDir?: string
  savedPaths?: string[]
  /** optional extension: human-readable failure reason */
  error?: string
  /** optional extension: bytes an earlier, interrupted attempt had already delivered */
  resumedBytes?: number
  /**
   * optional extension: stopped early but can continue. Receive: what arrived is kept;
   * send: resendTransfer() offers the same files again.
   */
  resumable?: boolean
  /** optional extension: runs over a direct link (Wi-Fi Direct) instead of a shared network */
  direct?: boolean
  /** optional extension: another vendor's protocol carries this transfer */
  protocol?: Protocol
  /** optional extension: code both screens show; the users compare it before accepting */
  verificationCode?: string
  /** optional extension, incoming only: a known name now comes with a different key */
  identityChanged?: boolean
  /** optional extension, incoming only: the protocol does not prove who the sender is */
  unverified?: boolean
}

/** Health of one external protocol (`protocols_changed`). */
export interface ProtocolStatus {
  protocol: Protocol
  state: 'off' | 'unavailable' | 'starting' | 'ready' | 'degraded'
  reason?: string
  /** strangers can currently find this device over the protocol */
  discoverable: boolean
}

/** The Xiaomi account this computer is signed in with (小米互传). */
export interface XiaomiAccount {
  /** the account ID, masked (`12****89`) */
  account: string
  region: string
  /** when the device certificate runs out, Unix seconds */
  expires: number
}

/** A Xiaomi sign-in in progress: the QR code to scan with a phone on the same account. */
export interface XiaomiLogin {
  /** data URL of a PNG */
  image: string
  expiresIn: number
}

export type VisibilityMode = 'off' | 'mine' | 'everyone'

export interface VisibilityState {
  mode: VisibilityMode
  /** epoch ms; only set when mode === 'everyone' */
  expiresAt: number | null
}

/** How long "everyone" stays on before falling back to "mine". */
export const EVERYONE_DURATION_MS = 10 * 60 * 1000

export type LanguageSetting = 'auto' | 'zh-CN' | 'en'

/** Bluetooth discovery: off, while the window is open, or for as long as the app runs. */
export type BleMode = 'off' | 'window' | 'always'

export interface Settings {
  deviceName: string
  downloadDir: string
  clipboardSync: boolean
  /**
   * optional extension: still talk to FreeDrop 1.1 and older over Bluetooth, whose introduction is
   * not encrypted (docs/SECURITY-TRANSPORT.md). Off by default.
   */
  allowLegacyPeers?: boolean
  language: LanguageSetting
  autostart: boolean
  ble: BleMode
  /** seconds of silence after which a device seen over Bluetooth is dropped; 0 = never */
  bleExpiry: number
  /** this platform has a Bluetooth backend (otherwise the setting is hidden) */
  bleSupported: boolean
  /** check for updates once a day; null until the user answered the first-start question */
  updateCheck: boolean | null
  /** download updates by themselves (desktop: install them when the app quits) */
  updateAuto: boolean
  /** beta channel: GitHub prereleases too */
  updateBeta: boolean
}

/** How this copy was installed: decides whether it can update itself. */
export type InstallKind = 'nsis' | 'msi' | 'appimage' | 'deb' | 'rpm' | 'app' | 'apk' | 'none'

export interface AvailableUpdate {
  version: string
  notes: string | null
  /** RFC 3339 */
  date: string | null
  /** the release page on GitHub */
  page: string
  prerelease: boolean
  /** bytes, when known */
  size: number | null
}

/** The updater (src-tauri/src/update/mod.rs, docs/UPDATER-DESIGN.md). */
export interface UpdateStatus {
  /** this build has the updater key; otherwise there are no updates */
  configured: boolean
  current: string
  channel: 'stable' | 'beta'
  install: InstallKind
  /** the app can install updates itself (otherwise: "download" opens the release page) */
  canInstall: boolean
  /** with automatic updates on, a downloaded update is installed when the app quits */
  installsOnExit: boolean
  /** first start: ask whether to check for updates */
  ask: boolean
  checking: boolean
  /** epoch ms, 0 = never */
  lastCheck: number
  error: string | null
  available: AvailableUpdate | null
  skipped: string | null
  phase: 'idle' | 'downloading' | 'ready' | 'installing' | 'failed'
  /** 0..1 while downloading, when the size is known */
  progress: number | null
}

/** "Report a problem": the prefilled GitHub issue and what it contains (already redacted). */
export interface FeedbackDraft {
  url: string
  version: string
  system: string
  logs: string
}

/** State of the shared clipboard engine (polled while the settings page is open). */
export interface ClipboardStatus {
  state: 'stopped' | 'running' | 'unsupported'
  /** a backend exists for this system */
  supported: boolean
  /** the user's switch (Settings.clipboardSync) */
  enabled: boolean
  backend?: string
  /** why it is unsupported (raw text from the shell) */
  reason?: string
  /** epoch ms of the last content actually exchanged in either direction */
  lastSyncAt?: number
  maxBytes: number
}

export type PairingPhase =
  | 'idle'
  | 'showing_code'
  | 'joining'
  | 'success'
  | 'wrong_code'
  | 'timeout'
  /** any other failure; `reason` explains */
  | 'failed'
  | 'cancelled'

export interface PairingState {
  phase: PairingPhase
  /** six digits, present while phase === 'showing_code' */
  code?: string
  /** epoch ms when the code stops being valid */
  expiresAt?: number
  /** the device that was paired, present when phase === 'success' */
  peer?: Device
  /** raw explanation from the core, present for phase 'failed' (and sometimes 'timeout' / 'wrong_code') */
  reason?: string
}

/** Where the UI runs; 'web' is a plain browser (mock). */
export type Platform = 'android' | 'ios' | 'windows' | 'linux' | 'macos' | 'web'

/** Windows: the accent palette Windows derives from the user's accent colour (`#rrggbb`). */
export interface AccentPalette {
  light3: string
  light2: string
  light1: string
  base: string
  dark1: string
  dark2: string
  dark3: string
}

/** Windows: what the Fluent theme needs from the system. Elsewhere `{ mica: false, accent: null }`. */
export interface SystemTheme {
  /** the window has a Mica backdrop (Windows 11): the UI leaves its background transparent */
  mica: boolean
  accent: AccentPalette | null
}

// --- Android only -----------------------------------------------------------

/** One file another app shared with FreeDrop (a content URI; pass `uri` to sendFiles). */
export interface ShareItem {
  uri: string
  name: string
  /** bytes, -1 when the source does not say */
  size: number
  mime: string
}

/** What was shared into the app and waits for the user to pick a device. */
export interface PendingShare {
  text: string | null
  files: ShareItem[]
}

/** 'denied' can still be asked for; 'blocked' can only be changed in system settings. */
export type PermissionState = 'granted' | 'denied' | 'blocked' | 'not_needed'
export type ShizukuState = 'not_installed' | 'not_running' | 'not_authorized' | 'authorized'

export interface AndroidStatus {
  sdk: number
  notifications: PermissionState
  nearbyWifi: PermissionState
  /** exempt from battery optimisation */
  batteryExempt: boolean
  /** the foreground service is running */
  backgroundRunning: boolean
  shizuku: ShizukuState
  /** the Shizuku clipboard helper is running */
  shizukuActive: boolean
  shizukuError: string | null
  /** why the core could not start, if it did not */
  coreError: string | null
  /** the Bluetooth radio as the native side sees it */
  ble?: { bluetooth: 'on' | 'off' | 'none'; permission: 'granted' | 'denied' }
  /** The FreeDrop keyboard: in use, turned on in system settings but not in use, or off. */
  ime?: 'default' | 'enabled' | 'off'
}

/**
 * The FreeDrop keyboard's settings (`config.json`, owned by crates/freedrop-keyboard/src/config.rs;
 * same field names). The keyboard runs in its own process and reads them when it next opens.
 */
export interface ImeConfig {
  /** Dictionary size (docs/IME-DESIGN.md, section 3). */
  tier: 'lite' | 'standard' | 'full'
  learning: boolean
  relay_clipboard: boolean
  touch_areas: 'off' | 'standard' | 'strong'
  personal_touch: boolean
  show_touch_areas: boolean
  double_space: boolean
  auto_cap: boolean
  split: 'auto' | 'on' | 'off'
  /** Space between the keys and the screen's left, right and bottom edges. */
  edge_margin: 'auto' | 'none' | 'standard' | 'wide'
  /** Key clicks (the system's own sounds). */
  sound: boolean
  /** Vibrate on key presses. */
  haptics: boolean
  /** Fuzzy pinyin pairs turned on, such as 'z-zh' (see FUZZY_PAIRS). */
  fuzzy: string[]
  /** Text replacements: typing `code` offers `phrase`. */
  shortcuts: { code: string; phrase: string }[]
}

/** Fuzzy pinyin pairs the keyboard knows (freedrop_ime::Rule), in the order shown. */
export const FUZZY_PAIRS = [
  'z-zh',
  'c-ch',
  's-sh',
  'n-l',
  'f-h',
  'r-l',
  'an-ang',
  'en-eng',
  'in-ing',
  'ian-iang',
  'uan-uang',
] as const

export type AndroidAction =
  | 'notifications'
  | 'nearby_wifi'
  | 'battery'
  | 'shizuku'
  | 'app_settings'
  | 'bluetooth'
  /** system settings where keyboards are turned on (the user's own step) */
  | 'ime_enable'
  /** the system's keyboard picker */
  | 'ime_pick'

/** Room taken by system bars / cutout / keyboard, in CSS pixels. */
export interface SafeInsets {
  top: number
  bottom: number
  left: number
  right: number
  keyboard: number
}

/** Event name -> payload. `devices_changed` carries no payload: re-fetch the lists. */
export interface BackendEvents {
  devices_changed: undefined
  transfer_updated: Transfer
  /** A transfer that needs the user's decision (trust != 'mine'). */
  incoming_request: Transfer
  pairing_state: PairingState
  /** Not in the first contract draft: lets the tray / core change visibility and tell the UI. */
  visibility_changed: VisibilityState
  /** External protocols (AirDrop, LocalSend, ...) started, stopped or changed health. */
  protocols_changed: ProtocolStatus[]
  /** Android: something was shared into the app (fetch it with android.takeShare). */
  android_share: undefined
  /** Android: permissions / Shizuku / background state may have changed. */
  android_status: undefined
  android_insets: SafeInsets
  /** Android: a page should be opened (fetch which with android.takeOpen). */
  android_open: undefined
  update_status: UpdateStatus
}

export type BackendEventName = keyof BackendEvents
export type Unsubscribe = () => void
