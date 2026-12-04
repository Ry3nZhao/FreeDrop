<script setup lang="ts">
// Settings → About and updates (docs/UPDATER-DESIGN.md 2.6, 3.4, 10): version, what the last check
// found, download / install, the three switches, and "Report a problem".
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import FeedbackSheet from './FeedbackSheet.vue'
import Toggle from './Toggle.vue'
import { useApp } from '../stores/app'
import { formatBytes, relativeTime } from '../utils/format'

const app = useApp()
const { t, locale } = useI18n()

const u = computed(() => app.update.value)
const s = computed(() => app.settings.value)
const avail = computed(() => u.value?.available ?? null)
const skipped = computed(() => !!avail.value && u.value?.skipped === avail.value.version)

const statusLine = computed(() => {
  const x = u.value
  if (!x) return null
  if (!x.configured) return { tone: '', text: t('update.notConfigured') }
  if (x.checking) return { tone: '', text: t('update.checking') }
  if (x.error && x.phase !== 'failed') return { tone: 'warn', text: t('update.failed', { detail: x.error }) }
  if (avail.value) return null
  if (!x.lastCheck) return { tone: '', text: t('update.neverChecked') }
  return { tone: 'ok', text: `${t('update.upToDate')} · ${t('update.lastCheck', { when: relativeTime(x.lastCheck, locale.value, app.now.value) })}` }
})

/** Why automatic updates still ask, or what they do here. */
const autoHint = computed(() => {
  const kind = u.value?.install
  if (kind === 'apk') return t('update.autoHintAndroid')
  if (u.value?.installsOnExit) return t('update.autoHintExit')
  return t('update.autoHintAsk')
})

/** This installation cannot install updates itself: the button opens the release page. */
const manualHint = computed(() => {
  const x = u.value
  if (!x || x.canInstall) return null
  return x.install === 'app' ? t('update.macManual') : t('update.manualOnly')
})

const notes = computed(() => (avail.value?.notes ?? '').split('\n').filter((l) => l.trim()).slice(0, 6).join('\n'))

function openPage() {
  if (avail.value) void app.backend.openLink(avail.value.page).catch(() => {})
}

const percent = computed(() => (u.value?.progress != null ? `${Math.round(u.value.progress * 100)}%` : ''))

const feedbackOpen = ref(false)
</script>

<template>
  <h2 class="section-title">{{ t('update.section') }}</h2>
  <section v-if="u && s" class="card group rows">
    <div class="item">
      <div class="grow">
        <span class="label">FreeDrop {{ u.current }}<span v-if="u.channel === 'beta'" class="tag">{{ t('update.channelBeta') }}</span></span>
        <span v-if="statusLine" class="hint state" :class="statusLine.tone"><i class="dot" />{{ statusLine.text }}</span>
      </div>
      <button v-if="u.configured" class="btn" :disabled="u.checking || u.phase === 'downloading' || u.phase === 'installing'" @click="app.checkUpdate()">
        {{ t('update.checkNow') }}
      </button>
    </div>

    <!-- What the last check found -->
    <div v-if="avail" class="item col found">
      <div class="head">
        <span class="label">{{ avail.prerelease ? t('update.availableBeta', { version: avail.version }) : t('update.available', { version: avail.version }) }}</span>
        <button class="btn ghost small-btn" @click="openPage">{{ t('update.whatsNew') }}</button>
      </div>
      <p v-if="notes && !skipped" class="notes faint">{{ notes }}</p>
      <p v-if="skipped" class="hint faint">{{ t('update.skipped', { version: avail.version }) }}</p>

      <template v-if="!skipped">
        <div v-if="u.phase === 'downloading'" class="progress" role="progressbar" :aria-valuenow="u.progress ?? undefined" aria-valuemin="0" aria-valuemax="1">
          <i :style="{ width: u.progress != null ? `${u.progress * 100}%` : '30%' }" :class="{ indeterminate: u.progress == null }" />
        </div>
        <span v-if="u.phase === 'downloading'" class="hint faint">{{ t('update.downloading', { percent }) }}</span>
        <span v-if="u.phase === 'failed' && u.error" class="hint state warn"><i class="dot" />{{ t('update.downloadFailed', { detail: u.error }) }}</span>
        <span v-if="u.phase === 'ready'" class="hint state ok"><i class="dot" />{{ t('update.ready') }}<template v-if="s.updateAuto && u.installsOnExit"> {{ t('update.installOnExit') }}</template></span>
        <span v-if="u.phase === 'ready' && u.error" class="hint state warn"><i class="dot" />{{ u.error }}</span>
        <span v-if="u.phase === 'installing'" class="hint faint">{{ t('update.installing') }}</span>
        <span v-if="manualHint" class="hint faint">{{ manualHint }}</span>

        <div class="actions">
          <button v-if="!u.canInstall" class="btn primary" @click="openPage">{{ t('update.goDownload') }}</button>
          <button
            v-else-if="u.phase === 'idle' || u.phase === 'failed'"
            class="btn primary"
            @click="app.downloadUpdate()"
          >
            {{ avail.size ? t('update.downloadSize', { size: formatBytes(avail.size) }) : t('update.download') }}
          </button>
          <button v-else-if="u.phase === 'ready'" class="btn primary" @click="app.installUpdate()">
            {{ u.install === 'apk' ? t('update.install') : t('update.restartInstall') }}
          </button>
          <button class="btn ghost" :disabled="u.phase === 'downloading' || u.phase === 'installing'" @click="app.skipUpdate(avail.version)">{{ t('update.skip') }}</button>
        </div>
      </template>
      <div v-else class="actions">
        <button class="btn ghost" @click="app.skipUpdate(null)">{{ t('update.unskip') }}</button>
      </div>
    </div>

    <template v-if="u.configured">
      <div class="item">
        <div class="grow">
          <span class="label">{{ t('update.autoCheck') }}</span>
          <span class="hint faint">{{ t('update.autoCheckHint') }}</span>
        </div>
        <Toggle :model-value="s.updateCheck === true" :label="t('update.autoCheck')" @update:model-value="app.updateSettings({ updateCheck: $event })" />
      </div>
      <div v-if="u.canInstall" class="item">
        <div class="grow">
          <span class="label">{{ t('update.auto') }}</span>
          <span class="hint faint">{{ autoHint }}</span>
        </div>
        <Toggle :model-value="s.updateAuto" :label="t('update.auto')" @update:model-value="app.updateSettings({ updateAuto: $event })" />
      </div>
      <div class="item">
        <div class="grow">
          <span class="label">{{ t('update.beta') }}</span>
          <span class="hint faint">{{ t('update.betaHint') }}</span>
        </div>
        <Toggle :model-value="s.updateBeta" :label="t('update.beta')" @update:model-value="app.updateSettings({ updateBeta: $event })" />
      </div>
    </template>

    <div class="item">
      <div class="grow">
        <span class="label">{{ t('update.feedback') }}</span>
        <span class="hint faint">{{ t('update.feedbackHint') }}</span>
      </div>
      <button class="btn" @click="feedbackOpen = true">{{ t('update.feedbackButton') }}</button>
    </div>
  </section>
  <FeedbackSheet :open="feedbackOpen" @close="feedbackOpen = false" />
</template>

<style scoped>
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
.tag {
  margin-left: 8px;
  padding: 1px 6px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 500;
  background: var(--panel);
  color: var(--ink-2);
}
.head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.small-btn {
  font-size: 12.5px;
}
.notes {
  margin: 0;
  font-size: 12.5px;
  white-space: pre-line;
  overflow-wrap: anywhere;
}
.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.progress {
  height: 4px;
  border-radius: 2px;
  background: var(--line-strong);
  overflow: hidden;
}
.progress i {
  display: block;
  height: 100%;
  background: var(--acc);
  transition: width 0.2s;
}
.progress i.indeterminate {
  animation: slide 1.2s ease-in-out infinite;
}
@keyframes slide {
  from {
    transform: translateX(-100%);
  }
  to {
    transform: translateX(340%);
  }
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
</style>
