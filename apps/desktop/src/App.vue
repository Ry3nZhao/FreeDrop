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

// Opened for a page (Android: the keyboard's settings): it lives under Settings.
watch(
  () => app.openPage.value,
  (page) => {
    if (page === 'ime' || page === 'update') tab.value = 'settings'
  },
  { immediate: true },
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

// First start: ask once whether to check for updates (docs/UPDATER-DESIGN.md 2.6, Q4).
// Not on top of the Android setup sheet; it comes after that one is closed.
const updateAskOpen = computed(() => !!app.update.value?.ask && !setupOpen.value)
const updateAsked = ref(false)
function answerUpdate(check: boolean) {
  updateAsked.value = true
  void app.answerUpdateAsk(check)
}

/** Small dot on the History tab while something is in flight. */
const busy = computed(() => app.transfers.value.some((x) => x.state === 'waiting' || x.state === 'transferring'))
</script>

<template>
  <div v-if="app.ready.value" class="shell">
    <nav class="tabbar" :aria-label="t('app.name')">
      <button
        v-for="x in tabs"
        :key="x.key"
        class="tab"
        :class="{ on: tab === x.key }"
        :aria-current="tab === x.key ? 'page' : undefined"
        :title="t(`tabs.${x.key}`)"
        @click="tab = x.key"
      >
        <span class="ic">
          <Icon :name="x.icon" :size="20" />
          <i v-if="x.key === 'history' && busy" class="busy" />
          <i v-if="x.key === 'settings' && app.updateBadge.value" class="badge" />
        </span>
        <span class="lb">{{ t(`tabs.${x.key}`) }}</span>
      </button>
    </nav>

    <main class="content">
      <Transition name="page" mode="out-in">
        <component :is="view" :key="tab" />
      </Transition>
    </main>

    <IncomingCard />
    <ToastHost />
    <DemoPanel />

    <BottomSheet :open="setupOpen" :title="t('android.setupTitle')" @close="closeSetup">
      <p class="setup-intro muted">{{ t('android.setupIntro') }}</p>
      <div class="card setup-card"><AndroidSetup /></div>
      <button class="btn primary block" @click="closeSetup">{{ t('android.setupDone') }}</button>
    </BottomSheet>

    <BottomSheet :open="updateAskOpen && !updateAsked" :title="t('update.askTitle')" :dismissible="false" @close="answerUpdate(false)">
      <p class="setup-intro muted">{{ t('update.askText') }}</p>
      <div class="ask-actions">
        <button class="btn primary block" @click="answerUpdate(true)">{{ t('update.askYes') }}</button>
        <button class="btn ghost block" @click="answerUpdate(false)">{{ t('update.askNo') }}</button>
      </div>
    </BottomSheet>
  </div>
</template>

<style scoped>
/*
 * Narrow (desktop window, phone): pages above, a bottom tab bar.
 * Wide (desktop window pulled out): a rail on the left, the page in a centred column.
 */
.shell {
  height: 100%;
  display: flex;
  flex-direction: column-reverse;
  position: relative;
  /* Android: display cutout in landscape, and the on-screen keyboard. The status bar inset sits
     here, outside the scrolling pages, so scrolled content is clipped below the bar. */
  padding: var(--safe-top) var(--safe-right) var(--keyboard, 0px) var(--safe-left);
}
.content {
  flex: 1;
  min-height: 0;
  position: relative;
}
.content > * {
  height: 100%;
}
.setup-intro {
  font-size: 13px;
  margin-bottom: 12px;
}
.setup-card {
  margin-bottom: 14px;
  overflow: hidden;
}
.tabbar {
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  padding: 0 6px var(--safe-bottom);
  background: var(--card);
  border-top: var(--stroke) solid var(--line);
}
.tab {
  position: relative;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
  padding: 8px 2px 9px;
  color: var(--ink-3);
  font-size: 11px;
  font-weight: 500;
  transition: color 0.2s;
  min-width: 0;
}
.tab::before {
  content: '';
  position: absolute;
  top: -0.5px;
  left: 50%;
  width: 0;
  height: 2px;
  background: var(--acc);
  transition: width 0.25s var(--ease), left 0.25s var(--ease);
}
.tab:hover {
  color: var(--ink);
}
.tab.on {
  color: var(--ink);
}
.tab.on::before {
  left: 30%;
  width: 40%;
}
.ic {
  position: relative;
  display: grid;
  place-items: center;
  width: 28px;
  height: 24px;
}
.lb {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.badge {
  position: absolute;
  top: 1px;
  right: 1px;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--warn);
  box-shadow: 0 0 0 2px var(--card);
}
.ask-actions {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.busy {
  position: absolute;
  top: 1px;
  right: 1px;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--acc);
  box-shadow: 0 0 0 2px var(--card);
  animation: blink 1.2s ease-in-out infinite;
}

@media (min-width: 760px) {
  .shell {
    flex-direction: row;
    /* iPad: keep the pages clear of the home indicator. */
    padding-bottom: max(var(--keyboard, 0px), var(--safe-bottom));
  }
  .tabbar {
    display: flex;
    flex-direction: column;
    gap: 4px;
    width: 84px;
    padding: 16px 8px;
    border-top: 0;
    border-right: var(--stroke) solid var(--line);
    background: var(--panel);
  }
  .tab {
    padding: 10px 2px;
    border-radius: var(--r-m);
  }
  .tab:hover {
    background: var(--hover);
  }
  .tab::before {
    top: 25%;
    left: -8px;
    width: 2px;
    height: 0;
    transition: height 0.25s var(--ease), top 0.25s var(--ease);
  }
  .tab.on::before {
    top: 25%;
    left: -8px;
    width: 2px;
    height: 50%;
  }
  .content > * {
    max-width: 760px;
    margin: 0 auto;
  }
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
