// Shared data contract between the UI and any Backend implementation.
// Field names are camelCase on the wire (the Rust side uses serde rename_all = "camelCase").
// Fields marked "optional extension" are additions the UI can live without.

/** 'unknown' is a platform this UI build has no icon for. */
export type DeviceKind = 'windows' | 'linux' | 'android' | 'unknown'
export type Trust = 'mine' | 'known' | 'stranger'

export interface Device {
  id: string
  name: string
  kind: DeviceKind
  trust: Trust
  online: boolean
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

export interface Settings {
  deviceName: string
  downloadDir: string
  clipboardSync: boolean
  language: LanguageSetting
  autostart: boolean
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

/** Event name -> payload. `devices_changed` carries no payload: re-fetch the lists. */
export interface BackendEvents {
  devices_changed: undefined
  transfer_updated: Transfer
  /** A transfer that needs the user's decision (trust != 'mine'). */
  incoming_request: Transfer
  pairing_state: PairingState
  /** Not in the first contract draft: lets the tray / core change visibility and tell the UI. */
  visibility_changed: VisibilityState
}

export type BackendEventName = keyof BackendEvents
export type Unsubscribe = () => void
