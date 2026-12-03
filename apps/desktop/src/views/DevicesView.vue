<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Device } from '../backend'
import BottomSheet from '../components/BottomSheet.vue'
import DeviceShape from '../components/DeviceShape.vue'
import Icon from '../components/Icon.vue'
import PairingSheet from '../components/PairingSheet.vue'
import { useApp } from '../stores/app'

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

    <div class="group card rows">
      <section v-if="app.self.value" class="row this">
        <DeviceShape :kind="app.self.value.kind" trust="mine" :level="1" :size="40" />
        <div class="main">
          <strong class="ellipsis">{{ app.self.value.name }}</strong>
          <span class="sub faint">{{ t('devices.thisDevice') }} · {{ t(`kind.${app.self.value.kind}`) }}</span>
        </div>
      </section>

      <TransitionGroup name="row" tag="ul" class="list rows">
        <li v-for="d in app.myDevices.value" :key="d.id" class="row">
          <DeviceShape :kind="d.kind" trust="mine" :dim="!d.online" :size="40" />
          <div class="main">
            <strong class="ellipsis">{{ d.name }}</strong>
            <span class="sub" :class="d.online ? 'on' : 'faint'">
              <i class="dot" :class="{ on: d.online }" />{{ d.online ? t('devices.online') : t('devices.offline') }} · {{ t(`kind.${d.kind}`) }}
            </span>
          </div>
          <button class="rm" :title="t('devices.remove')" :aria-label="`${t('devices.remove')} ${d.name}`" @click="askRemove(d)">
            <Icon name="trash" :size="16" />
          </button>
        </li>
      </TransitionGroup>
    </div>

    <p v-if="app.myDevices.value.length === 0" class="empty faint">{{ t('devices.empty') }}</p>

    <button class="btn primary block add" @click="pairingOpen = true">
      <Icon name="plus" :size="16" />{{ t('devices.add') }}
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
.intro {
  font-size: 12.5px;
  margin: -6px 0 16px;
}
.group {
  padding: 0 12px;
}
.list:empty {
  display: none;
}
.list {
  list-style: none;
  margin: 0;
  padding: 0;
}
.row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 0;
  min-width: 0;
}
.main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.main strong {
  font-weight: 600;
  font-size: 13.5px;
}
.sub {
  font-size: 12px;
  display: flex;
  align-items: center;
  gap: 6px;
}
.sub.on {
  color: var(--acc);
}
.dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ink-3);
}
.dot.on {
  background: var(--acc);
}
.rm {
  width: 32px;
  height: 32px;
  border-radius: var(--r-m);
  display: grid;
  place-items: center;
  color: var(--ink-3);
  transition: background 0.15s, color 0.15s;
}
.rm:hover {
  background: var(--bad-soft);
  color: var(--bad);
}
.empty {
  font-size: 12.5px;
  text-align: center;
  padding: 18px 0 4px;
}
.add {
  margin-top: 16px;
}
.confirm-body {
  font-size: 13px;
  margin-bottom: 16px;
}
.confirm-row {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}
.row-enter-active,
.row-leave-active {
  transition: opacity 0.25s, transform 0.25s var(--ease);
}
.row-move {
  transition: transform 0.3s var(--ease);
}
.row-enter-from,
.row-leave-to {
  opacity: 0;
  transform: translateX(-8px);
}
</style>
