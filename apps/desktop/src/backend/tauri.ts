import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import type { Backend } from './backend'
import type {
  BackendEventName,
  BackendEvents,
  ClipboardStatus,
  Device,
  Settings,
  Transfer,
  Unsubscribe,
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
  revealTransfer = (transferId: string) => invoke<void>('reveal_transfer', { transferId })

  getVisibility = () => invoke<VisibilityState>('get_visibility')
  setVisibility = (mode: VisibilityMode) => invoke<VisibilityState>('set_visibility', { mode })

  pairingStart = () => invoke<string>('pairing_start')
  pairingJoin = (code: string) => invoke<void>('pairing_join', { code })
  pairingCancel = () => invoke<void>('pairing_cancel')

  getSettings = () => invoke<Settings>('get_settings')
  setSettings = (patch: Partial<Settings>) => invoke<Settings>('set_settings', { patch })

  getClipboardStatus = () => invoke<ClipboardStatus>('get_clipboard_status')

  setUiLocale = (locale: string) => invoke<void>('set_ui_locale', { locale })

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
