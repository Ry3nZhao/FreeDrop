<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { Transfer } from '../backend'
import Icon from '../components/Icon.vue'
import { useApp } from '../stores/app'
import { formatBytes, relativeTime } from '../utils/format'

const app = useApp()
const { t, locale } = useI18n()

function title(tr: Transfer): string {
  const name = app.peerName(tr)
  return tr.direction === 'send' ? t('history.sentTo', { name }) : t('history.receivedFrom', { name })
}

function summary(tr: Transfer): string {
  const first = tr.items[0]
  const label = tr.items.length > 1 ? t('history.items', tr.items.length) : first?.kind === 'text' ? first.text || first.name : first?.name ?? ''
  const parts = [label, formatBytes(tr.bytesTotal)]
  if (tr.state === 'done' && tr.resumedBytes) parts.push(t('history.resumed', { size: formatBytes(tr.resumedBytes) }))
  if (tr.error && (tr.state === 'failed' || tr.state === 'declined')) parts.push(tr.error)
  if (tr.direction === 'receive' && tr.resumable) parts.push(t('history.partialKept'))
  return parts.join(' · ')
}

const canResend = (tr: Transfer) => tr.direction === 'send' && tr.state === 'failed' && !!tr.resumable

function when(tr: Transfer): string {
  return tr.createdAt ? relativeTime(tr.createdAt, locale.value, app.now.value) : ''
}

const active = (tr: Transfer) => tr.state === 'waiting' || tr.state === 'transferring'
const percent = (tr: Transfer) => (tr.bytesTotal > 0 ? Math.min(100, Math.floor((tr.bytesDone / tr.bytesTotal) * 100)) : 0)
</script>

<template>
  <div class="page">
    <h1 class="page-title">{{ t('history.title') }}</h1>

    <div v-if="app.transfers.value.length === 0" class="empty">
      <Icon name="history" :size="40" />
      <h2>{{ t('history.empty') }}</h2>
      <p class="muted">{{ t('history.emptyBody') }}</p>
    </div>

    <TransitionGroup v-else name="row" tag="ul" class="list">
      <li v-for="tr in app.transfers.value" :key="tr.id" class="row card">
        <span class="dir" :class="tr.direction"><Icon :name="tr.direction === 'send' ? 'arrow-up' : 'arrow-down'" :size="18" /></span>
        <div class="main">
          <strong class="ellipsis">{{ title(tr) }}</strong>
          <span class="sub ellipsis muted">{{ summary(tr) }}</span>
          <div v-if="active(tr)" class="bar"><span :class="{ wait: tr.state === 'waiting' }" :style="{ width: tr.state === 'waiting' ? '' : `${percent(tr)}%` }" /></div>
        </div>
        <div class="side">
          <span class="state" :class="tr.state">
            <template v-if="tr.state === 'transferring'">{{ percent(tr) }}%</template>
            <template v-else>{{ t(`status.${tr.state === 'waiting' ? 'waiting' : tr.state}`) }}</template>
          </span>
          <span class="when muted">{{ when(tr) }}</span>
        </div>
        <button
          v-if="canResend(tr)"
          class="reveal"
          :title="t('history.resendHint')"
          :aria-label="t('history.resend')"
          @click="app.resendTransfer(tr.id)"
        >
          <Icon name="send" :size="17" />
        </button>
        <button
          v-if="tr.direction === 'receive' && tr.state === 'done' && tr.items.some((i) => i.kind !== 'text')"
          class="reveal"
          :title="t('toast.reveal')"
          :aria-label="t('toast.reveal')"
          @click="app.revealTransfer(tr.id)"
        >
          <Icon name="folder" :size="17" />
        </button>
      </li>
    </TransitionGroup>
  </div>
</template>

<style scoped>
.page {
  height: 100%;
  overflow-y: auto;
  padding: 14px;
}
.page-title {
  font-size: 20px;
  margin: 0 4px 12px;
}
.list {
  list-style: none;
  margin: 0;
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
.dir {
  flex: none;
  width: 36px;
  height: 36px;
  border-radius: 50%;
  display: grid;
  place-items: center;
}
.dir.send {
  background: var(--accent-soft);
  color: var(--accent);
}
.dir.receive {
  background: var(--success-soft);
  color: var(--success);
}
.main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.sub {
  font-size: 12.5px;
}
.side {
  flex: none;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  font-size: 12px;
}
.state {
  font-weight: 600;
}
.state.done {
  color: var(--success);
}
.state.declined,
.state.failed,
.state.cancelled {
  color: var(--danger);
}
.state.waiting,
.state.transferring {
  color: var(--accent);
}
.reveal {
  flex: none;
  padding: 7px;
  border-radius: 9px;
  color: var(--text-2);
}
.reveal:hover {
  background: var(--surface-2);
  color: var(--text);
}
.bar {
  margin-top: 5px;
  height: 4px;
  border-radius: 2px;
  background: var(--surface-2);
  overflow: hidden;
}
.bar span {
  display: block;
  height: 100%;
  background: var(--accent);
  transition: width 0.15s linear;
}
.bar span.wait {
  width: 30%;
  animation: slide 1.2s ease-in-out infinite alternate;
}
.empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  text-align: center;
  padding: 70px 24px;
  color: var(--text-2);
}
.empty h2 {
  color: var(--text);
  font-size: 16px;
  margin-top: 6px;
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
  transform: translateY(-8px);
}
@keyframes slide {
  from { transform: translateX(0); }
  to { transform: translateX(230%); }
}
</style>
