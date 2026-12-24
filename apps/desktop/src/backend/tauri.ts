import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import type { AndroidBridge, Backend } from './backend'
import type {
  AndroidAction,
  AndroidStatus,
  BackendEventName,
  BackendEvents,
  ClipboardStatus,
  Device,
  FeedbackDraft,
  ImeConfig,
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
 * Calls the Rust commands registered in src-tauri/src/commands.rs (same names, snake_case)
 * and subscribes to the Tauri events of the same name as the contract's events.
 * Only the platform pickers are handled in JS (dialog plugin); everything else goes to Rust.
 */
export class TauriBackend implements Backend {
  readonly kind = 'tauri' as const

  getPlatform = () => invoke<Platform>('get_platform')
  getSystemTheme = () => invoke<SystemTheme>('get_system_theme')

  /** Requests answered by the Kotlin side (see `android_call` in commands.rs). */
  readonly android: AndroidBridge = {
    status: async () => JSON.parse(await invoke<string>('android_call', { kind: 'ui.status' })) as AndroidStatus,
    action: async (action: AndroidAction) => {
      await invoke<string>('android_call', { kind: 'ui.action', payload: action })
    },
    takeShare: async () => {
      const raw = await invoke<string>('android_call', { kind: 'ui.take_share' })
      return raw ? (JSON.parse(raw) as PendingShare) : null
    },
    insets: async () => {
      const value = JSON.parse(await invoke<string>('android_call', { kind: 'ui.insets' })) as Partial<SafeInsets>
      return typeof value.top === 'number' ? (value as SafeInsets) : null
    },
    takeOpen: async () => (await invoke<string>('android_call', { kind: 'ui.take_open' })) || null,
    imeConfig: () => invoke<ImeConfig>('ime_get_config'),
    setImeConfig: (patch: Partial<ImeConfig>) => invoke<ImeConfig>('ime_set_config', { patch }),
    clearImeLearned: () => invoke<void>('ime_clear_learned'),
  }

  getSelf = () => invoke<Device>('get_self')
  listDevices = () => invoke<Device[]>('list_devices')
  listMyDevices = () => invoke<Device[]>('list_my_devices')
  removeDevice = (deviceId: string) => invoke<void>('remove_device', { deviceId })

  listTransfers = () => invoke<Transfer[]>('list_transfers')
  sendFiles = (deviceId: string, paths: string[]) =>
    invoke<string>('send_files', { deviceId, paths })
  sendText = (deviceId: string, text: string) => invoke<string>('send_text', { deviceId, text })
  respondIncoming = (transferId: string, accept: boolean) =>
    invoke<void>('respond_incoming', { transferId, accept })
  cancelTransfer = (transferId: string) => invoke<void>('cancel_transfer', { transferId })
  resendTransfer = (transferId: string) => invoke<string>('resend_transfer', { transferId })
  revealTransfer = (transferId: string) => invoke<void>('reveal_transfer', { transferId })
  openNetworkSettings = () => invoke<void>('open_network_settings')

  getVisibility = () => invoke<VisibilityState>('get_visibility')
  setVisibility = (mode: VisibilityMode) => invoke<VisibilityState>('set_visibility', { mode })

  pairingStart = () => invoke<string>('pairing_start')
  pairingJoin = (code: string) => invoke<void>('pairing_join', { code })
  pairingCancel = () => invoke<void>('pairing_cancel')

  getSettings = () => invoke<Settings>('get_settings')
  setSettings = (patch: Partial<Settings>) => invoke<Settings>('set_settings', { patch })

  getClipboardStatus = () => invoke<ClipboardStatus>('get_clipboard_status')

  getProtocols = () => invoke<ProtocolStatus[]>('get_protocols')
  setProtocol = (protocol: Protocol, enabled: boolean) =>
    invoke<ProtocolStatus[]>('set_protocol', { protocol, enabled })
  setBrowsing = (on: boolean) => invoke<void>('set_browsing', { on })
  getXiaomiAccount = () => invoke<XiaomiAccount | { error: string } | null>('xiaomi_account')
  startXiaomiLogin = (region: string) => invoke<XiaomiLogin>('xiaomi_login_start', { region })
  waitXiaomiLogin = () => invoke<XiaomiAccount>('xiaomi_login_wait')
  cancelXiaomiLogin = () => invoke<void>('xiaomi_login_cancel')
  signOutXiaomi = () => invoke<void>('xiaomi_logout')

  setUiLocale = (locale: string) => invoke<void>('set_ui_locale', { locale })

  updateStatus = () => invoke<UpdateStatus>('update_status')
  updateCheck = (manual: boolean) => invoke<UpdateStatus>('update_check', { manual })
  updateDownload = () => invoke<UpdateStatus>('update_download')
  updateInstall = () => invoke<string>('update_install')
  updateSkip = (version: string | null) => invoke<UpdateStatus>('update_skip', { version })
  feedbackDraft = () => invoke<FeedbackDraft>('feedback_draft')
  openLink = (url: string) => invoke<void>('open_link', { url })

  async pickFiles(): Promise<string[]> {
    const res = await open({ multiple: true, directory: false })
    if (!res) return []
    return Array.isArray(res) ? res : [res]
  }

  async pickFolder(): Promise<string | null> {
    const res = await open({ multiple: false, directory: true })
    return typeof res === 'string' ? res : null
  }

  on<E extends BackendEventName>(
    event: E,
    handler: (payload: BackendEvents[E]) => void,
  ): Unsubscribe {
    let cancelled = false
    let unlisten: UnlistenFn | null = null
    listen<BackendEvents[E]>(event, (e) => handler(e.payload)).then((fn) => {
      if (cancelled) fn()
      else unlisten = fn
    })
    return () => {
      cancelled = true
      unlisten?.()
    }
  }
}
