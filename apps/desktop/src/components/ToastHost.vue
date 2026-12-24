<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { coreReason, useApp } from '../stores/app'
import { formatBytes } from '../utils/format'
import Icon from './Icon.vue'

const app = useApp()
const { t } = useI18n()

const receives = computed(() =>
  app.receiveToasts.value
    .map((id) => app.transfers.value.find((x) => x.id === id))
    .filter((x): x is NonNullable<typeof x> => !!x),
)

const pct = (b: number, total: number) => (total > 0 ? Math.min(100, Math.floor((b / total) * 100)) : 0)

async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text)
    app.notify(t('toast.copied'))
  } catch {
    app.notify(text)
  }
}
</script>

<template>
  <div class="host" aria-live="polite">
    <TransitionGroup name="toast">
      <div v-for="r in receives" :key="r.id" class="toast card">
        <template v-if="r.state === 'failed'">
          <span class="ico bad"><Icon name="alert" :size="18" /></span>
          <div class="body">
            <strong class="ellipsis">{{ t('toast.failedFrom', { name: app.peerName(r) }) }}</strong>
            <span v-if="r.error" class="sub ellipsis" :title="coreReason(r.error)">{{ coreReason(r.error) }}</span>
          </div>
          <button class="x" :aria-label="t('toast.dismiss')" @click="app.dismissReceiveToast(r.id)"><Icon name="x" :size="16" /></button>
        </template>

        <template v-else-if="r.state === 'done'">
          <span class="ico ok"><Icon name="check" :size="18" /></span>
          <div class="body">
            <strong class="ellipsis">{{ t('toast.receivedFrom', { name: app.peerName(r) }) }}</strong>
            <span v-if="r.items[0]?.kind === 'text'" class="sub ellipsis">{{ r.items[0].text ?? r.items[0].name }}</span>
            <span v-else class="sub ellipsis">{{ r.items.length > 1 ? t('history.items', r.items.length) : r.items[0]?.name }} · {{ formatBytes(r.bytesTotal) }}</span>
          </div>
          <button
            v-if="r.items[0]?.kind === 'text'"
            class="link"
            @click="copyText(r.items[0].text ?? r.items[0].name)"
          >
            {{ t('toast.copy') }}
          </button>
          <button v-else class="link" @click="app.revealTransfer(r.id)">{{ t('toast.reveal') }}</button>
          <button class="x" :aria-label="t('toast.dismiss')" @click="app.dismissReceiveToast(r.id)"><Icon name="x" :size="16" /></button>
        </template>

        <template v-else>
          <span class="ico level" :style="{ '--level': pct(r.bytesDone, r.bytesTotal) / 100 }"><Icon name="arrow-down" :size="16" /></span>
          <div class="body">
            <strong class="ellipsis">{{ t('toast.receiving', { name: app.peerName(r) }) }}</strong>
            <div class="bar"><span :style="{ width: `${pct(r.bytesDone, r.bytesTotal)}%` }" /></div>
          </div>
          <span class="pct muted">{{ pct(r.bytesDone, r.bytesTotal) }}%</span>
        </template>
      </div>

      <div v-for="i in app.infoToasts.value" :key="`i${i.id}`" class="toast card info">
        <div class="body"><span class="ellipsis">{{ i.text }}</span></div>
      </div>
    </TransitionGroup>
  </div>
</template>

<style scoped>
.host {
  position: fixed;
  z-index: 80;
  left: 0;
  right: 0;
  top: calc(10px + var(--safe-top));
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  padding: 0 12px;
  pointer-events: none;
}
.toast {
  pointer-events: auto;
  width: min(100%, 400px);
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 9px 8px 9px 10px;
  box-shadow: var(--shadow-overlay);
  font-size: 13px;
}
.toast.info {
  justify-content: center;
  padding: 9px 14px;
  background: var(--ink);
  color: var(--bg);
  border-color: transparent;
}
.ico {
  position: relative;
  flex: none;
  width: 30px;
  height: 30px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  overflow: hidden;
  background: var(--acc-soft);
  color: var(--acc);
}
.ico.ok {
  background: var(--acc);
  color: var(--acc-fg);
}
.ico.bad {
  background: var(--bad-soft);
  color: var(--bad);
}
/* Receiving: the circle fills from the bottom, like the device shapes. */
.ico.level::before {
  content: '';
  position: absolute;
  inset: auto 0 0 0;
  height: calc(var(--level) * 100%);
  background: var(--acc);
  opacity: 0.35;
  transition: height 0.3s var(--ease);
}
.ico :deep(.icon) {
  position: relative;
}
.body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.body strong {
  font-weight: 600;
}
.sub {
  font-size: 12px;
  color: var(--ink-2);
}
.link {
  flex: none;
  color: var(--acc);
  font-weight: 600;
  font-size: 12.5px;
  padding: 6px 8px;
  border-radius: var(--r-m);
}
.link:hover {
  background: var(--acc-soft);
}
.x {
  flex: none;
  width: 28px;
  height: 28px;
  border-radius: var(--r-m);
  display: grid;
  place-items: center;
  color: var(--ink-3);
}
.x:hover {
  background: var(--hover);
  color: var(--ink);
}
.bar {
  height: 3px;
  border-radius: 2px;
  background: var(--line);
  overflow: hidden;
  margin-top: 4px;
}
.bar span {
  display: block;
  height: 100%;
  background: var(--acc);
  transition: width 0.3s var(--ease);
}
.pct {
  flex: none;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
  padding-right: 6px;
}
.toast-enter-active,
.toast-leave-active {
  transition: opacity 0.2s, transform 0.25s var(--ease);
}
.toast-enter-from,
.toast-leave-to {
  opacity: 0;
  transform: translateY(-8px);
}
</style>
