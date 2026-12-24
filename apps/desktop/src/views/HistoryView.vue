<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { Transfer } from '../backend'
import DeviceShape from '../components/DeviceShape.vue'
import Icon from '../components/Icon.vue'
import { coreReason, useApp } from '../stores/app'
import { formatBytes, relativeTime } from '../utils/format'

const app = useApp()
const { t, locale } = useI18n()

function summary(tr: Transfer): string {
  const first = tr.items[0]
  const label = tr.items.length > 1 ? t('history.items', tr.items.length) : first?.kind === 'text' ? first.text || first.name : first?.name ?? ''
  const parts = [label, formatBytes(tr.bytesTotal)]
  if (tr.state === 'done' && tr.resumedBytes) parts.push(t('history.resumed', { size: formatBytes(tr.resumedBytes) }))
  if (tr.error && (tr.state === 'failed' || tr.state === 'declined')) parts.push(coreReason(tr.error))
  if (tr.direction === 'receive' && tr.resumable) parts.push(t('history.partialKept'))
  return parts.join(' · ')
}

const canResend = (tr: Transfer) => tr.direction === 'send' && tr.state === 'failed' && !!tr.resumable

function when(tr: Transfer): string {
  return tr.createdAt ? relativeTime(tr.createdAt, locale.value, app.now.value) : ''
}

const fraction = (tr: Transfer) => (tr.bytesTotal > 0 ? Math.min(1, tr.bytesDone / tr.bytesTotal) : 0)

/** The peer's shape fills the same way the avatar on the Nearby page does. */
function look(tr: Transfer) {
  switch (tr.state) {
    case 'transferring': return { level: fraction(tr), tone: 'acc' as const }
    case 'waiting': return { level: 0, tone: 'warn' as const, wave: true }
    case 'done': return { level: 1, tone: 'acc' as const }
    default: return { level: Math.max(fraction(tr), 0.3), tone: 'bad' as const, hatched: true }
  }
}
const peer = (tr: Transfer) => app.deviceById(tr.peerId)
/** A stopped transfer whose arrived part is kept: show how far it got. */
const partial = (tr: Transfer) => tr.state === 'failed' && !!tr.resumable

const active = (tr: Transfer) => tr.state === 'waiting' || tr.state === 'transferring'
const percent = (tr: Transfer) => (tr.bytesTotal > 0 ? Math.min(100, Math.floor((tr.bytesDone / tr.bytesTotal) * 100)) : 0)
</script>

<template>
  <div class="page">
    <h1 class="page-title">{{ t('history.title') }}</h1>

    <div v-if="app.transfers.value.length === 0" class="empty">
      <span class="lines" aria-hidden="true"><i /><i /><i /></span>
      <h2>{{ t('history.empty') }}</h2>
      <p class="muted">{{ t('history.emptyBody') }}</p>
    </div>

    <TransitionGroup v-else name="row" tag="ul" class="list card rows">
      <li v-for="tr in app.transfers.value" :key="tr.id" class="row">
        <DeviceShape
          :kind="peer(tr)?.kind ?? 'unknown'"
          :trust="peer(tr)?.trust ?? 'known'"
          :size="36"
          v-bind="look(tr)"
        />
        <div class="main">
          <div class="head">
            <Icon :name="tr.direction === 'send' ? 'arrow-up' : 'arrow-down'" :size="13" class="dir" />
            <strong class="ellipsis">{{ app.peerName(tr) }}</strong>
            <span v-if="tr.direct" class="direct-tag" :title="t('status.directHint')"><Icon name="direct" :size="10" />{{ t('status.direct') }}</span>
          </div>
          <span class="sub ellipsis muted" :title="summary(tr)">{{ summary(tr) }}</span>
          <div v-if="active(tr) || partial(tr)" class="bar" :class="{ hatch: partial(tr), wait: tr.state === 'waiting' }">
            <span :style="{ width: tr.state === 'waiting' ? '' : `${percent(tr)}%` }" />
          </div>
        </div>
        <div class="side">
          <span class="state" :class="tr.state">
            <template v-if="tr.state === 'transferring' || partial(tr)">{{ percent(tr) }}%</template>
            <template v-else>{{ t(`status.${tr.state}`) }}</template>
          </span>
          <span class="when faint">{{ when(tr) }}</span>
        </div>
        <button
          v-if="canResend(tr)"
          class="act primary"
          :title="t('history.resendHint')"
          :aria-label="t('history.resend')"
          @click="app.resendTransfer(tr.id)"
        >
          <Icon name="resume" :size="15" />
        </button>
        <button
          v-else-if="active(tr)"
          class="act"
          :title="t('status.cancel')"
          :aria-label="t('status.cancel')"
          @click="app.cancelTransfer(tr.id)"
        >
          <Icon name="x" :size="15" />
        </button>
        <button
          v-else-if="tr.direction === 'receive' && tr.state === 'done' && tr.items.some((i) => i.kind !== 'text')"
          class="act"
          :title="t('toast.reveal')"
          :aria-label="t('toast.reveal')"
          @click="app.revealTransfer(tr.id)"
        >
          <Icon name="folder" :size="15" />
        </button>
      </li>
    </TransitionGroup>
  </div>
</template>

<style scoped>
.list {
  list-style: none;
  margin: 0;
  padding: 0 12px;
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
  gap: 1px;
}
.head {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.head strong {
  font-weight: 600;
  font-size: 13.5px;
}
.head .direct-tag {
  color: var(--acc);
}
.dir {
  color: var(--ink-3);
}
.sub {
  font-size: 12px;
}
.bar {
  height: 4px;
  margin-top: 5px;
  border-radius: 2px;
  background-color: var(--line);
  overflow: hidden;
}
.bar span {
  display: block;
  height: 100%;
  background: var(--acc);
  transition: width 0.3s var(--ease);
}
.bar.hatch {
  background-color: transparent;
  box-shadow: inset 0 0 0 var(--stroke) var(--line-strong);
}
.bar.hatch span {
  background: var(--bad);
}
.bar.wait span {
  width: 30%;
  background: var(--warn);
  animation: slide 1.4s ease-in-out infinite;
}
.side {
  flex: none;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 1px;
  font-size: 11.5px;
}
.state {
  font-weight: 500;
  color: var(--ink-2);
  font-variant-numeric: tabular-nums;
}
.state.transferring,
.state.done {
  color: var(--acc);
}
.state.waiting {
  color: var(--warn);
}
.state.failed,
.state.declined {
  color: var(--bad);
}
.act {
  flex: none;
  width: 32px;
  height: 32px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  color: var(--ink-2);
  border: var(--stroke) solid var(--line-strong);
  transition: background 0.15s, color 0.15s;
}
.act:hover {
  background: var(--hover);
  color: var(--ink);
}
.act.primary {
  background: var(--acc);
  border-color: var(--acc);
  color: var(--acc-fg);
}
.empty {
  text-align: center;
  padding: 72px 24px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}
.empty h2 {
  font-size: 15px;
  font-weight: 600;
}
.empty p {
  font-size: 12.5px;
}
.lines {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-bottom: 12px;
}
.lines i {
  display: block;
  height: 3px;
  border-radius: 2px;
  background: var(--line-strong);
}
.lines i:nth-child(1) { width: 56px; }
.lines i:nth-child(2) { width: 40px; }
.lines i:nth-child(3) { width: 24px; background: var(--acc); }
.row-enter-active,
.row-leave-active {
  transition: opacity 0.25s, transform 0.25s var(--ease);
}
.row-enter-from,
.row-leave-to {
  opacity: 0;
  transform: translateY(-6px);
}
@keyframes slide {
  from { transform: translateX(-100%); }
  to { transform: translateX(340%); }
}
</style>
