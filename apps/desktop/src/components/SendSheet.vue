<script setup lang="ts">
import { ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Device } from '../backend'
import { useApp } from '../stores/app'
import BottomSheet from './BottomSheet.vue'
import Icon from './Icon.vue'

const props = defineProps<{ device: Device | null }>()
const emit = defineEmits<{ (e: 'close'): void }>()
const app = useApp()
const { t } = useI18n()

const text = ref('')
const lastDevice = ref<Device | null>(null)
watch(
  () => props.device,
  (d) => {
    if (d) {
      lastDevice.value = d
      text.value = ''
    }
  },
)

async function pickFiles() {
  const d = props.device
  if (!d) return
  const paths = await app.backend.pickFiles()
  if (paths.length) {
    emit('close')
    await app.sendFiles(d.id, paths)
  }
}

async function pickFolder() {
  const d = props.device
  if (!d) return
  const path = await app.backend.pickFolder()
  if (path) {
    emit('close')
    await app.sendFiles(d.id, [path])
  }
}

async function sendText() {
  const d = props.device
  const value = text.value.trim()
  if (!d || !value) return
  emit('close')
  await app.sendText(d.id, value)
}
</script>

<template>
  <BottomSheet :open="!!device" :title="t('send.title', { name: (device ?? lastDevice)?.name ?? '' })" @close="emit('close')">
    <div class="actions" :class="{ single: app.isAndroid.value }">
      <button class="act" @click="pickFiles">
        <span class="ico"><Icon name="file" :size="22" /></span>
        <span>{{ t('send.files') }}</span>
      </button>
      <!-- Android's document picker hands out files, not folder paths. -->
      <button v-if="!app.isAndroid.value" class="act" @click="pickFolder">
        <span class="ico"><Icon name="folder" :size="22" /></span>
        <span>{{ t('send.folder') }}</span>
      </button>
    </div>

    <label class="text-label muted">{{ t('send.text') }}</label>
    <textarea
      v-model="text"
      class="text"
      rows="3"
      :placeholder="t('send.textPlaceholder')"
      @keydown.ctrl.enter.prevent="sendText"
    />
    <div class="row">
      <button class="btn" @click="emit('close')">{{ t('send.cancel') }}</button>
      <button class="btn primary" :disabled="!text.trim()" @click="sendText">
        <Icon name="send" :size="16" />{{ t('send.sendText') }}
      </button>
    </div>
  </BottomSheet>
</template>

<style scoped>
.actions {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
  margin-bottom: 16px;
}
.actions.single {
  grid-template-columns: 1fr;
}
.act {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  padding: 16px 8px;
  border-radius: 14px;
  background: var(--surface-2);
  font-weight: 600;
  transition: background 0.15s, transform 0.1s;
}
.act:hover {
  background: var(--accent-soft);
}
.act:active {
  transform: scale(0.98);
}
.ico {
  width: 44px;
  height: 44px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  background: var(--accent-soft);
  color: var(--accent);
}
.text-label {
  display: block;
  font-size: 12px;
  font-weight: 600;
  margin: 0 2px 6px;
}
.text {
  width: 100%;
  resize: none;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text);
  border-radius: 12px;
  padding: 10px 12px;
  font: inherit;
}
.row {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 12px;
}
</style>
