<script setup lang="ts">
import { onBeforeUnmount, onMounted, watch } from 'vue'
import { pushBack } from '../platform/back'

// Boolean props default to false when absent in Vue, so the default must be explicit.
const props = withDefaults(defineProps<{ open: boolean; title?: string; dismissible?: boolean }>(), { dismissible: true })
const emit = defineEmits<{ (e: 'close'): void }>()

function onKey(e: KeyboardEvent) {
  if (e.key === 'Escape' && props.open && props.dismissible) emit('close')
}
onMounted(() => window.addEventListener('keydown', onKey))

// Android "back" closes the sheet (a no-op registration on other platforms).
let releaseBack: (() => void) | null = null
function armBack() {
  releaseBack = pushBack(() => {
    if (props.dismissible) emit('close')
    else armBack() // stays open: keep swallowing "back"
  })
}
watch(
  () => props.open,
  (open) => {
    if (open) armBack()
    else {
      releaseBack?.()
      releaseBack = null
    }
  },
  { immediate: true },
)
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKey)
  releaseBack?.()
})
</script>

<template>
  <Teleport to="body">
    <Transition name="sheet">
      <div v-if="open" class="overlay" @mousedown.self="dismissible && emit('close')">
        <div class="sheet" role="dialog" aria-modal="true" :aria-label="title">
          <div class="grab" aria-hidden="true" />
          <h2 v-if="title" class="title">{{ title }}</h2>
          <slot />
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.overlay {
  position: fixed;
  inset: 0;
  z-index: 50;
  display: flex;
  align-items: flex-end;
  justify-content: center;
  background: var(--backdrop);
  backdrop-filter: blur(3px);
  /* Android: keep the sheet above the on-screen keyboard and inside the display cutout. */
  padding: 0 var(--safe-right) var(--keyboard, 0px) var(--safe-left);
}
.sheet {
  width: min(100%, 460px);
  max-height: 92%;
  overflow-y: auto;
  background: var(--surface);
  border-radius: 22px 22px 0 0;
  padding: 8px 18px calc(18px + var(--safe-bottom));
  box-shadow: var(--shadow);
}
@media (min-width: 560px) {
  .overlay {
    align-items: center;
  }
  .sheet {
    border-radius: 22px;
    padding-bottom: 18px;
  }
}
.grab {
  width: 38px;
  height: 4px;
  border-radius: 2px;
  background: var(--border);
  margin: 2px auto 10px;
}
.title {
  font-size: 17px;
  text-align: center;
  margin-bottom: 14px;
}
.sheet-enter-active,
.sheet-leave-active {
  transition: opacity 0.2s ease;
}
.sheet-enter-active .sheet,
.sheet-leave-active .sheet {
  transition: transform 0.28s cubic-bezier(0.25, 1, 0.4, 1);
}
.sheet-enter-from,
.sheet-leave-to {
  opacity: 0;
}
.sheet-enter-from .sheet,
.sheet-leave-to .sheet {
  transform: translateY(40px);
}
</style>
