<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { BleMode, ClipboardStatus, LanguageSetting } from '../backend'
import AndroidSetup from '../components/AndroidSetup.vue'
import Toggle from '../components/Toggle.vue'
import Icon from '../components/Icon.vue'
import { useApp } from '../stores/app'
import { relativeTime } from '../utils/format'

const app = useApp()
const { t, locale } = useI18n()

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

const version = '0.1.0'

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
  if (!c.enabled) return { tone: '', text: t('settings.clipOff') }
  const when = c.lastSyncAt ? t('settings.clipLastSync', { when: relativeTime(c.lastSyncAt, locale.value, app.now.value) }) : t('settings.clipNever')
  return { tone: 'ok', text: `${t('settings.clipRunning', { backend: c.backend ?? '?' })} · ${when}` }
})
/** Android: how copies made on this phone reach the other devices right now. */
const clipAndroid = computed(() => {
  const a = app.androidStatus.value
  if (!app.isAndroid.value || !a || !clip.value?.enabled) return null
  return a.shizukuActive ? t('android.clipViaShizuku') : t('android.clipForeground')
})
const clipNoDevices = computed(() => clip.value?.state === 'running' && clip.value.enabled && app.myDevices.value.length === 0)
</script>

<template>
  <div v-if="app.settings.value" class="page">
    <h1 class="page-title">{{ t('settings.title') }}</h1>

    <section class="card group">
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
        <span class="muted hint">{{ t('settings.deviceNameHint') }}</span>
      </div>

      <div class="item">
        <div class="grow">
          <span class="label">{{ t('settings.downloadDir') }}</span>
          <span class="muted hint ellipsis path" :title="app.settings.value.downloadDir">{{ app.settings.value.downloadDir }}</span>
          <span v-if="app.isAndroid.value" class="muted hint">{{ t('android.downloadHint') }}</span>
        </div>
        <button v-if="!app.isAndroid.value" class="btn" @click="changeDir"><Icon name="folder" :size="16" />{{ t('settings.change') }}</button>
      </div>
    </section>

    <section class="card group">
      <div class="item">
        <div class="grow">
          <span class="label">{{ t('settings.clipboard') }}</span>
          <span class="muted hint">{{ t('settings.clipboardHint') }}</span>
        </div>
        <Toggle
          :model-value="app.settings.value.clipboardSync"
          :label="t('settings.clipboard')"
          @update:model-value="app.updateSettings({ clipboardSync: $event })"
        />
      </div>
      <div v-if="clipLine" class="item clip-status" :class="clipLine.tone">
        <div class="grow">
          <span class="hint">{{ clipLine.text }}</span>
          <span v-if="clipNoDevices" class="hint muted">{{ t('settings.clipNoDevices') }}</span>
          <span v-if="clipAndroid" class="hint muted">{{ clipAndroid }}</span>
        </div>
      </div>
      <!-- Launch at login and the tray are desktop features. -->
      <div v-if="!app.isAndroid.value" class="item">
        <div class="grow">
          <span class="label">{{ t('settings.autostart') }}</span>
          <span class="muted hint">{{ t('settings.autostartHint') }}</span>
        </div>
        <Toggle
          :model-value="app.settings.value.autostart"
          :label="t('settings.autostart')"
          @update:model-value="app.updateSettings({ autostart: $event })"
        />
      </div>
    </section>

    <section v-if="app.settings.value.bleSupported" class="card group">
      <div class="item">
        <div class="grow">
          <label for="ble" class="label">{{ t('settings.ble') }}</label>
          <span class="muted hint">{{ t('settings.bleHint') }}</span>
        </div>
        <select
          id="ble"
          class="field select"
          :value="app.settings.value.ble"
          @change="setBleMode(($event.target as HTMLSelectElement).value as BleMode)"
        >
          <option value="off">{{ t('settings.bleOff') }}</option>
          <option value="window">{{ t('settings.bleWindow') }}</option>
          <option value="always">{{ t('settings.bleAlways') }}</option>
        </select>
      </div>
      <div v-if="bleProblem" class="item clip-status warn">
        <div class="grow">
          <span class="hint">{{ bleProblem === 'permission' ? t('settings.blePermission') : t('settings.bleRadioOff') }}</span>
        </div>
        <button v-if="bleProblem === 'permission'" class="btn" @click="app.androidAction('bluetooth')">{{ t('android.allow') }}</button>
      </div>
      <div v-if="app.settings.value.ble !== 'off'" class="item">
        <div class="grow">
          <label for="ble-expiry" class="label">{{ t('settings.bleExpiry') }}</label>
          <span class="muted hint">{{ t('settings.bleExpiryHint') }}</span>
        </div>
        <select
          id="ble-expiry"
          class="field select"
          :value="app.settings.value.bleExpiry"
          @change="app.updateSettings({ bleExpiry: Number(($event.target as HTMLSelectElement).value) })"
        >
          <option :value="15">{{ t('settings.bleExpirySeconds', { n: 15 }) }}</option>
          <option :value="30">{{ t('settings.bleExpirySeconds', { n: 30 }) }}</option>
          <option :value="60">{{ t('settings.bleExpirySeconds', { n: 60 }) }}</option>
          <option :value="0">{{ t('settings.bleExpiryNever') }}</option>
        </select>
      </div>
    </section>

    <template v-if="app.isAndroid.value">
      <h2 class="section-title">{{ t('android.section') }}</h2>
      <section class="card group">
        <div class="item">
          <div class="grow">
            <span class="label">{{ t('android.background') }}</span>
            <span class="muted hint">{{ t('android.backgroundHint') }}</span>
            <span class="hint" :class="app.androidStatus.value?.backgroundRunning ? 'on' : 'muted'">
              {{ app.androidStatus.value?.backgroundRunning ? t('android.backgroundOn') : t('android.backgroundOff') }}
            </span>
          </div>
        </div>
        <AndroidSetup full />
      </section>
    </template>

    <section class="card group">
      <div class="item">
        <label for="lang" class="label grow">{{ t('settings.language') }}</label>
        <select
          id="lang"
          class="field select"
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
        <span class="muted">{{ t('settings.themeFollow') }}</span>
      </div>
    </section>

    <p class="about muted">
      FreeDrop · {{ t('settings.version', { version }) }}<br />
      {{ app.backend.kind === 'mock' ? t('settings.backendMock') : t('settings.backendTauri') }}
    </p>
  </div>
</template>

<style scoped>
.page {
  height: 100%;
  overflow-y: auto;
  padding: 14px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
/* The page scrolls; its sections must keep their height instead of being squeezed. */
.page > * {
  flex-shrink: 0;
}
.page-title {
  font-size: 20px;
  margin: 0 4px;
}
.group {
  overflow: hidden;
}
.item {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 14px;
}
.item + .item {
  border-top: 1px solid var(--border);
}
.item.col {
  flex-direction: column;
  align-items: stretch;
  gap: 6px;
}
.grow {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.label {
  font-weight: 600;
}
.hint {
  font-size: 12.5px;
}
.path {
  max-width: 100%;
}
.field {
  font: inherit;
  color: var(--text);
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 8px 10px;
}
.select {
  min-width: 140px;
}
.clip-status {
  padding-top: 8px;
  padding-bottom: 8px;
  background: var(--surface-2);
}
.clip-status.ok .hint:first-child {
  color: var(--success);
}
.hint.on {
  color: var(--success);
}
.clip-status.warn .hint:first-child {
  color: var(--warn);
}
.about {
  text-align: center;
  font-size: 12px;
  padding: 6px 0 2px;
}
</style>
