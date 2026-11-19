<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Device, Transfer } from '../backend'
import { hueFor } from '../utils/format'
import Icon from './Icon.vue'

const props = defineProps<{
  device: Device
  /** the transfer decorating this avatar, if any */
  transfer?: Transfer
  /** a file drag is hovering over this avatar */
  dropTarget?: boolean
  /** a file drag is in progress anywhere */
  dragging?: boolean
}>()
const emit = defineEmits<{ (e: 'activate'): void; (e: 'cancel', transferId: string): void }>()
const { t } = useI18n()

const RING_R = 44
const RING_C = 2 * Math.PI * RING_R

const hue = computed(() => hueFor(props.device.name))
const state = computed(() => props.transfer?.state)
const percent = computed(() => {
  const tr = props.transfer
  if (!tr || tr.bytesTotal <= 0) return 0
  return Math.min(100, Math.floor((tr.bytesDone / tr.bytesTotal) * 100))
})
const active = computed(() => state.value === 'waiting' || state.value === 'transferring')

const caption = computed(() => {
  const tr = props.transfer
  if (props.dropTarget) return t('nearby.dropHere')
  if (tr) {
    switch (tr.state) {
      case 'waiting': return t('status.waiting')
      case 'transferring': return t(tr.direction === 'send' ? 'status.sending' : 'status.receiving', { percent: percent.value })
      case 'done': return t('status.done')
      case 'declined': return t('status.declined')
      case 'cancelled': return t('status.cancelled')
      case 'failed': return t('status.failed')
    }
  }
  return t(`kind.${props.device.kind}`)
})

const captionTone = computed(() => {
  if (props.dropTarget) return 'accent'
  if (state.value === 'done') return 'success'
  if (state.value === 'declined' || state.value === 'failed') return 'danger'
  return ''
})

const dashOffset = computed(() => {
  if (state.value === 'transferring') return RING_C * (1 - percent.value / 100)
  return 0
})
</script>

<template>
  <div
    class="avatar"
    :class="{ 'drop-target': dropTarget, dragging, busy: active }"
    :data-device-id="device.id"
  >
    <div class="disc-wrap">
      <button
        class="disc"
        :style="{ '--h': hue }"
        :aria-label="device.name"
        @click="emit('activate')"
      >
        <Icon :name="device.kind" :size="32" />
      </button>

      <!-- progress ring / waiting spinner / terminal state ring -->
      <svg class="ring" viewBox="0 0 100 100" aria-hidden="true">
        <circle class="ring-track" cx="50" cy="50" :r="RING_R" />
        <circle
          v-if="state === 'waiting'"
          class="ring-wait"
          cx="50"
          cy="50"
          :r="RING_R"
          :stroke-dasharray="`${RING_C * 0.28} ${RING_C}`"
        />
        <circle
          v-else-if="state"
          class="ring-value"
          :class="state"
          cx="50"
          cy="50"
          :r="RING_R"
          :stroke-dasharray="RING_C"
          :stroke-dashoffset="dashOffset"
          transform="rotate(-90 50 50)"
        />
      </svg>

      <Transition name="pop">
        <span v-if="state === 'done'" class="badge success"><Icon name="check" :size="13" /></span>
        <span v-else-if="state === 'declined' || state === 'cancelled'" class="badge danger"><Icon name="x" :size="13" /></span>
        <span v-else-if="state === 'failed'" class="badge danger"><Icon name="alert" :size="13" /></span>
        <button
          v-else-if="active && transfer"
          class="badge cancel"
          :title="t('status.cancel')"
          :aria-label="t('status.cancel')"
          @click.stop="emit('cancel', transfer.id)"
        >
          <Icon name="x" :size="13" />
        </button>
      </Transition>

    </div>

    <div class="name ellipsis" :title="device.name">{{ device.name }}</div>
    <div class="caption ellipsis" :class="captionTone">{{ caption }}</div>
  </div>
</template>

<style scoped>
.avatar {
  --size: 76px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
  min-width: 0;
  padding: 6px 2px;
  border-radius: 16px;
  transition: transform 0.18s ease, background 0.18s ease;
}
.avatar.drop-target {
  transform: scale(1.07);
  background: var(--accent-soft);
}
.avatar.dragging:not(.drop-target) .disc {
  animation: wobble 1.2s ease-in-out infinite;
}

.disc-wrap {
  position: relative;
  width: var(--size);
  height: var(--size);
}
.disc {
  width: 100%;
  height: 100%;
  border-radius: 50%;
  display: grid;
  place-items: center;
  color: #fff;
  background: linear-gradient(145deg, hsl(var(--h) 72% 62%), hsl(calc(var(--h) + 38) 68% 46%));
  box-shadow: 0 4px 14px hsl(var(--h) 60% 40% / 0.35), inset 0 1px 0 rgba(255, 255, 255, 0.3);
  transition: transform 0.15s ease;
}
.disc:hover {
  transform: scale(1.04);
}
.disc:active {
  transform: scale(0.97);
}

.ring {
  position: absolute;
  inset: -6px;
  width: calc(100% + 12px);
  height: calc(100% + 12px);
  pointer-events: none;
}
.ring circle {
  fill: none;
  stroke-width: 3.5;
  stroke-linecap: round;
}
.ring-track {
  stroke: transparent;
}
.avatar.busy .ring-track,
.avatar:has(.ring-value) .ring-track {
  stroke: var(--surface-2);
}
.ring-wait {
  stroke: var(--accent);
  transform-origin: 50px 50px;
  animation: spin 1.1s linear infinite;
}
.ring-value {
  stroke: var(--accent);
  transition: stroke-dashoffset 0.15s linear, stroke 0.2s;
}
.ring-value.done {
  stroke: var(--success);
}
.ring-value.declined,
.ring-value.failed,
.ring-value.cancelled {
  stroke: var(--danger);
}

.badge {
  position: absolute;
  right: -3px;
  top: -3px;
  width: 22px;
  height: 22px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  color: #fff;
  border: 2px solid var(--bg);
}
.badge.success {
  background: var(--success);
}
.badge.danger {
  background: var(--danger);
}
.badge.cancel {
  background: var(--text-2);
}
.badge.cancel:hover {
  background: var(--danger);
}

.name {
  max-width: 100%;
  margin-top: 8px;
  font-weight: 600;
  font-size: 13px;
}
.caption {
  max-width: 100%;
  font-size: 11.5px;
  color: var(--text-2);
}
.caption.success {
  color: var(--success);
}
.caption.danger {
  color: var(--danger);
}
.caption.accent {
  color: var(--accent);
  font-weight: 600;
}

.pop-enter-active,
.pop-leave-active {
  transition: transform 0.2s cubic-bezier(0.3, 1.6, 0.5, 1), opacity 0.15s;
}
.pop-enter-from,
.pop-leave-to {
  transform: scale(0.3);
  opacity: 0;
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
@keyframes wobble {
  0%, 100% { transform: translateY(0); }
  50% { transform: translateY(-2px); }
}
</style>
