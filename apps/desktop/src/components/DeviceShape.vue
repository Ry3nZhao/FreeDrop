<script setup lang="ts">
import { computed } from 'vue'
import type { DeviceKind, Trust } from '../backend'
import Icon from './Icon.vue'

/**
 * A device drawn as a shape that says how it relates to you — circle: one of my devices,
 * rounded square: a device I know, triangle: a stranger — filled from the bottom with a colour
 * block that says how far a transfer got. The part of the icon under the block turns to the
 * block's foreground colour, so the icon stays readable at any level.
 */
const props = withDefaults(
  defineProps<{
    kind: DeviceKind
    trust: Trust
    /** 0..1, how high the colour block stands */
    level?: number
    /** colour of the block */
    tone?: 'acc' | 'warn' | 'bad'
    /** the block rises and falls on its own (waiting for someone) */
    wave?: boolean
    /** the block is hatched instead of solid (stopped part-way) */
    hatched?: boolean
    /** accent outline: a drag is over it */
    highlight?: boolean
    /** dimmed: offline */
    dim?: boolean
    size?: number
  }>(),
  { level: 0, tone: 'acc', size: 72 },
)

const shape = computed(() => (props.trust === 'mine' ? 'circle' : props.trust === 'known' ? 'square' : 'triangle'))
const iconSize = computed(() => Math.round(props.size * (shape.value === 'triangle' ? 0.3 : 0.38)))
const style = computed(() => ({
  '--size': `${props.size}px`,
  '--level': String(Math.max(0, Math.min(1, props.level))),
}))
</script>

<template>
  <span
    class="shape"
    :class="[shape, `tone-${tone}`, { wave, hatched, highlight, dim }]"
    :style="style"
    aria-hidden="true"
  >
    <span class="edge" />
    <span class="body">
      <span class="block" />
      <span class="ic ink"><Icon :name="kind" :size="iconSize" /></span>
      <span v-if="!hatched" class="ic lit"><Icon :name="kind" :size="iconSize" /></span>
    </span>
  </span>
</template>

<style scoped>
.shape {
  --fill: var(--acc);
  --fill-fg: var(--acc-fg);
  position: relative;
  display: block;
  flex: none;
  width: var(--size);
  height: var(--size);
  transition: opacity 0.2s, transform 0.2s var(--ease);
}
.tone-warn {
  --fill: var(--warn);
  --fill-fg: var(--warn-fg);
}
.tone-bad {
  --fill: var(--bad);
  --fill-fg: var(--bad-fg);
}
.dim {
  opacity: 0.45;
}

.edge,
.body {
  position: absolute;
}
.edge {
  inset: 0;
  background: var(--line-strong);
  transition: background 0.2s;
}
.body {
  inset: 1px;
  overflow: hidden;
  background: var(--card);
}
.highlight .edge {
  background: var(--acc);
}
.highlight .body {
  inset: 2px;
}

.circle .edge,
.circle .body {
  border-radius: 50%;
}
.square .edge {
  border-radius: calc(var(--size) * 0.2);
}
.square .body {
  border-radius: calc(var(--size) * 0.2 - 1px);
}
.triangle .edge {
  clip-path: polygon(50% 2%, 99% 94%, 1% 94%);
}
.triangle .body {
  inset: 0;
  clip-path: polygon(50% 5%, 96.5% 92.5%, 3.5% 92.5%);
}
.triangle.highlight .body {
  clip-path: polygon(50% 8%, 94% 91%, 6% 91%);
}

.block {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: calc(var(--level) * 100%);
  background: var(--fill);
  transition: height 0.3s var(--ease), background 0.2s;
}
.hatched .block {
  background: repeating-linear-gradient(135deg, var(--fill) 0 2px, transparent 2px 6px);
}

.ic {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
}
.triangle .ic {
  padding-top: 26%;
}
.ink {
  color: var(--ink);
}
.lit {
  color: var(--fill-fg);
  clip-path: inset(calc((1 - var(--level)) * 100%) 0 0 0);
  transition: clip-path 0.3s var(--ease);
}

/* Waiting: a low level that rises and falls. */
.wave .block {
  animation: wave-block 2.4s ease-in-out infinite;
}
.wave .lit {
  animation: wave-icon 2.4s ease-in-out infinite;
}
@keyframes wave-block {
  0%, 100% { height: 14%; }
  50% { height: 42%; }
}
@keyframes wave-icon {
  0%, 100% { clip-path: inset(86% 0 0 0); }
  50% { clip-path: inset(58% 0 0 0); }
}
</style>
