<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { VisibilityMode } from '../backend'
import { useApp } from '../stores/app'
import Icon, { type IconName } from './Icon.vue'

/**
 * Who can send to me, as three shapes from closed to open: a dot (off), a half circle (my
 * devices), an open ring (everyone). `labels` adds the words (settings page); without them the
 * meaning is in the tooltip and the accessible name.
 */
defineProps<{ labels?: boolean }>()

const app = useApp()
const { t } = useI18n()

const options: { mode: VisibilityMode; icon: IconName }[] = [
  { mode: 'off', icon: 'off' },
  { mode: 'mine', icon: 'person' },
  { mode: 'everyone', icon: 'everyone' },
]
const mode = computed(() => app.visibility.value.mode)
const index = computed(() => Math.max(0, options.findIndex((o) => o.mode === mode.value)))
</script>

<template>
  <div role="radiogroup" class="seg" :class="{ labels }" :aria-label="t('vis.title')">
    <span class="thumb" :class="`m-${mode}`" :style="{ transform: `translateX(${index * 100}%)` }" />
    <button
      v-for="o in options"
      :key="o.mode"
      role="radio"
      class="opt"
      :class="{ on: mode === o.mode }"
      :aria-checked="mode === o.mode"
      :aria-label="`${t(`vis.${o.mode}`)}: ${t(`vis.${o.mode}Desc`)}`"
      :title="labels ? t(`vis.${o.mode}Desc`) : `${t(`vis.${o.mode}`)} · ${t(`vis.${o.mode}Desc`)}`"
      @click="app.setVisibility(o.mode)"
    >
      <Icon :name="o.icon" :size="16" />
      <span v-if="labels" class="lb">{{ t(`vis.${o.mode}`) }}</span>
    </button>
  </div>
</template>

<style scoped>
.seg {
  position: relative;
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  border: var(--stroke) solid var(--line-strong);
  border-radius: var(--r-m);
  background: var(--card);
  overflow: hidden;
  flex: none;
}
.thumb {
  position: absolute;
  top: 0;
  bottom: 0;
  left: 0;
  width: calc(100% / 3);
  background: var(--acc);
  transition: transform 0.25s var(--ease), background 0.2s;
}
/* "Off" is not an achievement: the selected thumb goes neutral. */
.thumb.m-off {
  background: var(--ink-2);
}
.opt {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  height: 32px;
  min-width: 36px;
  color: var(--ink-3);
  transition: color 0.2s;
}
.opt:hover:not(.on) {
  color: var(--ink);
}
.opt.on {
  color: var(--acc-fg);
}
.seg:has(.m-off) .opt.on {
  color: var(--bg);
}
.labels .opt {
  padding: 0 10px;
  font-size: 12.5px;
  font-weight: 500;
}
html[data-platform='android'] .opt {
  height: 38px;
  min-width: 44px;
}
.lb {
  white-space: nowrap;
}
</style>
