import { computed, reactive, ref } from 'vue'
import type {
  AndroidAction,
  AndroidStatus,
  Backend,
  Device,
  PairingState,
  PendingShare,
  Platform,
  Protocol,
  ProtocolStatus,
  SafeInsets,
  Settings,
  Transfer,
  UpdateStatus,
  VisibilityMode,
  VisibilityState,
} from '../backend'
import { applyLanguage, i18n, resolveLocale } from '../i18n'
import { enableBackHandling } from '../platform/back'
import { installFileDrop } from '../platform/dnd'

/**
 * The core's English reason for a failed transfer, translated where the UI knows it. The core
 * marks a refused older device with "older FreeDrop" (crates/freedrop-core/src/node/session.rs).
 */
export function coreReason(text: string): string {
  if (text.includes('older FreeDrop')) return i18n.global.t('errors.legacy_peer')
  return text
}

/** Turns whatever a Backend call rejected with ({ code, message } from the Rust side, or an Error) into text for the user. */
export function describeError(e: unknown): string {
  const { t, te } = i18n.global
  if (e && typeof e === 'object' && 'code' in e) {
    const { code, message } = e as { code: string; message?: string }
    if (message?.includes('older FreeDrop')) return coreReason(message)
    const detail = message ?? code
    return te(`errors.${code}`) ? t(`errors.${code}`, { detail }) : t('errors.generic', { detail })
  }
  return t('errors.generic', { detail: e instanceof Error ? e.message : String(e) })
}

/** How long a finished/declined/failed transfer keeps decorating the device avatar. */
const AVATAR_STATUS_MS = 4_000
/** How long a finished receive toast stays. */
const RECEIVE_TOAST_MS = 10_000

export interface InfoToast {
  id: number
  text: string
}

const isActive = (t: Transfer) => t.state === 'waiting' || t.state === 'transferring'

function createApp(backend: Backend) {
  const self = ref<Device | null>(null)
  const devices = ref<Device[]>([])
  const myDevices = ref<Device[]>([])
  const transfers = ref<Transfer[]>([])
  const visibility = ref<VisibilityState>({ mode: 'mine', expiresAt: null })
  const settings = ref<Settings | null>(null)
  /** Other vendors' protocols this build can speak (settings page); empty where there are none. */
  const protocols = ref<ProtocolStatus[]>([])
  const pairing = ref<PairingState>({ phase: 'idle' })
  const ready = ref(false)
  const now = ref(Date.now())
  const platform = ref<Platform>('web')
  const isAndroid = computed(() => platform.value === 'android')
  const isIos = computed(() => platform.value === 'ios')
  /** Phones and tablets: no drag and drop, no folder picking, no tray or login item. */
  const isMobile = computed(() => isAndroid.value || isIos.value)
  /** Android: shared into the app from another app, waiting for the user to pick a device. */
  const share = ref<PendingShare | null>(null)
  /** Android: permissions, background service, Shizuku. */
  const androidStatus = ref<AndroidStatus | null>(null)
  /** Android: a page the app was opened for ('ime': the keyboard's settings), until shown. */
  const openPage = ref<string | null>(null)
  /** The updater (docs/UPDATER-DESIGN.md). */
  const update = ref<UpdateStatus | null>(null)

  /** Incoming requests that still need a decision, oldest first. */
  const incomingQueue = ref<string[]>([])
  /** Receive transfers shown as toasts (progress / completion). */
  const receiveToasts = ref<string[]>([])
  const infoToasts = ref<InfoToast[]>([])
  const finishedAt = reactive<Record<string, number>>({})
  const drag = reactive<{ active: boolean; overId: string | null }>({ active: false, overId: null })
  let toastSeq = 0

  setInterval(() => (now.value = Date.now()), 250)

  // ---------------------------------------------------------------- derived

  const nearbyMine = computed(() => devices.value.filter((d) => d.trust === 'mine'))
  const nearbyOthers = computed(() => devices.value.filter((d) => d.trust !== 'mine'))

  const currentIncoming = computed(() =>
    incomingQueue.value.map((id) => transfers.value.find((t) => t.id === id)).find((t) => t && t.state === 'waiting'),
  )
  const incomingBacklog = computed(() => Math.max(0, incomingQueue.value.length - 1))

  function deviceById(id: string): Device | undefined {
    return devices.value.find((d) => d.id === id) ?? myDevices.value.find((d) => d.id === id)
  }

  function peerName(t: Transfer): string {
    return deviceById(t.peerId)?.name ?? t.peerName ?? i18n.global.t('history.unknownDevice')
  }

  /** The transfer that should decorate a device avatar right now, if any. */
  function avatarStatus(peerId: string): Transfer | undefined {
    const current = now.value
    return transfers.value.find(
      (t) => t.peerId === peerId && (isActive(t) || (finishedAt[t.id] !== undefined && current - finishedAt[t.id]! < AVATAR_STATUS_MS)),
    )
  }

  // ---------------------------------------------------------------- toasts

  function notify(text: string) {
    const id = ++toastSeq
    infoToasts.value.push({ id, text })
    setTimeout(() => dismissInfo(id), 4_000)
  }
  function dismissInfo(id: number) {
    infoToasts.value = infoToasts.value.filter((t) => t.id !== id)
  }
  function dismissReceiveToast(id: string) {
    receiveToasts.value = receiveToasts.value.filter((x) => x !== id)
  }

  // ---------------------------------------------------------------- transfers

  function upsertTransfer(t: Transfer) {
    const i = transfers.value.findIndex((x) => x.id === t.id)
    const before = i >= 0 ? transfers.value[i]! : undefined
    if (before && isActive(before) && t.state === 'failed' && t.direction === 'send') {
      notify(i18n.global.t('errors.sendFailed', { name: peerName(t), detail: coreReason(t.error ?? '') }))
    }
    if (i >= 0) transfers.value[i] = t
    else transfers.value.unshift(t)

    if (!isActive(t) && finishedAt[t.id] === undefined) finishedAt[t.id] = Date.now()

    if (t.state !== 'waiting') incomingQueue.value = incomingQueue.value.filter((id) => id !== t.id)

    if (t.direction === 'receive') {
      const tracked = receiveToasts.value.includes(t.id)
      if (t.state === 'transferring' && !tracked) receiveToasts.value.push(t.id)
      if (t.state === 'done' || t.state === 'failed') {
        if (!tracked) receiveToasts.value.push(t.id)
        setTimeout(() => dismissReceiveToast(t.id), RECEIVE_TOAST_MS)
      }
      if (t.state === 'declined' || t.state === 'cancelled') dismissReceiveToast(t.id)
    }
  }

  function onIncoming(t: Transfer) {
    upsertTransfer(t)
    if (t.state !== 'waiting') return
    // A request from one of my own devices never asks: accept it, the UI only shows progress.
    if (deviceById(t.peerId)?.trust === 'mine') {
      void backend.respondIncoming(t.id, true)
      return
    }
    if (!incomingQueue.value.includes(t.id)) incomingQueue.value.push(t.id)
  }

  async function guarded<T>(fn: () => Promise<T>): Promise<T | undefined> {
    try {
      return await fn()
    } catch (e) {
      notify(describeError(e))
      return undefined
    }
  }

  const sendFiles = (deviceId: string, paths: string[]) => guarded(() => backend.sendFiles(deviceId, paths))
  const sendText = (deviceId: string, text: string) => guarded(() => backend.sendText(deviceId, text))
  const respondIncoming = (id: string, accept: boolean) => guarded(() => backend.respondIncoming(id, accept))
  const cancelTransfer = (id: string) => guarded(() => backend.cancelTransfer(id))
  const resendTransfer = (id: string) => guarded(() => backend.resendTransfer(id))
  async function revealTransfer(id: string) {
    await guarded(() => backend.revealTransfer(id))
    if (backend.kind === 'mock') notify(i18n.global.t('toast.revealMock'))
  }

  // ---------------------------------------------------------------- visibility & settings

  async function setVisibility(mode: VisibilityMode) {
    const v = await guarded(() => backend.setVisibility(mode))
    if (v) visibility.value = v
  }

  async function updateSettings(patch: Partial<Settings>) {
    const s = await guarded(() => backend.setSettings(patch))
    if (!s) return
    settings.value = s
    if (patch.language) {
      applyLanguage(s.language)
      void backend.setUiLocale(resolveLocale(s.language)).catch(() => {})
    }
    if (patch.deviceName && self.value) self.value = { ...self.value, name: s.deviceName }
  }

  // ---------------------------------------------------------------- pairing / devices

  const pairingStart = () => guarded(() => backend.pairingStart())
  const pairingJoin = (code: string) => guarded(() => backend.pairingJoin(code))
  const pairingCancel = () => guarded(() => backend.pairingCancel())
  const removeDevice = (id: string) => guarded(() => backend.removeDevice(id))

  async function refreshDevices() {
    const [d, m] = await Promise.all([backend.listDevices(), backend.listMyDevices()])
    // The core also lists paired devices that are offline; Nearby only shows the ones reachable now.
    devices.value = d.filter((x) => x.online)
    myDevices.value = m
  }

  // ---------------------------------------------------------------- android

  async function refreshAndroid() {
    try {
      androidStatus.value = await backend.android.status()
    } catch {
      /* informational: keep the last known state */
    }
  }

  async function androidAction(action: AndroidAction) {
    await guarded(() => backend.android.action(action))
    // Prompts answer later (android_status event); settings pages answer when the app resumes.
    void refreshAndroid()
  }

  async function takeShare() {
    try {
      const s = await backend.android.takeShare()
      if (s && (s.text || s.files.length)) share.value = s
    } catch {
      /* nothing shared */
    }
  }

  /** Sends what was shared into the app to `deviceId`. */
  async function sendShare(deviceId: string) {
    const s = share.value
    if (!s) return
    share.value = null
    if (s.files.length) await sendFiles(deviceId, s.files.map((f) => f.uri))
    else if (s.text) await sendText(deviceId, s.text)
  }

  function applyInsets(i: SafeInsets | null) {
    if (!i) return
    const style = document.documentElement.style
    style.setProperty('--inset-top', `${i.top}px`)
    // With the keyboard up the navigation bar is behind it.
    style.setProperty('--inset-bottom', `${i.keyboard > 0 ? 0 : i.bottom}px`)
    style.setProperty('--inset-left', `${i.left}px`)
    style.setProperty('--inset-right', `${i.right}px`)
    style.setProperty('--keyboard', `${i.keyboard}px`)
  }

  async function takeOpen() {
    try {
      const page = await backend.android.takeOpen()
      if (page) openPage.value = page
    } catch {
      /* nothing to open */
    }
  }

  /** iOS: the share extension leaves items for the app; the Swift side says when (same event as Android). */
  async function initIos() {
    backend.on('android_share', () => void takeShare())
    await takeShare()
  }

  async function initAndroid() {
    enableBackHandling()
    backend.on('android_share', () => void takeShare())
    backend.on('android_open', () => void takeOpen())
    backend.on('android_status', () => void refreshAndroid())
    backend.on('android_insets', applyInsets)
    void backend.android.insets().then(applyInsets).catch(() => {})
    await Promise.all([refreshAndroid(), takeShare(), takeOpen()])
  }

  // ---------------------------------------------------------------- updates

  /** A newer version the user has not chosen to skip: badge on the settings tab. */
  const updateBadge = computed(() => {
    const u = update.value
    return !!u?.available && u.skipped !== u.available.version
  })

  async function refreshUpdate() {
    try {
      update.value = await backend.updateStatus()
    } catch {
      /* informational */
    }
  }

  async function checkUpdate() {
    const s = await guarded(() => backend.updateCheck(true))
    if (s) update.value = s
  }

  async function downloadUpdate() {
    const s = await guarded(() => backend.updateDownload())
    if (s) update.value = s
  }

  async function installUpdate() {
    const answer = await guarded(() => backend.updateInstall())
    if (answer === 'needs_permission') notify(i18n.global.t('update.needsPermission'))
  }

  async function skipUpdate(version: string | null) {
    const s = await guarded(() => backend.updateSkip(version))
    if (s) update.value = s
  }

  /** First-start question: check for updates or not. */
  async function answerUpdateAsk(check: boolean) {
    await updateSettings({ updateCheck: check })
    await refreshUpdate()
  }

  async function initUpdates() {
    backend.on('update_status', (s) => (update.value = s))
    await refreshUpdate()
    // Android checks when the app comes to the front (desktop checks on its own schedule).
    if (isAndroid.value) {
      const maybeCheck = () => void backend.updateCheck(false).then((s) => (update.value = s)).catch(() => {})
      maybeCheck()
      document.addEventListener('visibilitychange', () => {
        if (document.visibilityState === 'visible') maybeCheck()
      })
    }
  }

  // ---------------------------------------------------------------- lifecycle

  async function init() {
    backend.on('devices_changed', () => void refreshDevices())
    backend.on('transfer_updated', upsertTransfer)
    backend.on('incoming_request', onIncoming)
    backend.on('pairing_state', (s) => (pairing.value = s))
    backend.on('visibility_changed', (v) => (visibility.value = v))
    backend.on('protocols_changed', (p) => (protocols.value = p))

    platform.value = await backend.getPlatform().catch(() => 'web' as Platform)
    document.documentElement.dataset.platform = platform.value
    if (isAndroid.value) await initAndroid()
    if (isIos.value) await initIos()

    const [s, st, vis, tr] = await Promise.all([
      backend.getSelf(),
      backend.getSettings(),
      backend.getVisibility(),
      backend.listTransfers(),
      refreshDevices(),
    ])
    self.value = s
    settings.value = st
    visibility.value = vis
    void backend.getProtocols().then((p) => (protocols.value = p)).catch(() => {})
    // Transfers already finished when we start must not flash on the avatars.
    for (const t of tr) if (!isActive(t)) finishedAt[t.id] = 0
    transfers.value = tr
    applyLanguage(st.language)
    void backend.setUiLocale(resolveLocale(st.language)).catch(() => {})
    ready.value = true
    void initUpdates()

    // No file drag & drop on a phone or tablet.
    if (!isMobile.value) installFileDrop({
      onHover: (active, overId) => {
        drag.active = active
        drag.overId = active ? overId : null
      },
      onDrop: (deviceId, paths) => void sendFiles(deviceId, paths),
    })
  }

  async function setProtocol(protocol: Protocol, enabled: boolean) {
    try {
      protocols.value = await backend.setProtocol(protocol, enabled)
    } catch (e) {
      notify(describeError(e))
    }
  }

  /** The radar is on screen (and the window visible): look for devices over protocols that only do so meanwhile. */
  let browsing = false
  function setBrowsing(on: boolean) {
    if (on === browsing) return
    browsing = on
    void backend.setBrowsing(on).catch(() => {})
  }

  return {
    backend,
    // state
    self, devices, myDevices, transfers, visibility, settings, protocols, pairing, ready, now,
    platform, isAndroid, isIos, isMobile, share, androidStatus, openPage, update, updateBadge,
    incomingQueue, receiveToasts, infoToasts, drag,
    // derived
    nearbyMine, nearbyOthers, currentIncoming, incomingBacklog,
    deviceById, peerName, avatarStatus,
    // actions
    init, notify, dismissInfo, dismissReceiveToast,
    sendFiles, sendText, respondIncoming, cancelTransfer, resendTransfer, revealTransfer,
    setVisibility, updateSettings, setProtocol, setBrowsing,
    pairingStart, pairingJoin, pairingCancel, removeDevice,
    refreshAndroid, androidAction, sendShare,
    refreshUpdate, checkUpdate, downloadUpdate, installUpdate, skipUpdate, answerUpdateAsk,
  }
}

export type AppStore = ReturnType<typeof createApp>

let instance: AppStore | null = null

export function initApp(backend: Backend): AppStore {
  instance = createApp(backend)
  return instance
}

export function useApp(): AppStore {
  if (!instance) throw new Error('app store not initialised')
  return instance
}
