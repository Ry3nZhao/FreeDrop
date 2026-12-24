<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Device, Transfer } from '../backend'
import { isExternal } from '../backend'
import DeviceShape from './DeviceShape.vue'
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

const state = computed(() => props.transfer?.state)
const fraction = computed(() => {
  const tr = props.transfer
  if (!tr || tr.bytesTotal <= 0) return 0
  return Math.min(1, tr.bytesDone / tr.bytesTotal)
})
const percent = computed(() => Math.floor(fraction.value * 100))
const active = computed(() => state.value === 'waiting' || state.value === 'transferring')

/** How the shape fills: transferring rises with progress, done is full, failed keeps what arrived. */
const look = computed(() => {
  switch (state.value) {
    case 'transferring': return { level: fraction.value, tone: 'acc' as const }
    case 'waiting': return { level: 0, tone: 'warn' as const, wave: true }
    case 'done': return { level: 1, tone: 'acc' as const }
    case 'failed': return { level: Math.max(fraction.value, 0.35), tone: 'bad' as const, hatched: true }
    case 'declined':
    case 'cancelled': return { level: 0.35, tone: 'bad' as const, hatched: true }
    default: return { level: 0, tone: 'acc' as const }
  }
})

const caption = computed(() => {
  const tr = props.transfer
  if (props.dropTarget) return t('nearby.dropHere')
  if (tr) {
    switch (tr.state) {
      case 'waiting':
        return tr.verificationCode ? t('status.compareCode', { code: tr.verificationCode }) : t('status.waiting')
      case 'transferring': return `${percent.value}%`
      case 'done': return t(tr.direction === 'send' ? 'status.sent' : 'status.received')
      case 'declined': return t('status.declined')
      case 'cancelled': return t('status.cancelled')
      case 'failed': return tr.resumable ? t('status.resumable') : t('status.failed')
    }
  }
  // External devices say which protocol they are reached over instead of their platform.
  if (isExternal(props.device)) return t(`protocol.${props.device.protocol}`)
  return t(`kind.${props.device.kind}`)
})

const tone = computed(() => {
  if (props.dropTarget) return 'acc'
  switch (state.value) {
    case 'transferring':
    case 'done': return 'acc'
    case 'waiting': return 'warn'
    case 'failed':
    case 'declined':
    case 'cancelled': return 'bad'
    default: return ''
  }
})
</script>

<template>
  <div
    class="avatar"
    :class="{ 'drop-target': dropTarget, receded: dragging && !dropTarget }"
    :data-device-id="device.id"
  >
    <button class="hit" :aria-label="`${device.name} · ${caption}`" @click="emit('activate')">
      <DeviceShape
        :kind="device.kind"
        :trust="device.trust"
        :level="look.level"
        :tone="look.tone"
        :wave="look.wave"
        :hatched="look.hatched"
        :highlight="dropTarget"
      />
    </button>

    <Transition name="pop">
      <button
        v-if="active && transfer"
        class="cancel"
        :title="t('status.cancel')"
        :aria-label="t('status.cancel')"
        @click.stop="emit('cancel', transfer.id)"
      >
        <Icon name="x" :size="12" />
      </button>
    </Transition>

    <div class="name ellipsis" :title="device.name">{{ device.name }}</div>
    <div class="caption" :class="tone">
      <span v-if="transfer?.direct && active" class="direct-tag" :title="t('status.directHint')">
        <Icon name="direct" :size="10" />{{ t('status.direct') }}
      </span>
      <span class="ellipsis">{{ caption }}</span>
    </div>
  </div>
</template>

<style scoped>
.avatar {
  position: relative;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
  min-width: 0;
  padding: 6px 2px;
  transition: transform 0.2s var(--ease), opacity 0.2s;
}
.avatar.receded {
  opacity: 0.35;
  transform: scale(0.94);
}
.avatar.drop-target {
  transform: scale(1.08);
}
.hit {
  border-radius: 50%;
  transition: transform 0.15s var(--ease);
}
.hit:hover {
  transform: scale(1.04);
}
.hit:active {
  transform: scale(0.97);
}
.cancel {
  position: absolute;
  top: 4px;
  left: calc(50% + 22px);
  width: 22px;
  height: 22px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  background: var(--card);
  color: var(--ink-2);
  border: var(--stroke) solid var(--line-strong);
  transition: color 0.15s, border-color 0.15s;
}
.cancel:hover {
  color: var(--bad);
  border-color: var(--bad);
}
.name {
  max-width: 100%;
  margin-top: 8px;
  font-weight: 600;
  font-size: 12.5px;
}
.caption {
  max-width: 100%;
  display: flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  color: var(--ink-3);
  font-variant-numeric: tabular-nums;
}
.caption.acc {
  color: var(--acc);
}
.caption.warn {
  color: var(--warn);
}
.caption.bad {
  color: var(--bad);
}
.pop-enter-active,
.pop-leave-active {
  transition: transform 0.2s var(--ease-pop), opacity 0.15s;
}
.pop-enter-from,
.pop-leave-to {
  transform: scale(0.3);
  opacity: 0;
}
</style>
