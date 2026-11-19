<script setup lang="ts">
import { ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { LanguageSetting } from '../backend'
import Toggle from '../components/Toggle.vue'
import Icon from '../components/Icon.vue'
import { useApp } from '../stores/app'

const app = useApp()
const { t } = useI18n()

const name = ref(app.settings.value?.deviceName ?? '')
watch(() => app.settings.value?.deviceName, (v) => (name.value = v ?? ''))

function commitName() {
  const v = name.value.trim()
  if (!v) {
    name.value = app.settings.value?.deviceName ?? ''
    return
  }
  if (v !== app.settings.value?.deviceName) {
    // On failure the toast explains and the field falls back to the stored name.
    void app.updateSettings({ deviceName: v }).then(() => (name.value = app.settings.value?.deviceName ?? v))
  }
}

async function changeDir() {
  const dir = await app.backend.pickFolder()
  if (dir) await app.updateSettings({ downloadDir: dir })
}

const version = '0.1.0'
</script>

<template>
  <div v-if="app.settings.value" class="page">
    <h1 class="page-title">{{ t('settings.title') }}</h1>

    <section class="card group">
      <div class="item col">
        <label for="dn" class="label">{{ t('settings.deviceName') }}</label>
        <input
          id="dn"
          v-model="name"
          class="field"
          maxlength="40"
          @blur="commitName"
          @keydown.enter="($event.target as HTMLInputElement).blur()"
        />
        <span class="muted hint">{{ t('settings.deviceNameHint') }}</span>
      </div>

      <div class="item">
        <div class="grow">
          <span class="label">{{ t('settings.downloadDir') }}</span>
          <span class="muted hint ellipsis path" :title="app.settings.value.downloadDir">{{ app.settings.value.downloadDir }}</span>
        </div>
        <button class="btn" @click="changeDir"><Icon name="folder" :size="16" />{{ t('settings.change') }}</button>
      </div>
    </section>

    <section class="card group">
      <div class="item">
        <div class="grow">
          <span class="label">{{ t('settings.clipboard') }}</span>
          <span class="muted hint">{{ t('settings.clipboardHint') }}</span>
        </div>
        <Toggle
          :model-value="app.settings.value.clipboardSync"
          :label="t('settings.clipboard')"
          @update:model-value="app.updateSettings({ clipboardSync: $event })"
        />
      </div>
      <div class="item">
        <div class="grow">
          <span class="label">{{ t('settings.autostart') }}</span>
          <span class="muted hint">{{ t('settings.autostartHint') }}</span>
        </div>
        <Toggle
          :model-value="app.settings.value.autostart"
          :label="t('settings.autostart')"
          @update:model-value="app.updateSettings({ autostart: $event })"
        />
      </div>
    </section>

    <section class="card group">
      <div class="item">
        <label for="lang" class="label grow">{{ t('settings.language') }}</label>
        <select
          id="lang"
          class="field select"
          :value="app.settings.value.language"
          @change="app.updateSettings({ language: ($event.target as HTMLSelectElement).value as LanguageSetting })"
        >
          <option value="auto">{{ t('settings.langAuto') }}</option>
          <option value="zh-CN">简体中文</option>
          <option value="en">English</option>
        </select>
      </div>
      <div class="item">
        <span class="label grow">{{ t('settings.appearance') }}</span>
        <span class="muted">{{ t('settings.themeFollow') }}</span>
      </div>
    </section>

    <p class="about muted">
      FreeDrop · {{ t('settings.version', { version }) }}<br />
      {{ app.backend.kind === 'mock' ? t('settings.backendMock') : t('settings.backendTauri') }}
    </p>
  </div>
</template>

<style scoped>
.page {
  height: 100%;
  overflow-y: auto;
  padding: calc(14px + var(--safe-top)) 14px 14px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.page-title {
  font-size: 20px;
  margin: 0 4px;
}
.group {
  overflow: hidden;
}
.item {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 12px 14px;
}
.item + .item {
  border-top: 1px solid var(--border);
}
.item.col {
  flex-direction: column;
  align-items: stretch;
  gap: 6px;
}
.grow {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.label {
  font-weight: 600;
}
.hint {
  font-size: 12.5px;
}
.path {
  max-width: 100%;
}
.field {
  font: inherit;
  color: var(--text);
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 8px 10px;
}
.select {
  min-width: 140px;
}
.about {
  text-align: center;
  font-size: 12px;
  padding: 6px 0 2px;
}
</style>
