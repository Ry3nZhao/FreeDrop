<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import DemoPanel from './components/DemoPanel.vue'
import Icon, { type IconName } from './components/Icon.vue'
import IncomingCard from './components/IncomingCard.vue'
import ToastHost from './components/ToastHost.vue'
import DevicesView from './views/DevicesView.vue'
import HistoryView from './views/HistoryView.vue'
import NearbyView from './views/NearbyView.vue'
import SettingsView from './views/SettingsView.vue'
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
