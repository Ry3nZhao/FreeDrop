<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { SendOutcome } from '../backend/backend'
import { useApp } from '../stores/app'
import BottomSheet from './BottomSheet.vue'
import Icon from './Icon.vue'

const app = useApp()
const { t } = useI18n()
const demo = app.backend.demo

const open = ref(false)
const blocked = ref('')

type Trust = 'mine' | 'known' | 'stranger'
type What = 'files' | 'images' | 'text' | 'folder'

const trusts: { key: Trust; label: string }[] = [
  { key: 'mine', label: 'demo.fromMine' },
  { key: 'known', label: 'demo.fromKnown' },
  { key: 'stranger', label: 'demo.fromStranger' },
]
const contents: { key: What; label: string }[] = [
  { key: 'files', label: 'demo.contentFiles' },
  { key: 'images', label: 'demo.contentImages' },
  { key: 'text', label: 'demo.contentText' },
  { key: 'folder', label: 'demo.contentFolder' },
]
const outcomes: { key: SendOutcome; label: string }[] = [
  { key: 'accept', label: 'demo.accept' },
  { key: 'decline', label: 'demo.decline' },
  { key: 'fail', label: 'demo.fail' },
]

const trust = ref<Trust>('stranger')

function simulate(what: What) {
  const r = demo?.simulateIncoming(trust.value, what)
  blocked.value = r === 'blocked_off' ? t('demo.blockedOff') : r === 'blocked_mine' ? t('demo.blockedMine') : ''
  if (!r) open.value = false
}
</script>

<template>
  <template v-if="demo">
    <button class="fab" :title="t('demo.open')" :aria-label="t('demo.open')" @click="open = true">
      <Icon name="flask" :size="18" />
    </button>

    <BottomSheet :open="open" :title="t('demo.title')" @close="open = false">
      <div class="panel">
        <label class="auto">
          <input v-model="demo.state.auto" type="checkbox" />
          <span>{{ t('demo.auto') }}</span>
        </label>

        <h4>{{ t('demo.peers') }}</h4>
        <div class="chips">
          <button
            v-for="p in demo.peers"
            :key="p.device.id"
            class="chip"
            :class="{ on: p.online }"
            @click="demo.toggleOnline(p.device.id)"
          >
            <i class="dot" />{{ p.device.name }}
            <small>{{ p.device.trust === 'mine' ? '★' : p.device.trust === 'known' ? '•' : '?' }}</small>
          </button>
        </div>

        <h4>{{ t('demo.incoming') }}</h4>
        <div class="seg">
          <button v-for="x in trusts" :key="x.key" :class="{ on: trust === x.key }" @click="trust = x.key">{{ t(x.label) }}</button>
        </div>
        <div class="chips">
          <button v-for="c in contents" :key="c.key" class="chip plain" @click="simulate(c.key)">{{ t(c.label) }}</button>
        </div>
        <p v-if="blocked" class="warn">{{ blocked }}</p>

        <h4>{{ t('demo.nextSend') }}</h4>
        <div class="seg">
          <button v-for="o in outcomes" :key="o.key" :class="{ on: demo.state.nextOutcome === o.key }" @click="demo.state.nextOutcome = o.key">{{ t(o.label) }}</button>
        </div>
        <p class="note muted">{{ t('demo.nextSendNote') }}</p>

        <h4>{{ t('demo.timers') }}</h4>
        <div class="chips">
          <button class="chip plain" @click="demo.fastForwardVisibility()">{{ t('demo.ffVisibility') }}</button>
          <button class="chip plain" @click="demo.fastForwardPairing()">{{ t('demo.ffPairing') }}</button>
          <button class="chip plain" @click="demo.simulatePeerJoin()">{{ t('demo.peerJoin') }}</button>
          <button class="chip plain" @click="demo.simulateClipboardSync()">{{ t('demo.clipSync') }}</button>
        </div>
        <label class="auto">
          <input v-model="demo.state.clipboardUnsupported" type="checkbox" />
          <span>{{ t('demo.clipUnsupported') }}</span>
        </label>
        <p class="note muted">{{ t('demo.joinCodes') }}</p>
      </div>
    </BottomSheet>
  </template>
</template>

<style scoped>
.fab {
  position: fixed;
  z-index: 60;
  right: 10px;
  top: calc(10px + var(--safe-top));
  width: 34px;
  height: 34px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  background: var(--surface);
  border: 1px solid var(--border);
  color: var(--text-2);
  opacity: 0.8;
}
.fab:hover {
  opacity: 1;
  color: var(--accent);
}
.panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
  font-size: 13px;
}
h4 {
  margin: 8px 0 0;
  font-size: 12px;
  color: var(--text-2);
}
.auto {
  display: flex;
  gap: 8px;
  align-items: center;
  user-select: none;
}
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: 999px;
  background: var(--surface-2);
  font-size: 12.5px;
}
.chip small {
  color: var(--text-2);
}
.chip .dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--text-2);
  opacity: 0.45;
}
.chip.on .dot {
  background: var(--success);
  opacity: 1;
}
.chip.plain:hover {
  background: var(--accent-soft);
  color: var(--accent);
}
.seg {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: 1fr;
  background: var(--surface-2);
  border-radius: 9px;
  padding: 2px;
}
.seg button {
  padding: 6px 4px;
  border-radius: 7px;
  font-size: 12.5px;
  color: var(--text-2);
}
.seg button.on {
  background: var(--surface);
  color: var(--text);
  font-weight: 600;
  box-shadow: 0 1px 3px rgba(15, 20, 40, 0.15);
}
.warn {
  color: var(--warn);
}
.note {
  font-size: 12px;
}
</style>
