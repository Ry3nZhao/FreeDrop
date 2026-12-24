<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { BleMode, ClipboardStatus, LanguageSetting, ProtocolStatus, XiaomiAccount } from '../backend'
import { describeError } from '../stores/app'
import AndroidSetup from '../components/AndroidSetup.vue'
import KeyboardSheet from '../components/KeyboardSheet.vue'
import Toggle from '../components/Toggle.vue'
import UpdateSection from '../components/UpdateSection.vue'
import VisibilitySwitch from '../components/VisibilitySwitch.vue'
import Icon from '../components/Icon.vue'
import { useApp } from '../stores/app'
import { fingerprint, relativeTime } from '../utils/format'

const app = useApp()
const { t, te, locale } = useI18n()

const name = ref(app.settings.value?.deviceName ?? '')
watch(() => app.settings.value?.deviceName, (v) => (name.value = v ?? ''))

function commitName() {
  const v = name.value.trim()
  if (!v) {
    name.value = app.settings.value?.deviceName ?? ''
    return
  }
  if (v !== app.settings.value?.deviceName) {
    // On failure the toast explains and the field falls back to the stored name.
    void app.updateSettings({ deviceName: v }).then(() => (name.value = app.settings.value?.deviceName ?? v))
  }
}

async function changeDir() {
  const dir = await app.backend.pickFolder()
  if (dir) await app.updateSettings({ downloadDir: dir })
}

const version = computed(() => app.update.value?.current ?? '')

// iOS suspends the app soon after it leaves the screen, so "always" cannot be kept there.
const bleModes = computed<BleMode[]>(() => (app.isIos.value ? ['off', 'window'] : ['off', 'window', 'always']))
const bleKey = { off: 'bleOff', window: 'bleWindow', always: 'bleAlways' } as const

async function setBleMode(mode: BleMode) {
  await app.updateSettings({ ble: mode })
  // Android: the radio needs the Bluetooth part of "Nearby devices"; asks only if it is missing.
  if (mode !== 'off' && app.isAndroid.value) void app.androidAction('bluetooth')
}
/** Why Bluetooth discovery is switched on but cannot work right now (Android reports this). */
const bleProblem = computed(() => {
  const ble = app.androidStatus.value?.ble
  if (!app.isAndroid.value || !ble || app.settings.value?.ble === 'off') return null
  if (ble.permission === 'denied') return 'permission'
  if (ble.bluetooth !== 'on') return 'radio'
  return null
})

// Real state of the clipboard engine, polled while this page is open.
const clip = ref<ClipboardStatus | null>(null)
async function refreshClip() {
  try {
    clip.value = await app.backend.getClipboardStatus()
  } catch {
    /* the engine state is informational; keep the last known one */
  }
}
let clipTimer: ReturnType<typeof setInterval> | undefined
onMounted(() => {
  void refreshClip()
  if (app.isAndroid.value) void app.refreshAndroid()
  clipTimer = setInterval(() => {
    void refreshClip()
    if (app.isAndroid.value) void app.refreshAndroid()
  }, 2000)
})
onBeforeUnmount(() => clearInterval(clipTimer))
watch(() => app.settings.value?.clipboardSync, refreshClip)

const clipLine = computed(() => {
  const c = clip.value
  if (!c) return null
  if (c.state === 'unsupported') {
    return { tone: 'warn', text: t('settings.clipUnsupported', { reason: c.reason ?? '?' }) }
  }
  if (c.state === 'stopped') return { tone: '', text: t('settings.clipStopped') }
  if (!c.enabled) return null
  const when = c.lastSyncAt ? t('settings.clipLastSync', { when: relativeTime(c.lastSyncAt, locale.value, app.now.value) }) : t('settings.clipNever')
  return { tone: 'ok', text: when }
})
/** Android: how copies made on this phone reach the other devices right now. */
const clipAndroid = computed(() => {
  const a = app.androidStatus.value
  if (!app.isAndroid.value || !a || !clip.value?.enabled) return null
  return a.shizukuActive ? t('android.clipViaShizuku') : t('android.clipForeground')
})
// The FreeDrop keyboard's settings (Android), also opened from the keyboard and system settings.
const keyboardOpen = ref(false)
watch(
  () => app.openPage.value,
  (page) => {
    if (page === 'ime') {
      keyboardOpen.value = true
      app.openPage.value = null
    }
  },
  { immediate: true },
)
const imeLabel = computed(() => {
  const s = app.androidStatus.value?.ime
  return s === 'default' ? t('ime.statusDefault') : s === 'enabled' ? t('ime.statusEnabled') : t('ime.statusOff')
})

/** One line under a protocol's switch: its state as the core reports it. */
function protocolLine(p: ProtocolStatus) {
  switch (p.state) {
    case 'off':
      return { tone: '', text: t('interop.state.off') }
    case 'starting':
      return { tone: '', text: t('interop.state.starting') }
    case 'ready':
      return { tone: 'ok', text: p.discoverable ? t('interop.state.readyVisible') : t('interop.state.ready') }
    case 'degraded':
      return { tone: 'warn', text: t('interop.state.degraded', { reason: p.reason ?? '?' }) }
    case 'unavailable':
      return { tone: 'warn', text: t('interop.state.unavailable', { reason: p.reason ?? '?' }) }
  }
}

// --- 小米互传: the account, signed in once with a QR code -----------------
const xiaomi = ref<XiaomiAccount | { error: string } | null>(null)
const xiaomiQr = ref<string | null>(null)
const xiaomiBusy = ref(false)
const xiaomiRegion = ref('cn')
const xiaomiRegions = ['cn', 'sg', 'de', 'ru', 'i2', 'us']
const hasXiaomi = computed(() => app.protocols.value.some((p) => p.protocol === 'xiaomi'))
const xiaomiSignedIn = computed(() => !!xiaomi.value && !('error' in xiaomi.value))

async function loadXiaomi() {
  if (!hasXiaomi.value) return
  try {
    xiaomi.value = await app.backend.getXiaomiAccount()
  } catch {
    xiaomi.value = null
  }
}
watch(hasXiaomi, () => void loadXiaomi(), { immediate: true })

async function xiaomiSignIn() {
  xiaomiBusy.value = true
  try {
    const login = await app.backend.startXiaomiLogin(xiaomiRegion.value)
    xiaomiQr.value = login.image
    xiaomi.value = await app.backend.waitXiaomiLogin()
  } catch (e) {
    // Cancelling is not a failure worth a toast.
    if (xiaomiQr.value !== null) app.notify(t('interop.xiaomi.failed', { reason: describeError(e) }))
  } finally {
    xiaomiQr.value = null
    xiaomiBusy.value = false
  }
}

function xiaomiCancel() {
  xiaomiQr.value = null
  void app.backend.cancelXiaomiLogin()
}

async function xiaomiSignOut() {
  try {
    await app.backend.signOutXiaomi()
    xiaomi.value = null
  } catch (e) {
    app.notify(describeError(e))
  }
}
onBeforeUnmount(() => {
  if (xiaomiQr.value !== null) xiaomiCancel()
})

const clipNoDevices = computed(() => clip.value?.state === 'running' && clip.value.enabled && app.myDevices.value.length === 0)
</script>

<template>
  <div v-if="app.settings.value" class="page">
    <h1 class="page-title">{{ t('settings.title') }}</h1>

    <section class="card group rows">
      <div class="item col">
        <label for="dn" class="label">{{ t('settings.deviceName') }}</label>
        <input
          id="dn"
          v-model="name"
          class="field"
          maxlength="40"
          @blur="commitName"
          @keydown.enter="($event.target as HTMLInputElement).blur()"
        />
        <span v-if="app.self.value" class="hint faint" :title="t('settings.fingerprintHint')">
          {{ t('settings.fingerprint', { fp: fingerprint(app.self.value.id) }) }}
        </span>
      </div>

      <div class="item">
        <div class="grow">
          <span class="label">{{ t('settings.downloadDir') }}</span>
          <span class="hint faint ellipsis path" :title="app.settings.value.downloadDir">{{ app.settings.value.downloadDir }}</span>
          <span v-if="app.isAndroid.value" class="hint faint">{{ t('android.downloadHint') }}</span>
          <span v-if="app.isIos.value" class="hint faint">{{ t('android.iosDownloadHint') }}</span>
        </div>
        <button v-if="!app.isMobile.value" class="btn" @click="changeDir"><Icon name="folder" :size="15" />{{ t('settings.change') }}</button>
      </div>
    </section>

    <h2 class="section-title">{{ t('settings.receiving') }}</h2>
    <section class="card group rows">
      <div class="item col">
        <span class="label">{{ t('vis.title') }}</span>
        <VisibilitySwitch labels class="wide" />
        <span class="hint faint">{{ t(`vis.${app.visibility.value.mode}Desc`) }}</span>
      </div>

      <div class="item">
        <div class="grow">
          <span class="label">{{ t('settings.clipboard') }}</span>
          <span v-if="clipLine" class="hint state" :class="clipLine.tone"><i class="dot" />{{ clipLine.text }}</span>
          <span v-if="clipNoDevices" class="hint faint">{{ t('settings.clipNoDevices') }}</span>
          <span v-if="clipAndroid" class="hint faint">{{ clipAndroid }}</span>
        </div>
        <Toggle
          :model-value="app.settings.value.clipboardSync"
          :label="t('settings.clipboard')"
          @update:model-value="app.updateSettings({ clipboardSync: $event })"
        />
      </div>
    </section>

    <template v-if="app.settings.value.bleSupported">
      <h2 class="section-title">{{ t('settings.discovery') }}</h2>
      <section class="card group rows">
        <div class="item col">
          <span id="ble-label" class="label">{{ t('settings.ble') }}</span>
          <div class="seg" role="radiogroup" aria-labelledby="ble-label" :style="{ '--n': bleModes.length }">
            <span class="thumb" :style="{ transform: `translateX(${Math.max(0, bleModes.indexOf(app.settings.value.ble)) * 100}%)` }" :class="{ off: app.settings.value.ble === 'off' }" />
            <button
              v-for="m in bleModes"
              :key="m"
              role="radio"
              :aria-checked="app.settings.value.ble === m"
              :class="{ on: app.settings.value.ble === m }"
              @click="setBleMode(m)"
            >
              {{ t(`settings.${bleKey[m]}`) }}
            </button>
          </div>
          <span class="hint faint">{{ t('settings.bleHint') }}</span>
        </div>
        <div v-if="bleProblem" class="item">
          <span class="hint state warn grow"><i class="dot" />{{ bleProblem === 'permission' ? t('settings.blePermission') : t('settings.bleRadioOff') }}</span>
          <button v-if="bleProblem === 'permission'" class="btn" @click="app.androidAction('bluetooth')">{{ t('android.allow') }}</button>
        </div>
        <div v-if="app.settings.value.ble !== 'off'" class="item">
          <label for="ble-expiry" class="label grow">{{ t('settings.bleExpiry') }}</label>
          <select
            id="ble-expiry"
            class="field"
            :value="app.settings.value.bleExpiry"
            @change="app.updateSettings({ bleExpiry: Number(($event.target as HTMLSelectElement).value) })"
          >
            <option :value="15">{{ t('settings.bleExpirySeconds', { n: 15 }) }}</option>
            <option :value="30">{{ t('settings.bleExpirySeconds', { n: 30 }) }}</option>
            <option :value="60">{{ t('settings.bleExpirySeconds', { n: 60 }) }}</option>
            <option :value="0">{{ t('settings.bleExpiryNever') }}</option>
          </select>
        </div>
        <div class="item">
          <div class="grow">
            <span class="label">{{ t('settings.legacy') }}</span>
            <span class="hint faint">{{ t('settings.legacyHint') }}</span>
          </div>
          <Toggle
            :model-value="!!app.settings.value.allowLegacyPeers"
            :label="t('settings.legacy')"
            @update:model-value="app.updateSettings({ allowLegacyPeers: $event })"
          />
        </div>
      </section>
    </template>

    <template v-if="app.protocols.value.length">
      <h2 class="section-title">{{ t('interop.section') }}</h2>
      <section class="card group rows">
        <div v-for="p in app.protocols.value" :key="p.protocol" class="item">
          <div class="grow">
            <span class="label">{{ t(`protocol.${p.protocol}`) }}</span>
            <span v-if="te(`interop.desc.${p.protocol}`)" class="hint faint">{{ t(`interop.desc.${p.protocol}`) }}</span>
            <span class="hint state" :class="protocolLine(p).tone"><i class="dot" />{{ protocolLine(p).text }}</span>
            <div v-if="p.protocol === 'xiaomi'" class="xiaomi">
              <template v-if="xiaomiSignedIn">
                <span class="hint">{{ t('interop.xiaomi.signedIn', { account: (xiaomi as XiaomiAccount).account }) }}</span>
                <button class="btn ghost" @click="xiaomiSignOut">{{ t('interop.xiaomi.signOut') }}</button>
              </template>
              <template v-else-if="xiaomiQr">
                <img class="qr" :src="xiaomiQr" alt="" />
                <span class="hint">{{ t('interop.xiaomi.scan') }}</span>
                <button class="btn ghost" @click="xiaomiCancel">{{ t('interop.xiaomi.cancel') }}</button>
              </template>
              <template v-else>
                <span v-if="xiaomi && 'error' in xiaomi" class="hint warn">{{ t('interop.xiaomi.broken', { reason: xiaomi.error }) }}</span>
                <label class="hint">
                  {{ t('interop.xiaomi.region') }}
                  <select v-model="xiaomiRegion" :disabled="xiaomiBusy">
                    <option v-for="r in xiaomiRegions" :key="r" :value="r">{{ t(`interop.xiaomi.regions.${r}`) }}</option>
                  </select>
                </label>
                <button class="btn ghost" :disabled="xiaomiBusy" @click="xiaomiSignIn">{{ t('interop.xiaomi.signIn') }}</button>
              </template>
            </div>
          </div>
          <Toggle
            :model-value="p.state !== 'off'"
            :label="t(`protocol.${p.protocol}`)"
            @update:model-value="app.setProtocol(p.protocol, $event)"
          />
        </div>
        <div class="item">
          <span class="hint faint">{{ t('interop.hint') }}</span>
        </div>
      </section>
    </template>

    <template v-if="app.isAndroid.value">
      <h2 class="section-title">{{ t('android.section') }}</h2>
      <section class="card group rows">
        <div class="item">
          <div class="grow">
            <span class="label">{{ t('android.background') }}</span>
            <span class="hint faint">{{ t('android.backgroundHint') }}</span>
          </div>
          <span class="hint state" :class="app.androidStatus.value?.backgroundRunning ? 'ok' : ''">
            <i class="dot" />{{ app.androidStatus.value?.backgroundRunning ? t('android.backgroundOn') : t('android.backgroundOff') }}
          </span>
        </div>
        <AndroidSetup full />
      </section>

      <h2 class="section-title">{{ t('ime.row') }}</h2>
      <section class="card group rows">
        <button class="item keyboard-row" @click="keyboardOpen = true">
          <div class="grow">
            <span class="label">{{ t('ime.title') }}</span>
            <span class="hint state" :class="app.androidStatus.value?.ime === 'default' ? 'ok' : ''"><i class="dot" />{{ imeLabel }}</span>
          </div>
          <Icon name="chevron-right" :size="16" />
        </button>
      </section>
      <KeyboardSheet :open="keyboardOpen" @close="keyboardOpen = false" />
    </template>

    <h2 class="section-title">{{ t('settings.general') }}</h2>
    <section class="card group rows">
      <!-- Launch at login and the tray are desktop features. -->
      <div v-if="!app.isMobile.value" class="item">
        <span class="label grow">{{ t('settings.autostart') }}</span>
        <Toggle
          :model-value="app.settings.value.autostart"
          :label="t('settings.autostart')"
          @update:model-value="app.updateSettings({ autostart: $event })"
        />
      </div>
      <div class="item">
        <label for="lang" class="label grow">{{ t('settings.language') }}</label>
        <select
          id="lang"
          class="field"
          :value="app.settings.value.language"
          @change="app.updateSettings({ language: ($event.target as HTMLSelectElement).value as LanguageSetting })"
        >
          <option value="auto">{{ t('settings.langAuto') }}</option>
          <option value="zh-CN">简体中文</option>
          <option value="en">English</option>
        </select>
      </div>
      <div class="item">
        <span class="label grow">{{ t('settings.appearance') }}</span>
        <span class="faint small">{{ t('settings.themeFollow') }}</span>
      </div>
    </section>

    <UpdateSection />

    <p class="about faint">
      <template v-if="version">FreeDrop · {{ t('settings.version', { version }) }}<br /></template>
      <template v-if="app.backend.kind === 'mock'">{{ t('settings.backendMock') }}</template>
    </p>
  </div>
</template>

<style scoped>
.xiaomi {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  margin-top: 6px;
}
.xiaomi .qr {
  width: 168px;
  height: 168px;
  padding: 8px;
  background: #fff;
  border-radius: 8px;
  image-rendering: pixelated;
}
.xiaomi select {
  margin-left: 4px;
}
.section-title {
  margin: 20px 0 8px;
}
.group {
  padding: 0 14px;
}
.item {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 0;
  min-height: 52px;
  min-width: 0;
}
.keyboard-row {
  width: 100%;
  text-align: left;
  color: var(--ink);
}
.keyboard-row > :last-child {
  color: var(--ink-3);
}
.item.col {
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
}
.grow {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.label {
  font-weight: 500;
}
.hint {
  font-size: 12px;
}
.small {
  font-size: 12.5px;
}
.path {
  direction: rtl;
  text-align: left;
}
.state {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--ink-2);
}
.state .dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ink-3);
  flex: none;
}
.state.ok {
  color: var(--acc);
}
.state.ok .dot {
  background: var(--acc);
}
.state.warn {
  color: var(--warn);
}
.state.warn .dot {
  background: var(--warn);
}
.wide {
  width: 100%;
}
.seg {
  position: relative;
  display: grid;
  grid-template-columns: repeat(var(--n, 3), 1fr);
  border: var(--stroke) solid var(--line-strong);
  border-radius: var(--r-m);
  background: var(--card);
  overflow: hidden;
}
.seg .thumb {
  position: absolute;
  inset: 0 auto 0 0;
  width: calc(100% / var(--n, 3));
  background: var(--acc);
  transition: transform 0.25s var(--ease), background 0.2s;
}
.seg .thumb.off {
  background: var(--ink-2);
}
.seg button {
  position: relative;
  height: 32px;
  font-size: 12.5px;
  font-weight: 500;
  color: var(--ink-2);
  transition: color 0.2s;
}
.seg button.on {
  color: var(--acc-fg);
}
.seg:has(.thumb.off) button.on {
  color: var(--bg);
}
html[data-platform='android'] .seg button,
html[data-platform='ios'] .seg button {
  height: 38px;
}
.about {
  text-align: center;
  font-size: 11.5px;
  margin-top: 24px;
}
</style>
