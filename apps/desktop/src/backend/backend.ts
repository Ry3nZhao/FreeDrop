import type {
  AndroidAction,
  AndroidStatus,
  ImeConfig,
  BackendEventName,
  BackendEvents,
  ClipboardStatus,
  Device,
  FeedbackDraft,
  PendingShare,
  Platform,
  Protocol,
  XiaomiAccount,
  XiaomiLogin,
  ProtocolStatus,
  SafeInsets,
  Settings,
  SystemTheme,
  Transfer,
  Unsubscribe,
  UpdateStatus,
  VisibilityMode,
  VisibilityState,
} from './types'

/**
 * Everything the UI is allowed to know about the outside world.
 * Components and stores depend on this interface only; the implementation
 * (MockBackend or TauriBackend) is chosen once in ./index.ts.
 *
 * Operations that mirror Tauri commands use the same names in snake_case
 * (getSelf -> get_self, sendFiles -> send_files, ...).
 */
/** What only exists on Android (permissions, share sheet, Shizuku, system insets). */
export interface AndroidBridge {
  status(): Promise<AndroidStatus>
  /** Starts a system prompt or opens a settings page; the result shows up in status(). */
  action(action: AndroidAction): Promise<void>
  /** Takes what was shared into the app, if anything (it is handed out once). */
  takeShare(): Promise<PendingShare | null>
  insets(): Promise<SafeInsets | null>
  /** Takes the page the app was opened for ('ime': the keyboard's settings), if any. */
  takeOpen(): Promise<string | null>
  /** The FreeDrop keyboard's settings. */
  imeConfig(): Promise<ImeConfig>
  setImeConfig(patch: Partial<ImeConfig>): Promise<ImeConfig>
  /** Deletes the words and touch habits the keyboard learned on this phone. */
  clearImeLearned(): Promise<void>
}

export interface Backend {
  readonly kind: 'mock' | 'tauri'

  getPlatform(): Promise<Platform>
  /** Windows: Mica and accent colour for the Fluent theme (re-read when the window gains focus). */
  getSystemTheme(): Promise<SystemTheme>
  /** Only use when getPlatform() resolved to 'android'. */
  readonly android: AndroidBridge

  // --- devices ---------------------------------------------------------
  getSelf(): Promise<Device>
  /** Devices currently discoverable on the LAN (mine + known + strangers). */
  listDevices(): Promise<Device[]>
  /** Paired "my devices", including the ones that are offline right now. */
  listMyDevices(): Promise<Device[]>
  removeDevice(deviceId: string): Promise<void>

  // --- transfers -------------------------------------------------------
  /** Recent transfers, newest first. */
  listTransfers(): Promise<Transfer[]>
  /**
   * Returns the new transfer id. `paths` are absolute local paths; a folder is just its path.
   * On Android they are `content://` URIs (from pickFiles or a share).
   */
  sendFiles(deviceId: string, paths: string[]): Promise<string>
  sendText(deviceId: string, text: string): Promise<string>
  respondIncoming(transferId: string, accept: boolean): Promise<void>
  cancelTransfer(transferId: string): Promise<void>
  /** Offer the files of a failed send (with `resumable`) again; returns the new transfer id. */
  resendTransfer(transferId: string): Promise<string>
  /** Show the received items of a transfer in the system file manager. */
  revealTransfer(transferId: string): Promise<void>
  /** macOS / iOS: open the system settings where FreeDrop's "Local Network" access is switched. */
  openNetworkSettings(): Promise<void>

  // --- visibility ------------------------------------------------------
  getVisibility(): Promise<VisibilityState>
  /** Selecting 'everyone' starts a 10 minute window, after which the backend falls back to 'mine'. */
  setVisibility(mode: VisibilityMode): Promise<VisibilityState>

  // --- pairing ("my devices") -------------------------------------------
  /** Starts showing a six digit code. Progress arrives through the pairing_state event. */
  pairingStart(): Promise<string>
  /** Joins another device that shows `code`. The result arrives through the pairing_state event. */
  pairingJoin(code: string): Promise<void>
  pairingCancel(): Promise<void>

  // --- settings --------------------------------------------------------
  getSettings(): Promise<Settings>
  setSettings(patch: Partial<Settings>): Promise<Settings>

  /** Real engine state for the settings page: supported?, backend, last sync. */
  getClipboardStatus(): Promise<ClipboardStatus>

  // --- other vendors' protocols (LocalSend, Quick Share, ...) -------------
  /** One entry per protocol this build can speak; empty where none is available. Changes arrive as protocols_changed. */
  getProtocols(): Promise<ProtocolStatus[]>
  /** The switch in settings: starts or stops the protocol now and remembers the choice. */
  setProtocol(protocol: Protocol, enabled: boolean): Promise<ProtocolStatus[]>
  /** The radar is on screen: protocols that only look for devices meanwhile start or stop doing so. */
  setBrowsing(on: boolean): Promise<void>
  /** Null when not signed in; `{ error }` when the stored sign-in cannot be used. */
  getXiaomiAccount(): Promise<XiaomiAccount | { error: string } | null>
  /** Asks Xiaomi for a QR code (this contacts account.xiaomi.com). */
  startXiaomiLogin(region: string): Promise<XiaomiLogin>
  /** Resolves once the phone confirmed and this computer has its device certificate. */
  waitXiaomiLogin(): Promise<XiaomiAccount>
  cancelXiaomiLogin(): Promise<void>
  /** Deletes the account, key and certificates stored on this computer. */
  signOutXiaomi(): Promise<void>

  // --- platform pickers (not core commands; TauriBackend uses the dialog plugin) -----
  pickFiles(): Promise<string[]>
  /** Returns null when the user cancelled. */
  pickFolder(): Promise<string | null>

  /** Tells the shell which language the UI shows ("zh-CN" | "en") so native menus (tray) match. */
  setUiLocale(locale: string): Promise<void>

  // --- updates (docs/UPDATER-DESIGN.md) ---------------------------------------------
  updateStatus(): Promise<UpdateStatus>
  /** `manual`: "check now" (ignores the daily interval and the switch). Progress arrives as update_status. */
  updateCheck(manual: boolean): Promise<UpdateStatus>
  updateDownload(): Promise<UpdateStatus>
  /** Desktop: the app restarts (Windows: the installer takes over). Android: 'started' | 'needs_permission'. */
  updateInstall(): Promise<string>
  /** Do not remind me of this version (null: remind again). */
  updateSkip(version: string | null): Promise<UpdateStatus>
  /** "Report a problem": the prefilled issue (open it with openLink). */
  feedbackDraft(): Promise<FeedbackDraft>
  /** Opens one of the project's GitHub pages in the browser; other addresses are refused. */
  openLink(url: string): Promise<void>

  // --- events ----------------------------------------------------------
  on<E extends BackendEventName>(
    event: E,
    handler: (payload: BackendEvents[E]) => void,
  ): Unsubscribe

  /** Only the MockBackend provides this; the demo panel renders when it is present. */
  readonly demo?: DemoControls
}

export type SendOutcome = 'accept' | 'decline' | 'fail'

export interface DemoPeer {
  device: Device
  online: boolean
}

export interface DemoControls {
  readonly state: { auto: boolean; nextOutcome: SendOutcome; clipboardUnsupported: boolean }
  readonly peers: readonly DemoPeer[]
  toggleOnline(deviceId: string): void
  /** Returns a message key when the request was ignored (blocked by visibility), otherwise null. */
  simulateIncoming(
    trust: 'mine' | 'known' | 'stranger',
    what: 'files' | 'images' | 'text' | 'folder',
  ): 'blocked_off' | 'blocked_mine' | null
  /** Jump to the last 10 seconds of the "everyone" window. */
  fastForwardVisibility(): void
  /** Jump to the last 3 seconds of the pairing code. */
  fastForwardPairing(): void
  /** The other device types the code in correctly. */
  simulatePeerJoin(): void
  /** Pretend the other device just copied something (updates the clipboard "last sync"). */
  simulateClipboardSync(): void
  /** The code a joining user must type for pairingJoin to succeed. */
  readonly validJoinCode: string
}
