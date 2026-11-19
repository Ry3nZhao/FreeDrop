<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Device } from '../backend'
import BottomSheet from '../components/BottomSheet.vue'
import Icon from '../components/Icon.vue'
import PairingSheet from '../components/PairingSheet.vue'
import { useApp } from '../stores/app'
import { hueFor } from '../utils/format'

const app = useApp()
const { t } = useI18n()

const pairingOpen = ref(false)
const removing = ref<Device | null>(null)
const lastRemoving = ref<Device | null>(null)

function askRemove(d: Device) {
  removing.value = d
  lastRemoving.value = d
}

async function confirmRemove() {
  const d = removing.value
  removing.value = null
  if (d) await app.removeDevice(d.id)
}
</script>

<template>
  <div class="page">
    <h1 class="page-title">{{ t('devices.title') }}</h1>
    <p class="intro muted">{{ t('devices.intro') }}</p>

    <section v-if="app.self.value" class="card row this">
      <span class="disc" :style="{ '--h': hueFor(app.self.value.name) }"><Icon :name="app.self.value.kind" :size="22" /></span>
      <div class="main">
        <strong class="ellipsis">{{ app.self.value.name }}</strong>
        <span class="muted sub">{{ t('devices.thisDevice') }} · {{ t(`kind.${app.self.value.kind}`) }}</span>
      </div>
    </section>

    <TransitionGroup name="row" tag="ul" class="list">
      <li v-for="d in app.myDevices.value" :key="d.id" class="card row">
        <span class="disc" :class="{ off: !d.online }" :style="{ '--h': hueFor(d.name) }"><Icon :name="d.kind" :size="22" /></span>
        <div class="main">
          <strong class="ellipsis">{{ d.name }}</strong>
          <span class="sub" :class="d.online ? 'on' : 'muted'">
            <i class="dot" :class="{ on: d.online }" />{{ d.online ? t('devices.online') : t('devices.offline') }} · {{ t(`kind.${d.kind}`) }}
          </span>
        </div>
        <button class="rm" :title="t('devices.remove')" :aria-label="`${t('devices.remove')} ${d.name}`" @click="askRemove(d)">
          <Icon name="trash" :size="18" />
        </button>
      </li>
    </TransitionGroup>

    <p v-if="app.myDevices.value.length === 0" class="empty muted">{{ t('devices.empty') }}</p>

    <button class="btn primary block add" @click="pairingOpen = true">
      <Icon name="plus" :size="18" />{{ t('devices.add') }}
    </button>

    <PairingSheet :open="pairingOpen" @close="pairingOpen = false" />

    <BottomSheet :open="!!removing" :title="t('devices.removeTitle', { name: (removing ?? lastRemoving)?.name ?? '' })" @close="removing = null">
      <p class="muted confirm-body">{{ t('devices.removeBody') }}</p>
      <div class="confirm-row">
        <button class="btn" @click="removing = null">{{ t('devices.cancel') }}</button>
        <button class="btn danger" @click="confirmRemove">{{ t('devices.removeConfirm') }}</button>
      </div>
    </BottomSheet>
  </div>
</template>

<style scoped>
.page {
  height: 100%;
  overflow-y: auto;
  padding: calc(14px + var(--safe-top)) 14px 14px;
}
.page-title {
  font-size: 20px;
  margin: 0 4px 6px;
}
.intro {
  font-size: 13px;
  margin: 0 4px 14px;
}
.list {
  list-style: none;
  margin: 8px 0 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 10px 12px;
}
.this {
  background: var(--accent-soft);
  border-color: transparent;
}
.disc {
  flex: none;
  width: 42px;
  height: 42px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  color: #fff;
  background: linear-gradient(145deg, hsl(var(--h) 72% 62%), hsl(calc(var(--h) + 38) 68% 46%));
  transition: filter 0.2s;
}
.disc.off {
  filter: grayscale(0.85) opacity(0.65);
}
.main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.sub {
  font-size: 12.5px;
  display: flex;
  align-items: center;
  gap: 6px;
}
.sub.on {
  color: var(--success);
}
.dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--text-2);
  opacity: 0.5;
}
.dot.on {
  background: var(--success);
  opacity: 1;
}
.rm {
  flex: none;
  padding: 8px;
  border-radius: 10px;
  color: var(--text-2);
}
.rm:hover {
  color: var(--danger);
  background: var(--danger-soft);
}
.empty {
  text-align: center;
  padding: 22px 0 10px;
}
.add {
  margin-top: 16px;
  min-height: 44px;
}
.confirm-body {
  text-align: center;
  font-size: 13px;
  margin-bottom: 16px;
}
.confirm-row {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}
.row-enter-active,
.row-leave-active {
  transition: transform 0.3s ease, opacity 0.25s ease;
}
.row-move {
  transition: transform 0.3s ease;
}
.row-enter-from,
.row-leave-to {
  opacity: 0;
  transform: translateX(14px);
}
</style>
