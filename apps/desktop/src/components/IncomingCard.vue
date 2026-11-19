<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Transfer } from '../backend'
import { useApp } from '../stores/app'
import { formatBytes, hueFor } from '../utils/format'
import BottomSheet from './BottomSheet.vue'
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
const mainIcon = computed(() => {
  const first = items.value[0]
  if (!first) return 'file'
  return first.kind
})

function respond(accept: boolean) {
  const id = app.currentIncoming.value?.id
  if (id) void app.respondIncoming(id, accept)
}
</script>

<template>
  <BottomSheet :open="open" :dismissible="false">
    <div v-if="shown" class="incoming" :key="shown.id">
      <div class="who">
        <span class="disc" :style="{ '--h': hueFor(sender) }">
          <Icon :name="peer?.kind ?? 'windows'" :size="26" />
        </span>
        <div class="who-text">
          <h2>{{ isText ? t('incoming.textTitle', { name: sender }) : t('incoming.title', { name: sender }) }}</h2>
          <p class="muted">
            {{ t('incoming.summary', items.length) }} · {{ formatBytes(total) }}
          </p>
        </div>
      </div>

      <div class="preview" :class="{ thumb: hasThumb }">
        <img v-if="hasThumb" :src="shown.thumbnail" alt="" />
        <span v-else class="placeholder"><Icon :name="mainIcon" :size="34" /></span>
      </div>

      <ul class="list">
        <li v-for="(it, i) in visibleItems" :key="i">
          <Icon :name="it.kind" :size="16" />
          <span class="ellipsis nm">{{ it.name }}</span>
          <span class="muted sz">{{ it.kind === 'text' ? '' : formatBytes(it.size) }}</span>
        </li>
        <li v-if="items.length > visibleItems.length" class="muted more">
          {{ t('incoming.more', { count: items.length - visibleItems.length }) }}
        </li>
      </ul>

      <div class="buttons">
        <button class="btn" @click="respond(false)">{{ t('incoming.decline') }}</button>
        <button class="btn primary" @click="respond(true)">{{ t('incoming.accept') }}</button>
      </div>
      <p v-if="app.incomingBacklog.value" class="queue muted">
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
  animation: rise 0.25s ease;
}
.who {
  display: flex;
  gap: 12px;
  align-items: center;
}
.who-text {
  min-width: 0;
}
.who-text h2 {
  font-size: 16px;
  line-height: 1.3;
}
.who-text p {
  font-size: 13px;
}
.disc {
  flex: none;
  width: 52px;
  height: 52px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  color: #fff;
  background: linear-gradient(145deg, hsl(var(--h) 72% 62%), hsl(calc(var(--h) + 38) 68% 46%));
}
.preview {
  height: 120px;
  border-radius: 14px;
  background: var(--surface-2);
  display: grid;
  place-items: center;
  overflow: hidden;
  color: var(--text-2);
}
.preview.thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}
.list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.list li {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.nm {
  flex: 1;
  min-width: 0;
}
.sz {
  font-size: 12px;
  flex: none;
}
.more {
  font-size: 12px;
  padding-left: 24px;
}
.buttons {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}
.buttons .btn {
  min-height: 44px;
}
.queue {
  text-align: center;
  font-size: 12px;
  margin-top: -4px;
}
@keyframes rise {
  from { opacity: 0; transform: translateY(6px); }
}
</style>
