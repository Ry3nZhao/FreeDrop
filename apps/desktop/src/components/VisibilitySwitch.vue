<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { EVERYONE_DURATION_MS, type VisibilityMode } from '../backend'
import { useApp } from '../stores/app'
import { formatCountdown } from '../utils/format'
import Icon, { type IconName } from './Icon.vue'

const app = useApp()
const { t } = useI18n()

const options: { mode: VisibilityMode; icon: IconName }[] = [
  { mode: 'off', icon: 'off' },
  { mode: 'mine', icon: 'person' },
  { mode: 'everyone', icon: 'everyone' },
]

const mode = computed(() => app.visibility.value.mode)
const index = computed(() => options.findIndex((o) => o.mode === mode.value))
const remaining = computed(() => {
  const exp = app.visibility.value.expiresAt
  return exp ? Math.max(0, exp - app.now.value) : 0
})
const fraction = computed(() => Math.min(1, remaining.value / EVERYONE_DURATION_MS))
const description = computed(() => t(`vis.${mode.value}Desc`))
</script>

<template>
  <section class="vis card" :class="`mode-${mode}`" :aria-label="t('vis.title')">
    <div role="radiogroup" class="seg" :aria-label="t('vis.title')">
      <span class="thumb" :style="{ transform: `translateX(${index * 100}%)` }" />
      <button
        v-for="o in options"
        :key="o.mode"
        role="radio"
        class="opt"
        :class="{ on: mode === o.mode }"
        :aria-checked="mode === o.mode"
        @click="app.setVisibility(o.mode)"
      >
        <Icon :name="o.icon" :size="18" />
        <span>{{ t(`vis.${o.mode}`) }}</span>
      </button>
    </div>

    <p class="desc">{{ description }}</p>

    <Transition name="slide">
      <div v-if="mode === 'everyone'" class="countdown" role="timer">
        <div class="cd-row">
          <span class="time">{{ formatCountdown(remaining) }}</span>
          <span class="muted">{{ t('vis.countdown') }}</span>
        </div>
        <div class="bar"><span :style="{ width: `${fraction * 100}%` }" /></div>
      </div>
    </Transition>
  </section>
</template>

<style scoped>
.vis {
  padding: 10px 10px 12px;
  box-shadow: 0 -4px 20px rgba(15, 20, 40, 0.05);
}
.seg {
  position: relative;
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  background: var(--surface-2);
  border-radius: 12px;
  padding: 3px;
}
.thumb {
  position: absolute;
  top: 3px;
  bottom: 3px;
  left: 3px;
  width: calc((100% - 6px) / 3);
  border-radius: 9px;
  background: var(--surface);
  box-shadow: 0 1px 4px rgba(15, 20, 40, 0.18);
  transition: transform 0.25s cubic-bezier(0.3, 0.9, 0.3, 1);
}
.mode-everyone .thumb {
  background: var(--accent);
}
.mode-off .thumb {
  background: var(--surface);
}
.opt {
  position: relative;
  z-index: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
  padding: 7px 4px 6px;
  font-size: 12px;
  font-weight: 600;
  color: var(--text-2);
  border-radius: 9px;
  min-width: 0;
  transition: color 0.2s;
}
.opt span {
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.opt.on {
  color: var(--text);
}
.mode-everyone .opt.on {
  color: var(--accent-text);
}
.desc {
  margin: 9px 4px 0;
  font-size: 12.5px;
  color: var(--text-2);
  text-align: center;
}
.countdown {
  margin: 9px 4px 0;
  overflow: hidden;
}
.cd-row {
  display: flex;
  align-items: baseline;
  justify-content: center;
  gap: 8px;
  font-size: 12.5px;
}
.time {
  font-variant-numeric: tabular-nums;
  font-weight: 700;
  font-size: 17px;
  color: var(--accent);
}
.bar {
  margin-top: 6px;
  height: 4px;
  border-radius: 2px;
  background: var(--surface-2);
  overflow: hidden;
}
.bar span {
  display: block;
  height: 100%;
  background: var(--accent);
  border-radius: 2px;
  transition: width 0.25s linear;
}
.slide-enter-active,
.slide-leave-active {
  transition: max-height 0.25s ease, opacity 0.2s ease, margin 0.25s ease;
  max-height: 60px;
}
.slide-enter-from,
.slide-leave-to {
  max-height: 0;
  opacity: 0;
  margin-top: 0;
}
</style>
