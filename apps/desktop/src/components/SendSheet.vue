<script setup lang="ts">
import { ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Device } from '../backend'
import { useApp } from '../stores/app'
import BottomSheet from './BottomSheet.vue'
import DeviceShape from './DeviceShape.vue'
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
    <div class="target" v-if="device ?? lastDevice">
      <DeviceShape :kind="(device ?? lastDevice)!.kind" :trust="(device ?? lastDevice)!.trust" :size="44" />
      <span class="faint small">{{ t(`trust.${(device ?? lastDevice)!.trust}`) }}</span>
    </div>

    <div class="actions" :class="{ single: app.isMobile.value }">
      <button class="act" @click="pickFiles">
        <Icon name="file" :size="22" />
        <span>{{ t('send.files') }}</span>
      </button>
      <!-- The Android and iOS document pickers hand out files, not folder paths. -->
      <button v-if="!app.isMobile.value" class="act" @click="pickFolder">
        <Icon name="folder" :size="22" />
        <span>{{ t('send.folder') }}</span>
      </button>
    </div>

    <div class="text-box">
      <textarea
        v-model="text"
        class="text"
        rows="3"
        :aria-label="t('send.text')"
        :placeholder="t('send.textPlaceholder')"
        @keydown.ctrl.enter.prevent="sendText"
        @keydown.meta.enter.prevent="sendText"
      />
      <button class="btn primary send" :disabled="!text.trim()" :aria-label="t('send.sendText')" @click="sendText">
        <Icon name="send" :size="16" />{{ t('send.sendText') }}
      </button>
    </div>
  </BottomSheet>
</template>

<style scoped>
.target {
  display: flex;
  align-items: center;
  gap: 10px;
  margin: -4px 0 14px;
}
.small {
  font-size: 12px;
}
.actions {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
  margin-bottom: 10px;
}
.actions.single {
  grid-template-columns: 1fr;
}
.act {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  justify-content: space-between;
  gap: 18px;
  padding: 14px;
  min-height: 88px;
  border-radius: var(--r-l);
  border: var(--stroke) solid var(--line-strong);
  background: var(--card);
  font-weight: 600;
  font-size: 13px;
  text-align: left;
  transition: border-color 0.15s, background 0.15s, transform 0.1s;
}
.act:hover {
  border-color: var(--acc);
  background: var(--acc-soft);
}
.act:active {
  transform: scale(0.98);
}
.act :deep(.icon) {
  color: var(--acc);
}
.text-box {
  position: relative;
  border-radius: var(--r-l);
  border: var(--stroke) solid var(--line-strong);
  background: var(--card);
  transition: border-color 0.15s, box-shadow 0.15s;
}
.text-box:focus-within {
  border-color: var(--acc);
  box-shadow: 0 0 0 3px var(--acc-soft);
}
.text {
  display: block;
  width: 100%;
  resize: none;
  border: 0;
  outline: none;
  background: transparent;
  padding: 12px 12px 4px;
  min-height: 84px;
  line-height: 1.5;
}
.text::placeholder {
  color: var(--ink-3);
}
.send {
  display: flex;
  margin: 0 8px 8px auto;
  min-height: 32px;
  padding: 0 12px;
}
</style>
