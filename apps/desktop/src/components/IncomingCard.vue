<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Transfer } from '../backend'
import { useApp } from '../stores/app'
import { fingerprint, formatBytes } from '../utils/format'
import BottomSheet from './BottomSheet.vue'
import DeviceShape from './DeviceShape.vue'
import Icon from './Icon.vue'

const app = useApp()
const { t } = useI18n()

// Keep showing the last request while the sheet animates out.
const shown = ref<Transfer | null>(null)
watch(
  () => app.currentIncoming.value,
  (t) => {
    if (t) shown.value = t
  },
  { immediate: true },
)

const open = computed(() => !!app.currentIncoming.value)
const peer = computed(() => (shown.value ? app.deviceById(shown.value.peerId) : undefined))
const sender = computed(() => (shown.value ? app.peerName(shown.value) : ''))
const items = computed(() => shown.value?.items ?? [])
const isText = computed(() => items.value.length > 0 && items.value.every((i) => i.kind === 'text'))
const total = computed(() => items.value.reduce((n, i) => n + i.size, 0))
const visibleItems = computed(() => items.value.slice(0, 3))
const hasThumb = computed(() => !!shown.value?.thumbnail)
// Not one of my devices: show who exactly is asking, so it can be checked.
const peerFingerprint = computed(() =>
  shown.value && (peer.value?.trust ?? 'stranger') !== 'mine' ? fingerprint(shown.value.peerId) : '',
)
/** Another vendor's protocol: say which, and warn where it proves nothing about the sender. */
const via = computed(() => (shown.value?.protocol ? t(`protocol.${shown.value.protocol}`) : ''))

function respond(accept: boolean) {
  const id = app.currentIncoming.value?.id
  if (id) void app.respondIncoming(id, accept)
}
</script>

<template>
  <BottomSheet :open="open" :dismissible="false">
    <div v-if="shown" class="incoming" :key="shown.id">
      <div class="who">
        <DeviceShape :kind="peer?.kind ?? 'unknown'" :trust="peer?.trust ?? 'stranger'" tone="warn" wave :size="52" />
        <div class="who-text">
          <h2 class="ellipsis">{{ t('incoming.title', { name: sender }) }}</h2>
          <p class="muted">
            {{ isText ? t('incoming.text') : t('incoming.summary', items.length) }}<template v-if="!isText"> · {{ formatBytes(total) }}</template><template v-if="via"> · {{ t('incoming.via', { protocol: via }) }}</template>
          </p>
          <p v-if="peerFingerprint" class="fp faint" :title="t('incoming.fingerprintHint')">
            {{ t('incoming.fingerprint', { fp: peerFingerprint }) }}
          </p>
        </div>
      </div>

      <p v-if="shown.identityChanged" class="warn strong" role="alert">{{ t('incoming.identityChanged', { name: sender }) }}</p>
      <p v-else-if="shown.unverified" class="warn">{{ t('incoming.unverified') }}</p>
      <div v-if="shown.verificationCode" class="code">
        <span class="faint">{{ t('incoming.compareCode') }}</span>
        <strong>{{ shown.verificationCode }}</strong>
      </div>

      <div v-if="hasThumb" class="preview"><img :src="shown.thumbnail" alt="" /></div>

      <ul class="list rows">
        <li v-for="(it, i) in visibleItems" :key="i">
          <Icon :name="it.kind" :size="16" />
          <span class="nm" :class="isText ? 'text' : 'ellipsis'">{{ it.kind === 'text' ? it.text ?? it.name : it.name }}</span>
          <span class="faint sz">{{ it.kind === 'text' ? '' : formatBytes(it.size) }}</span>
        </li>
        <li v-if="items.length > visibleItems.length" class="faint more">
          {{ t('incoming.more', { count: items.length - visibleItems.length }) }}
        </li>
      </ul>

      <div class="buttons">
        <button class="btn" @click="respond(false)">{{ t('incoming.decline') }}</button>
        <button class="btn primary" @click="respond(true)"><Icon name="arrow-down" :size="16" />{{ t('incoming.accept') }}</button>
      </div>
      <p v-if="app.incomingBacklog.value" class="queue faint">
        {{ t('incoming.queue', app.incomingBacklog.value) }}
      </p>
    </div>
  </BottomSheet>
</template>

<style scoped>
.incoming {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.who {
  display: flex;
  align-items: center;
  gap: 14px;
  min-width: 0;
}
.fp {
  margin-top: 2px;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
  letter-spacing: 0.04em;
}
.who-text {
  min-width: 0;
}
.who h2 {
  font-size: 16px;
  font-weight: 600;
}
.who p {
  font-size: 12.5px;
}
.warn {
  margin: 0;
  padding: 8px 12px;
  border-radius: var(--r-l);
  border: var(--stroke) solid var(--warn, var(--line));
  font-size: 12.5px;
  color: var(--ink-2);
}
.warn.strong {
  color: var(--bad, var(--ink));
  border-color: var(--bad, var(--line));
  font-weight: 600;
}
.code {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  font-size: 12.5px;
}
.code strong {
  font-size: 20px;
  letter-spacing: 0.12em;
  font-variant-numeric: tabular-nums;
}
.preview {
  border-radius: var(--r-l);
  overflow: hidden;
  border: var(--stroke) solid var(--line);
  background: var(--panel);
  max-height: 180px;
  display: grid;
  place-items: center;
}
.preview img {
  display: block;
  max-width: 100%;
  max-height: 180px;
  object-fit: contain;
}
.list {
  list-style: none;
  margin: 0;
  padding: 0 12px;
  border-radius: var(--r-l);
  border: var(--stroke) solid var(--line);
  background: var(--card);
}
.list li {
  display: flex;
  align-items: center;
  gap: 10px;
  min-height: 38px;
  padding: 8px 0;
  font-size: 13px;
  color: var(--ink-2);
}
.nm {
  flex: 1;
  min-width: 0;
  color: var(--ink);
}
.nm.text {
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 7.5em;
  overflow: hidden;
}
.sz {
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.more {
  font-size: 12px;
}
/* Accepting is the likely answer: it gets two thirds. */
.buttons {
  display: grid;
  grid-template-columns: 1fr 2fr;
  gap: 8px;
}
.buttons .btn {
  min-height: 42px;
}
.queue {
  text-align: center;
  font-size: 12px;
}
</style>
