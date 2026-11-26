<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AndroidAction, PermissionState } from '../backend'
import { useApp } from '../stores/app'

/**
 * Android permissions and background behaviour: what each one is for, its real state, and the
 * button that asks for it. Used by the first-run sheet and by the settings page.
 * Nothing here is required to use the app; a refused permission is shown as such, with what
 * stops working because of it.
 */
defineProps<{ /** also show the Shizuku row (settings page) */ full?: boolean }>()

const app = useApp()
const { t } = useI18n()
const status = computed(() => app.androidStatus.value)
const showShizukuHelp = ref(false)

type Tone = 'ok' | 'warn' | 'muted'

function permission(state: PermissionState): { tone: Tone; text: string; button: string | null } {
  switch (state) {
    case 'granted':
      return { tone: 'ok', text: t('android.granted'), button: null }
    case 'not_needed':
      return { tone: 'muted', text: t('android.notNeeded'), button: null }
    case 'blocked':
      return { tone: 'warn', text: t('android.blocked'), button: t('android.openSettings') }
    default:
      return { tone: 'warn', text: t('android.denied'), button: t('android.allow') }
  }
}

const rows = computed(() => {
  const s = status.value
  if (!s) return []
  const battery = s.batteryExempt
    ? { tone: 'ok' as Tone, text: t('android.batteryExempt'), button: null }
    : { tone: 'muted' as Tone, text: t('android.batteryOptimised'), button: t('android.batteryAllow') }
  return [
    { key: 'notifications' as AndroidAction, title: t('android.notifications'), hint: t('android.notificationsHint'), ...permission(s.notifications) },
    { key: 'nearby_wifi' as AndroidAction, title: t('android.nearby'), hint: t('android.nearbyHint'), ...permission(s.nearbyWifi) },
    { key: 'battery' as AndroidAction, title: t('android.battery'), hint: t('android.batteryHint'), ...battery },
  ]
})

const shizuku = computed(() => {
  const s = status.value
  if (!s) return null
  switch (s.shizuku) {
    case 'authorized':
      return s.shizukuActive
        ? { tone: 'ok' as Tone, text: t('android.shizukuActive'), button: null }
        : { tone: 'warn' as Tone, text: t('android.shizukuIdle', { reason: s.shizukuError ?? t('android.shizukuIdleOff') }), button: null }
    case 'not_authorized':
      return { tone: 'warn' as Tone, text: t('android.shizukuNotAuthorized'), button: t('android.shizukuAuthorize') }
    case 'not_running':
      return { tone: 'warn' as Tone, text: t('android.shizukuNotRunning'), button: t('android.shizukuOpen') }
    default:
      return { tone: 'muted' as Tone, text: t('android.shizukuNotInstalled'), button: null }
  }
})
</script>

<template>
  <div v-if="status" class="rows">
    <p v-if="status.coreError" class="row error">{{ t('android.coreError', { reason: status.coreError }) }}</p>

    <div v-for="row in rows" :key="row.key" class="row">
      <div class="grow">
        <span class="label">{{ row.title }}</span>
        <span class="hint muted">{{ row.hint }}</span>
        <span class="hint state" :class="row.tone">{{ row.text }}</span>
      </div>
      <button v-if="row.button" class="btn" @click="app.androidAction(row.key)">{{ row.button }}</button>
    </div>

    <template v-if="full && shizuku">
      <div class="row">
        <div class="grow">
          <span class="label">{{ t('android.shizuku') }}</span>
          <span class="hint muted">{{ t('android.shizukuHint') }}</span>
          <span class="hint state" :class="shizuku.tone">{{ shizuku.text }}</span>
          <button class="more" @click="showShizukuHelp = !showShizukuHelp">
            {{ showShizukuHelp ? t('android.less') : t('android.shizukuHow') }}
          </button>
        </div>
        <button v-if="shizuku.button" class="btn" @click="app.androidAction('shizuku')">{{ shizuku.button }}</button>
      </div>
      <div v-if="showShizukuHelp" class="row help">
        <p>{{ t('android.shizukuHelp1') }}</p>
        <p>{{ t('android.shizukuHelp2') }}</p>
        <p>{{ t('android.shizukuHelp3') }}</p>
        <p>{{ t('android.shizukuHelp4') }}</p>
      </div>
    </template>
  </div>
</template>

<style scoped>
.row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 14px;
}
.row + .row {
  border-top: 1px solid var(--border);
}
.grow {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.label {
  font-weight: 600;
}
.hint {
  font-size: 12.5px;
}
.state.ok {
  color: var(--success);
}
.state.warn {
  color: var(--warn);
}
.state.muted {
  color: var(--text-2);
}
.btn {
  flex-shrink: 0;
}
.more {
  align-self: flex-start;
  color: var(--accent);
  font-size: 12.5px;
  font-weight: 600;
  padding: 4px 0;
}
.help {
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
  font-size: 12.5px;
  background: var(--surface-2);
  user-select: text;
  -webkit-user-select: text;
}
.error {
  color: var(--danger);
  font-size: 12.5px;
}
</style>
