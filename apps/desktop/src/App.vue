<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import AndroidSetup from './components/AndroidSetup.vue'
import BottomSheet from './components/BottomSheet.vue'
import DemoPanel from './components/DemoPanel.vue'
import Icon, { type IconName } from './components/Icon.vue'
import IncomingCard from './components/IncomingCard.vue'
import ToastHost from './components/ToastHost.vue'
import DevicesView from './views/DevicesView.vue'
import HistoryView from './views/HistoryView.vue'
import NearbyView from './views/NearbyView.vue'
import SettingsView from './views/SettingsView.vue'
import { pushBack } from './platform/back'
import { useApp } from './stores/app'

const app = useApp()
const { t } = useI18n()

type Tab = 'nearby' | 'history' | 'devices' | 'settings'
const tab = ref<Tab>('nearby')
const tabs: { key: Tab; icon: IconName }[] = [
  { key: 'nearby', icon: 'radar' },
  { key: 'history', icon: 'history' },
  { key: 'devices', icon: 'devices' },
  { key: 'settings', icon: 'settings' },
]
const view = computed(() => ({ nearby: NearbyView, history: HistoryView, devices: DevicesView, settings: SettingsView })[tab.value])

// Android "back" on another tab returns to the first one before it leaves the app.
let releaseTabBack: (() => void) | null = null
watch(tab, (next, previous) => {
  if (next !== 'nearby' && previous === 'nearby') releaseTabBack = pushBack(() => (tab.value = 'nearby'))
  else if (next === 'nearby') {
    releaseTabBack?.()
    releaseTabBack = null
  }
})

// Something was shared into the app: the device list is where it gets sent.
watch(
  () => app.share.value,
  (share) => {
    if (share) tab.value = 'nearby'
  },
)

// Android first run: explain the permissions once. Everything in it is optional.
const SETUP_KEY = 'freedrop.android.setupShown'
const setupOpen = ref(false)
watch(
  () => app.ready.value && app.isAndroid.value,
  (android) => {
    if (!android) return
    let shown = false
    try {
      shown = localStorage.getItem(SETUP_KEY) === '1'
    } catch {
      /* storage unavailable: show it */
    }
    setupOpen.value = !shown
  },
  { immediate: true },
)
function closeSetup() {
  setupOpen.value = false
  try {
    localStorage.setItem(SETUP_KEY, '1')
  } catch {
    /* ignore */
  }
}

/** Small dot on the History tab while something is in flight. */
const busy = computed(() => app.transfers.value.some((x) => x.state === 'waiting' || x.state === 'transferring'))
</script>

<template>
  <div v-if="app.ready.value" class="shell">
    <main class="content">
      <Transition name="page" mode="out-in">
        <component :is="view" :key="tab" />
      </Transition>
    </main>

    <nav class="tabbar" :aria-label="t('app.name')">
      <button
        v-for="x in tabs"
        :key="x.key"
        class="tab"
        :class="{ on: tab === x.key }"
        :aria-current="tab === x.key ? 'page' : undefined"
        :title="app.isFluent.value ? t(`tabs.${x.key}`) : undefined"
        @click="tab = x.key"
      >
        <span class="ic">
          <Icon :name="x.icon" :size="22" />
          <i v-if="x.key === 'history' && busy" class="busy" />
        </span>
        <span class="lb">{{ t(`tabs.${x.key}`) }}</span>
      </button>
    </nav>

    <IncomingCard />
    <ToastHost />
    <DemoPanel />

    <BottomSheet :open="setupOpen" :title="t('android.setupTitle')" @close="closeSetup">
      <p class="setup-intro muted">{{ t('android.setupIntro') }}</p>
      <div class="card setup-card"><AndroidSetup /></div>
      <button class="btn primary block" @click="closeSetup">{{ t('android.setupDone') }}</button>
    </BottomSheet>
  </div>
</template>

<style scoped>
.shell {
  height: 100%;
  display: flex;
  flex-direction: column;
  max-width: 720px;
  margin: 0 auto;
  position: relative;
  /* Android: display cutout in landscape, and the on-screen keyboard. */
  /* The status bar inset sits here, outside the scrolling pages, so that
     scrolled content is clipped below the bar instead of sliding under it. */
  padding: var(--safe-top) var(--safe-right) var(--keyboard, 0px) var(--safe-left);
}
.setup-intro {
  font-size: 13px;
  margin-bottom: 12px;
}
.setup-card {
  margin-bottom: 14px;
  overflow: hidden;
}
.content {
  flex: 1;
  min-height: 0;
  position: relative;
}
.content > * {
  height: 100%;
}
.tabbar {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  padding: 4px 6px calc(4px + var(--safe-bottom));
  background: var(--surface);
  border-top: 1px solid var(--border);
}
.tab {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 1px;
  padding: 5px 2px 3px;
  border-radius: 10px;
  color: var(--text-2);
  font-size: 11px;
  font-weight: 600;
  transition: color 0.2s;
  min-width: 0;
}
.tab:hover {
  color: var(--text);
}
.tab.on {
  color: var(--accent);
}
.ic {
  position: relative;
  display: grid;
  place-items: center;
  width: 44px;
  height: 28px;
  border-radius: 14px;
  transition: background 0.2s;
}
.tab.on .ic {
  background: var(--accent-soft);
}
.lb {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.busy {
  position: absolute;
  top: 2px;
  right: 8px;
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--accent);
  border: 2px solid var(--surface);
  animation: blink 1.2s ease-in-out infinite;
}
.page-enter-active,
.page-leave-active {
  transition: opacity 0.14s ease, transform 0.14s ease;
}
.page-enter-from,
.page-leave-to {
  opacity: 0;
  transform: translateY(4px);
}
@keyframes blink {
  50% { opacity: 0.35; }
}
</style>
