import { reactive } from 'vue'
import type { AndroidBridge, Backend, DemoControls, DemoPeer, SendOutcome } from './backend'
import {
  EVERYONE_DURATION_MS,
  type AndroidAction,
  type AndroidStatus,
  type BackendEventName,
  type BackendEvents,
  type ClipboardStatus,
  type Device,
  type FeedbackDraft,
  type ImeConfig,
  type PairingState,
  type PendingShare,
  type Platform,
  type Protocol,
  type ProtocolStatus,
  type Settings,
  type SystemTheme,
  type Transfer,
  type TransferItem,
  type Unsubscribe,
  type UpdateStatus,
  type VisibilityMode,
  type VisibilityState,
  type XiaomiAccount,
  type XiaomiLogin,
} from './types'

/**
 * Pure-frontend Backend with simulated devices, requests, progress and pairing.
 * Nothing here is imported by components; they only see the Backend interface
 * (plus `backend.demo`, which exists only on this implementation).
 */

const MB = 1024 * 1024
const PAIRING_TTL_MS = 120_000
/** Code that pairingJoin accepts. 111111 simulates a timeout, anything else a wrong code. */
const VALID_JOIN_CODE = '246810'
const SETTINGS_KEY = 'freedrop.mock.settings'

type Handler = (payload: never) => void

const plain = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T
const rand = (min: number, max: number) => min + Math.random() * (max - min)
const pick = <T>(arr: readonly T[]): T => arr[Math.floor(Math.random() * arr.length)]!
let counter = 0
const uid = (prefix: string) => `${prefix}-${Date.now().toString(36)}-${(counter++).toString(36)}`

function hash(s: string): number {
  let h = 2166136261
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i)
    h = Math.imul(h, 16777619)
  }
  return h >>> 0
}

const IMAGE_EXT = /\.(png|jpe?g|gif|webp|bmp|heic|avif|svg)$/i

function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean)
  return parts[parts.length - 1] ?? path
}

function itemFromPath(path: string): TransferItem {
  const isFolder = /[\\/]$/.test(path)
  const name = basename(path)
  if (isFolder) return { name, kind: 'folder', size: Math.round(20 * MB + (hash(name) % 180) * MB) }
  const size = Math.round(0.8 * MB + ((hash(name) % 1000) / 1000) * 58 * MB)
  return { name, kind: IMAGE_EXT.test(name) ? 'image' : 'file', size }
}

function thumbnailFor(seed: string): string {
  const h = hash(seed) % 360
  const svg =
    `<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 160 120'>` +
    `<defs><linearGradient id='g' x1='0' y1='0' x2='1' y2='1'>` +
    `<stop offset='0' stop-color='hsl(${h} 70% 62%)'/><stop offset='1' stop-color='hsl(${(h + 60) % 360} 70% 42%)'/>` +
    `</linearGradient></defs><rect width='160' height='120' fill='url(#g)'/>` +
    `<circle cx='118' cy='38' r='14' fill='rgba(255,255,255,.55)'/>` +
    `<path d='M0 120 L52 62 L92 102 L116 80 L160 120Z' fill='rgba(0,0,0,.28)'/></svg>`
  return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`
}

function loadSettings(): Settings {
  const defaults: Settings = {
    deviceName: 'Studio-PC',
    downloadDir: 'C:\\Users\\you\\Downloads\\FreeDrop',
    clipboardSync: true,
    allowLegacyPeers: false,
    language: 'auto',
    autostart: false,
    ble: 'off',
    bleExpiry: 30,
    bleSupported: true,
    updateCheck: null,
    updateAuto: false,
    updateBeta: false,
  }
  try {
    const raw = localStorage.getItem(SETTINGS_KEY)
    if (raw) return { ...defaults, ...(JSON.parse(raw) as Partial<Settings>) }
  } catch {
    /* storage unavailable: fall back to defaults */
  }
  return defaults
}

function makePeer(id: string, name: string, kind: Device['kind'], trust: Device['trust'], online: boolean): DemoPeer {
  return { device: { id, name, kind, trust, online }, online }
}

export class MockBackend implements Backend {
  readonly kind = 'mock' as const

  /** `?platform=android` / `?platform=windows` preview that variant of the UI in a browser. */
  private fakePlatform = new URLSearchParams(window.location.search).get('platform')
  private fakeAndroid = this.fakePlatform === 'android'
  private androidState: AndroidStatus = {
    sdk: 35,
    notifications: 'denied',
    nearbyWifi: 'denied',
    batteryExempt: false,
    backgroundRunning: true,
    shizuku: 'not_installed',
    shizukuActive: false,
    shizukuError: null,
    coreError: null,
    ime: 'enabled',
  }
  private pendingShare: PendingShare | null = this.fakeAndroid
    ? {
        text: null,
        files: [
          { uri: 'content://media/external/images/media/1', name: 'IMG_2041.jpg', size: 3_400_000, mime: 'image/jpeg' },
          { uri: 'content://media/external/images/media/2', name: 'IMG_2042.jpg', size: 2_900_000, mime: 'image/jpeg' },
        ],
      }
    : null

  async getPlatform(): Promise<Platform> {
    if (this.fakePlatform === 'android' || this.fakePlatform === 'ios' || this.fakePlatform === 'windows') return this.fakePlatform
    return 'web'
  }

  /** No Mica in a browser; the default Windows blue accent palette. */
  async getSystemTheme(): Promise<SystemTheme> {
    return {
      mica: false,
      accent: { light3: '#99ebff', light2: '#4cc2ff', light1: '#0091f8', base: '#0078d4', dark1: '#0067c0', dark2: '#003e92', dark3: '#001a68' },
    }
  }

  readonly android: AndroidBridge = {
    status: async () => ({ ...this.androidState }),
    action: async (action: AndroidAction) => {
      const s = this.androidState
      if (action === 'notifications') s.notifications = 'granted'
      else if (action === 'nearby_wifi') s.nearbyWifi = s.nearbyWifi === 'denied' ? 'blocked' : 'granted'
      else if (action === 'battery') s.batteryExempt = true
      else if (action === 'shizuku') {
        const order: AndroidStatus['shizuku'][] = ['not_installed', 'not_running', 'not_authorized', 'authorized']
        s.shizuku = order[Math.min(order.indexOf(s.shizuku) + 1, order.length - 1)]!
        s.shizukuActive = s.shizuku === 'authorized'
      }
      this.emit('android_status', undefined)
    },
    takeShare: async () => {
      const share = this.pendingShare
      this.pendingShare = null
      return share
    },
    insets: async () => null,
    takeOpen: async () => null,
    imeConfig: async () => ({ ...this.imeConfig }),
    setImeConfig: async (patch: Partial<ImeConfig>) => {
      Object.assign(this.imeConfig, patch)
      return { ...this.imeConfig }
    },
    clearImeLearned: async () => {},
  }

  private imeConfig: ImeConfig = {
    tier: 'standard',
    learning: true,
    relay_clipboard: true,
    touch_areas: 'standard',
    personal_touch: true,
    show_touch_areas: false,
    double_space: true,
    auto_cap: true,
    split: 'auto',
    edge_margin: 'auto',
    sound: false,
    haptics: true,
    fuzzy: [],
    shortcuts: [],
  }

  private listeners = new Map<string, Set<Handler>>()
  private self: Device
  private settings: Settings
  private peers: DemoPeer[]
  private transfers: Transfer[] = []
  private visibility: VisibilityState = { mode: 'mine', expiresAt: null }
  /** Other vendors' protocols, all off like in the real app. */
  private protocols: ProtocolStatus[] = (['airdrop', 'localsend', 'quickshare', 'oppo', 'xiaomi'] as Protocol[]).map((protocol) => ({
    protocol,
    state: 'off',
    discoverable: false,
  }))
  private visibilityTimer: ReturnType<typeof setTimeout> | null = null
  private pairing: PairingState = { phase: 'idle' }
  private pairingTimers: ReturnType<typeof setTimeout>[] = []
  private progressTimers = new Map<string, ReturnType<typeof setInterval>>()
  private responseTimers = new Map<string, ReturnType<typeof setTimeout>>()
  /** Bytes a resent transfer starts from. */
  private resumeAt = new Map<string, number>()
  private pairedCounter = 0
  private clipboardLastSync: number | null = null
  private updateState: UpdateStatus = {
    configured: true,
    current: '1.1.0',
    channel: 'stable',
    install: 'nsis',
    canInstall: true,
    installsOnExit: true,
    ask: true,
    checking: false,
    lastCheck: 0,
    error: null,
    available: null,
    skipped: null,
    phase: 'idle',
    progress: null,
  }
  readonly demo: DemoControls

  constructor() {
    this.settings = loadSettings()
    this.self = { id: 'self', name: this.settings.deviceName, kind: 'windows', trust: 'mine', online: true }

    this.peers = reactive([
      makePeer('d-pixel', 'Pixel 9', 'android', 'mine', true),
      makePeer('d-worklaptop', 'Work-Laptop', 'linux', 'mine', true),
      makePeer('d-tablet', 'Home-Tablet', 'android', 'mine', false),
      makePeer('d-mia', 'Mia’s Galaxy', 'android', 'known', false),
      makePeer('d-devbox', 'Dev-Box', 'linux', 'known', false),
      makePeer('d-guest', 'Guest-Laptop', 'windows', 'stranger', false), // always declines
      makePeer('d-jordan', 'Jordan’s Redmi', 'android', 'stranger', false),
      makePeer('d-lounge', 'Lounge-PC', 'windows', 'stranger', false),
    ]) as DemoPeer[]

    const auto = new URLSearchParams(globalThis.location?.search ?? '').get('auto') !== '0'
    const state = reactive({ auto, nextOutcome: 'accept' as SendOutcome, clipboardUnsupported: false })
    const self = this
    this.demo = {
      state,
      peers: this.peers,
      validJoinCode: VALID_JOIN_CODE,
      toggleOnline: (id) => {
        const p = self.peerById(id)
        if (p) self.setOnline(p, !p.online)
      },
      simulateIncoming: (trust, what) => {
        const candidates = self.peers.filter((p) => p.device.trust === trust)
        const online = candidates.filter((p) => p.online)
        const peer = online.length ? pick(online) : pick(candidates)
        if (!peer.online) self.setOnline(peer, true)
        return self.incomingFrom(peer, what)
      },
      fastForwardVisibility: () => {
        if (self.visibility.mode !== 'everyone') return
        self.armVisibility(Date.now() + 10_000)
      },
      fastForwardPairing: () => {
        if (self.pairing.phase !== 'showing_code') return
        self.armPairingExpiry(Date.now() + 3_000)
      },
      simulateClipboardSync: () => {
        self.clipboardLastSync = Date.now()
      },
      simulatePeerJoin: () => {
        if (self.pairing.phase === 'showing_code') self.finishPairing(self.nextPairedPeer())
      },
    }

    // Initial devices fade in one after another so the appear animation is visible on launch.
    this.after(1_200, () => this.setOnline(this.peerById('d-mia')!, true))
    this.after(3_200, () => this.setOnline(this.peerById('d-guest')!, true))

    // Seed a bit of history.
    const ago = (m: number) => Date.now() - m * 60_000
    const seed = (p: Partial<Transfer> & Pick<Transfer, 'direction' | 'peerId' | 'peerName' | 'items' | 'state'>): Transfer => {
      const total = p.items.reduce((n, i) => n + i.size, 0)
      return { id: uid('t'), bytesTotal: total, bytesDone: p.state === 'done' ? total : 0, ...p }
    }
    this.transfers = [
      seed({ direction: 'receive', peerId: 'd-pixel', peerName: 'Pixel 9', items: [{ name: 'IMG_2031.jpg', kind: 'image', size: 3.4 * MB }, { name: 'IMG_2032.jpg', kind: 'image', size: 2.9 * MB }], state: 'done', createdAt: ago(18), savedDir: this.settings.downloadDir, direct: true }),
      seed({ direction: 'send', peerId: 'd-mia', peerName: 'Mia’s Galaxy', items: [{ name: 'Photos-2026', kind: 'folder', size: 88 * MB, fileCount: 214 }], state: 'failed', bytesDone: 42 * MB, resumable: true, createdAt: ago(40), error: 'connection lost' }),
      seed({ direction: 'send', peerId: 'd-mia', peerName: 'Mia’s Galaxy', items: [{ name: 'Trip-plan.pdf', kind: 'file', size: 1.2 * MB }], state: 'done', createdAt: ago(95) }),
      seed({ direction: 'send', peerId: 'd-guest', peerName: 'Guest-Laptop', items: [{ name: 'setup.zip', kind: 'file', size: 41 * MB }], state: 'declined', createdAt: ago(60 * 5) }),
      seed({ direction: 'receive', peerId: 'd-worklaptop', peerName: 'Work-Laptop', items: [{ name: 'build-logs', kind: 'folder', size: 88 * MB }], state: 'failed', createdAt: ago(60 * 27), error: 'connection lost' }),
    ]

    this.scheduleAutoDevices()
    this.scheduleAutoIncoming()
  }

  // ------------------------------------------------------------------ helpers

  private after(ms: number, fn: () => void) {
    return setTimeout(fn, ms)
  }

  private peerById(id: string): DemoPeer | undefined {
    return this.peers.find((p) => p.device.id === id)
  }

  private emit<E extends BackendEventName>(event: E, payload: BackendEvents[E]) {
    const set = this.listeners.get(event)
    if (!set) return
    const copy = payload === undefined ? payload : plain(payload)
    for (const h of [...set]) (h as (p: BackendEvents[E]) => void)(copy)
  }

  on<E extends BackendEventName>(event: E, handler: (payload: BackendEvents[E]) => void): Unsubscribe {
    let set = this.listeners.get(event)
    if (!set) this.listeners.set(event, (set = new Set()))
    set.add(handler as Handler)
    return () => set!.delete(handler as Handler)
  }

  private setOnline(peer: DemoPeer, online: boolean) {
    if (peer.online === online) return
    peer.online = online
    peer.device.online = online
    if (!online) {
      for (const t of this.transfers) {
        if (t.peerId !== peer.device.id) continue
        if (t.state === 'waiting' || t.state === 'transferring') this.finish(t, t.direction === 'receive' && t.state === 'waiting' ? 'cancelled' : 'failed', 'peer went offline')
      }
    }
    this.emit('devices_changed', undefined)
  }

  private update(t: Transfer, patch: Partial<Transfer>) {
    Object.assign(t, patch)
    this.emit('transfer_updated', t)
  }

  private stopTimers(id: string) {
    const p = this.progressTimers.get(id)
    if (p) clearInterval(p)
    this.progressTimers.delete(id)
    const r = this.responseTimers.get(id)
    if (r) clearTimeout(r)
    this.responseTimers.delete(id)
  }

  private finish(t: Transfer, state: Transfer['state'], error?: string, patch: Partial<Transfer> = {}) {
    this.stopTimers(t.id)
    this.update(t, { state, error, ...(state === 'done' ? { bytesDone: t.bytesTotal } : {}), ...patch })
  }

  private runProgress(t: Transfer, failAt?: number) {
    const isText = t.items.every((i) => i.kind === 'text')
    const duration = isText ? 500 : Math.min(8_000, Math.max(2_500, (t.bytesTotal / (8 * MB)) * 1000))
    const step = 100
    // A resent transfer continues where the interrupted one stopped, like the real backend.
    const resumed = this.resumeAt.get(t.id) ?? 0
    this.resumeAt.delete(t.id)
    this.update(t, { state: 'transferring', bytesDone: resumed, resumedBytes: resumed || undefined, error: undefined })
    const timer = setInterval(() => {
      const next = Math.min(t.bytesTotal, t.bytesDone + (t.bytesTotal * step) / duration * rand(0.7, 1.3))
      if (failAt !== undefined && next >= t.bytesTotal * failAt) {
        this.finish(t, 'failed', 'connection lost', { resumable: t.direction === 'send' && !isText })
        return
      }
      if (next >= t.bytesTotal) {
        if (t.direction === 'receive') t.savedDir = this.settings.downloadDir
        this.finish(t, 'done')
        return
      }
      this.update(t, { bytesDone: Math.round(next) })
    }, step)
    this.progressTimers.set(t.id, timer)
  }

  // ------------------------------------------------------------------ devices

  async getSelf() {
    return plain(this.self)
  }

  async listDevices() {
    return plain(this.peers.filter((p) => p.online).map((p) => p.device))
  }

  async listMyDevices() {
    return plain(this.peers.filter((p) => p.device.trust === 'mine').map((p) => p.device))
  }

  async removeDevice(deviceId: string) {
    const p = this.peerById(deviceId)
    if (!p) return
    if (p.online) p.device.trust = 'known'
    else this.peers.splice(this.peers.indexOf(p), 1)
    this.emit('devices_changed', undefined)
  }

  // ---------------------------------------------------------------- transfers

  async listTransfers() {
    return plain(this.transfers)
  }

  async sendFiles(deviceId: string, paths: string[]) {
    const items = paths.map(itemFromPath)
    return this.startSend(deviceId, items, items.find((i) => i.kind === 'image') ? thumbnailFor(items[0]!.name) : undefined)
  }

  async sendText(deviceId: string, text: string) {
    const clean = text.trim()
    const item: TransferItem = { name: clean.slice(0, 60), kind: 'text', size: new TextEncoder().encode(clean).length, text: clean }
    return this.startSend(deviceId, [item])
  }

  private startSend(deviceId: string, items: TransferItem[], thumbnail?: string): string {
    const peer = this.peerById(deviceId)
    const t: Transfer = {
      id: uid('t'),
      direction: 'send',
      peerId: deviceId,
      peerName: peer?.device.name ?? 'Unknown',
      items,
      state: 'waiting',
      bytesDone: 0,
      bytesTotal: items.reduce((n, i) => n + i.size, 0),
      createdAt: Date.now(),
      thumbnail,
      // The demo phone pretends to have no shared network: its transfers run over Wi-Fi Direct.
      direct: deviceId === 'd-pixel' || undefined,
    }
    this.transfers.unshift(t)
    this.emit('transfer_updated', t)

    if (!peer || !peer.online) {
      this.responseTimers.set(t.id, this.after(700, () => this.finish(t, 'failed', 'device not reachable')))
      return t.id
    }

    const mine = peer.device.trust === 'mine'
    let outcome: SendOutcome = this.demo.state.nextOutcome
    if (outcome === 'decline' && mine) outcome = 'accept' // my own devices never decline; keep the demo armed
    else if (outcome !== 'accept') this.demo.state.nextOutcome = 'accept'
    if (outcome === 'accept' && peer.device.id === 'd-guest') outcome = 'decline'

    const delay = mine ? 500 : rand(1_300, 2_400)
    this.responseTimers.set(
      t.id,
      this.after(delay, () => {
        this.responseTimers.delete(t.id)
        if (outcome === 'decline') this.finish(t, 'declined')
        else this.runProgress(t, outcome === 'fail' ? 0.55 : undefined)
      }),
    )
    return t.id
  }

  async respondIncoming(transferId: string, accept: boolean) {
    const t = this.transfers.find((x) => x.id === transferId)
    if (!t || t.state !== 'waiting') return
    this.stopTimers(t.id)
    if (accept) this.runProgress(t)
    else this.finish(t, 'declined')
  }

  async cancelTransfer(transferId: string) {
    const t = this.transfers.find((x) => x.id === transferId)
    if (!t || (t.state !== 'waiting' && t.state !== 'transferring')) return
    this.finish(t, t.direction === 'receive' && t.state === 'waiting' ? 'declined' : 'cancelled')
  }

  async resendTransfer(transferId: string) {
    const t = this.transfers.find((x) => x.id === transferId)
    if (!t || t.direction !== 'send' || !t.resumable) throw { code: 'invalid_state', message: 'cannot be sent again' }
    const id = this.startSend(t.peerId, plain(t.items), t.thumbnail)
    this.resumeAt.set(id, t.bytesDone)
    return id
  }

  async openNetworkSettings() {}

  async revealTransfer(transferId: string) {
    // The real backend opens the file manager here.
    console.info('[mock] reveal transfer in folder', transferId)
  }

  private incomingFrom(peer: DemoPeer, what: 'files' | 'images' | 'text' | 'folder'): 'blocked_off' | 'blocked_mine' | null {
    const mode = this.visibility.mode
    if (mode === 'off') return 'blocked_off'
    if (mode === 'mine' && peer.device.trust !== 'mine') return 'blocked_mine'

    let items: TransferItem[]
    let thumbnail: string | undefined
    switch (what) {
      case 'images':
        items = [
          { name: 'IMG_2041.jpg', kind: 'image', size: 3.1 * MB },
          { name: 'IMG_2042.jpg', kind: 'image', size: 2.7 * MB },
          { name: 'IMG_2043.jpg', kind: 'image', size: 3.4 * MB },
        ]
        thumbnail = thumbnailFor(peer.device.id + items[0]!.name)
        break
      case 'text': {
        const text = 'https://example.com/freedrop/demo-link — Meeting moved to 15:30, room B.'
        items = [{ name: text.slice(0, 60), kind: 'text', size: text.length, text }]
        break
      }
      case 'folder':
        items = [{ name: 'Project-assets', kind: 'folder', size: 48 * MB }]
        break
      default:
        items = [
          { name: 'Quarterly report.pdf', kind: 'file', size: 2.4 * MB },
          { name: 'notes.txt', kind: 'file', size: 12 * 1024 },
        ]
    }

    const t: Transfer = {
      id: uid('t'),
      direction: 'receive',
      peerId: peer.device.id,
      peerName: peer.device.name,
      items,
      state: 'waiting',
      bytesDone: 0,
      bytesTotal: items.reduce((n, i) => n + i.size, 0),
      createdAt: Date.now(),
      thumbnail,
    }
    this.transfers.unshift(t)

    if (peer.device.trust === 'mine') {
      // My own devices are accepted without asking: the UI only ever sees progress.
      this.runProgress(t)
    } else {
      this.emit('incoming_request', t)
      // The sender gives up after a minute if nobody answers.
      this.responseTimers.set(t.id, this.after(60_000, () => this.finish(t, 'cancelled')))
    }
    return null
  }

  // --------------------------------------------------------------- visibility

  async getVisibility() {
    return plain(this.visibility)
  }

  async setVisibility(mode: VisibilityMode) {
    if (mode === 'everyone') this.armVisibility(Date.now() + EVERYONE_DURATION_MS)
    else {
      if (this.visibilityTimer) clearTimeout(this.visibilityTimer)
      this.visibilityTimer = null
      this.visibility = { mode, expiresAt: null }
      this.emit('visibility_changed', this.visibility)
    }
    return plain(this.visibility)
  }

  private armVisibility(expiresAt: number) {
    if (this.visibilityTimer) clearTimeout(this.visibilityTimer)
    this.visibility = { mode: 'everyone', expiresAt }
    this.visibilityTimer = this.after(Math.max(0, expiresAt - Date.now()), () => {
      this.visibilityTimer = null
      this.visibility = { mode: 'mine', expiresAt: null }
      this.emit('visibility_changed', this.visibility)
    })
    this.emit('visibility_changed', this.visibility)
  }

  // ------------------------------------------------------------------ pairing

  private setPairing(state: PairingState) {
    this.pairing = state
    this.emit('pairing_state', state)
  }

  private clearPairingTimers() {
    this.pairingTimers.forEach(clearTimeout)
    this.pairingTimers = []
  }

  private armPairingExpiry(expiresAt: number) {
    this.clearPairingTimers()
    const code = this.pairing.code
    this.setPairing({ phase: 'showing_code', code, expiresAt })
    this.pairingTimers.push(
      this.after(Math.max(0, expiresAt - Date.now()), () => {
        this.clearPairingTimers()
        this.setPairing({ phase: 'timeout' })
      }),
    )
  }

  private nextPairedPeer(): Device {
    const names: [string, Device['kind']][] = [['Redmi Note 14', 'android'], ['Ubuntu-Desktop', 'linux'], ['Surface-Laptop', 'windows']]
    const [name, kind] = names[this.pairedCounter++ % names.length]!
    const peer = makePeer(uid('d-paired'), name, kind, 'mine', true)
    this.peers.push(peer)
    this.emit('devices_changed', undefined)
    return plain(peer.device)
  }

  private finishPairing(peer: Device) {
    this.clearPairingTimers()
    this.setPairing({ phase: 'success', peer })
  }

  async pairingStart() {
    this.clearPairingTimers()
    const code = String(Math.floor(rand(0, 1_000_000))).padStart(6, '0')
    this.pairing = { phase: 'showing_code', code }
    this.armPairingExpiry(Date.now() + PAIRING_TTL_MS)
    if (this.demo.state.auto) {
      // With auto simulation on, "the other device" enters the code after a few seconds.
      this.pairingTimers.push(
        this.after(12_000, () => {
          if (this.pairing.phase === 'showing_code') this.finishPairing(this.nextPairedPeer())
        }),
      )
    }
    return code
  }

  async pairingJoin(code: string) {
    this.clearPairingTimers()
    this.setPairing({ phase: 'joining' })
    this.pairingTimers.push(
      this.after(1_200, () => {
        if (code === VALID_JOIN_CODE) this.finishPairing(this.nextPairedPeer())
        else if (code === '111111') this.setPairing({ phase: 'timeout' })
        else this.setPairing({ phase: 'wrong_code' })
      }),
    )
  }

  async pairingCancel() {
    this.clearPairingTimers()
    this.setPairing({ phase: 'idle' })
  }

  // ----------------------------------------------------------------- settings

  async getSettings() {
    return { ...this.settings }
  }

  async setSettings(patch: Partial<Settings>) {
    this.settings = { ...this.settings, ...patch }
    this.self.name = this.settings.deviceName
    try {
      localStorage.setItem(SETTINGS_KEY, JSON.stringify(this.settings))
    } catch {
      /* ignore */
    }
    return { ...this.settings }
  }

  async getClipboardStatus(): Promise<ClipboardStatus> {
    const unsupported = this.demo.state.clipboardUnsupported
    return {
      state: unsupported ? 'unsupported' : 'running',
      supported: !unsupported,
      enabled: this.settings.clipboardSync,
      backend: unsupported ? undefined : 'mock',
      reason: unsupported ? 'This Wayland compositor offers no data-control protocol (demo).' : undefined,
      lastSyncAt: this.clipboardLastSync ?? undefined,
      maxBytes: 16 * 1024 * 1024,
    }
  }

  async getProtocols() {
    return this.protocols.map((p) => ({ ...p }))
  }

  async setProtocol(protocol: Protocol, enabled: boolean) {
    this.protocols = this.protocols.map((p) => {
      if (p.protocol !== protocol) return p
      if (!enabled) return { protocol, state: 'off', discoverable: false }
      if (protocol === 'xiaomi') {
        const reason = this.xiaomi
          ? `signed in (account ${this.xiaomi.account}); transfers with Xiaomi phones are not built yet`
          : 'sign in with a Xiaomi account first'
        return { protocol, state: 'unavailable', reason, discoverable: false }
      }
      if (protocol === 'oppo') {
        return { protocol, state: 'unavailable', reason: 'needs Bluetooth LE and Wi-Fi Direct support that this build does not have yet', discoverable: false }
      }
      if (protocol === 'airdrop') {
        return { protocol, state: 'unavailable', reason: 'no awdl0 interface: AirDrop needs the FreeDrop AirDrop component and a supported Wi-Fi card', discoverable: false }
      }
      return protocol === 'quickshare'
        ? { protocol, state: 'degraded', reason: 'phones are found only while their Quick Share is open', discoverable: this.visibility.mode === 'everyone' }
        : { protocol, state: 'ready', discoverable: this.visibility.mode === 'everyone' }
    })
    this.emit('protocols_changed', await this.getProtocols())
    return this.getProtocols()
  }

  async setBrowsing() {
    /* the demo peers are always there */
  }

  private xiaomi: XiaomiAccount | null = null
  private xiaomiCancel: (() => void) | null = null

  async getXiaomiAccount() {
    return this.xiaomi ? { ...this.xiaomi } : null
  }

  async startXiaomiLogin(region: string): Promise<XiaomiLogin> {
    const svg =
      "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><path d='M0 0h3v3H0zM5 0h3v3H5zM0 5h3v3H0zM4 4h1v1H4zM6 5h2v1H6zM5 7h1v1H5z'/></svg>"
    this.xiaomiRegion = region
    return { image: `data:image/svg+xml,${encodeURIComponent(svg)}`, expiresIn: 300 }
  }

  private xiaomiRegion = 'cn'

  waitXiaomiLogin(): Promise<XiaomiAccount> {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.xiaomiCancel = null
        this.xiaomi = { account: '12******89', region: this.xiaomiRegion, expires: Math.floor(Date.now() / 1000) + 365 * 86400 }
        void this.refreshXiaomi()
        resolve({ ...this.xiaomi })
      }, 4000)
      this.xiaomiCancel = () => {
        clearTimeout(timer)
        reject(new Error('cancelled'))
      }
    })
  }

  async cancelXiaomiLogin() {
    this.xiaomiCancel?.()
    this.xiaomiCancel = null
  }

  async signOutXiaomi() {
    this.xiaomi = null
    await this.refreshXiaomi()
  }

  private async refreshXiaomi() {
    const on = this.protocols.find((p) => p.protocol === 'xiaomi')?.state !== 'off'
    if (on) await this.setProtocol('xiaomi', true)
  }

  async setUiLocale() {
    /* nothing native to update in the mock */
  }

  // ------------------------------------------------------------------ updates (simulated)

  private setUpdate(patch: Partial<UpdateStatus>) {
    this.updateState = {
      ...this.updateState,
      ...patch,
      channel: this.settings.updateBeta ? 'beta' : 'stable',
      ask: this.settings.updateCheck === null,
    }
    this.emit('update_status', { ...this.updateState })
    return { ...this.updateState }
  }

  async updateStatus() {
    return this.setUpdate({})
  }

  async updateCheck(manual: boolean) {
    if (!manual && this.settings.updateCheck !== true) return this.setUpdate({})
    this.setUpdate({ checking: true, error: null })
    await new Promise((r) => setTimeout(r, 900))
    const version = this.settings.updateBeta ? '1.2.0-pre.1' : '1.2.0'
    return this.setUpdate({
      checking: false,
      lastCheck: Date.now(),
      available: {
        version,
        notes: 'Demo: an update found by the mock backend.',
        date: new Date().toISOString(),
        page: `https://github.com/Ry3nZhao/FreeDrop/releases/tag/v${version}`,
        prerelease: this.settings.updateBeta,
        size: 9_400_000,
      },
    })
  }

  async updateDownload() {
    this.setUpdate({ phase: 'downloading', progress: 0 })
    for (let i = 1; i <= 10; i++) {
      await new Promise((r) => setTimeout(r, 200))
      this.setUpdate({ progress: i / 10 })
    }
    return this.setUpdate({ phase: 'ready', progress: null })
  }

  async updateInstall() {
    this.setUpdate({ phase: 'installing' })
    setTimeout(() => this.setUpdate({ phase: 'ready' }), 1500)
    return 'started'
  }

  async updateSkip(version: string | null) {
    return this.setUpdate({ skipped: version })
  }

  async feedbackDraft(): Promise<FeedbackDraft> {
    const version = `${this.updateState.current} (${this.updateState.channel} channel, ${this.updateState.install})`
    const system = 'Demo browser'
    const logs = 'visibility: Mine\ndevices: 2 online, 3 paired\nupdate check: never'
    const q = (v: string) => encodeURIComponent(v)
    return {
      url: `https://github.com/Ry3nZhao/FreeDrop/issues/new?template=bug_report.yml&version=${q(version)}&devices=${q(system)}&logs=${q(logs)}`,
      version,
      system,
      logs,
    }
  }

  async openLink(url: string) {
    window.open(url, '_blank', 'noopener')
  }

  // ------------------------------------------------------------------ pickers

  pickFiles(): Promise<string[]> {
    return this.pickViaInput(false).then((files) => files.map((f) => `C:\\Users\\you\\Documents\\${f.name}`))
  }

  async pickFolder(): Promise<string | null> {
    const files = await this.pickViaInput(true)
    const first = files[0]
    if (!first) return null
    const rel = (first as File & { webkitRelativePath?: string }).webkitRelativePath ?? ''
    const root = rel.split('/')[0]
    return root ? `C:\\Users\\you\\Documents\\${root}\\` : null
  }

  private pickViaInput(folder: boolean): Promise<File[]> {
    return new Promise((resolve) => {
      const input = document.createElement('input')
      input.type = 'file'
      input.multiple = !folder
      if (folder) input.setAttribute('webkitdirectory', '')
      input.style.display = 'none'
      const done = (files: File[]) => {
        input.remove()
        resolve(files)
      }
      input.addEventListener('change', () => done(Array.from(input.files ?? [])))
      input.addEventListener('cancel', () => done([]))
      document.body.appendChild(input)
      input.click()
    })
  }

  // ------------------------------------------------------- auto-simulation loops

  private scheduleAutoDevices() {
    this.after(rand(14_000, 28_000), () => {
      if (this.demo.state.auto) {
        const online = this.peers.filter((p) => p.online)
        const busy = new Set(this.transfers.filter((t) => t.state === 'waiting' || t.state === 'transferring').map((t) => t.peerId))
        const candidates = this.peers.filter((p) => !busy.has(p.device.id) && (!p.online || online.length > 2))
        if (candidates.length) {
          const p = pick(candidates)
          this.setOnline(p, !p.online)
        }
      }
      this.scheduleAutoDevices()
    })
  }

  private scheduleAutoIncoming() {
    this.after(rand(55_000, 90_000), () => {
      if (this.demo.state.auto && this.visibility.mode !== 'off') {
        const allowed = this.peers.filter((p) => p.online && (this.visibility.mode === 'everyone' || p.device.trust === 'mine'))
        if (allowed.length) this.incomingFrom(pick(allowed), pick(['files', 'images', 'text', 'folder'] as const))
      }
      this.scheduleAutoIncoming()
    })
  }
}
