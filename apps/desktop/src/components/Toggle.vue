<script setup lang="ts">
defineProps<{ modelValue: boolean; label?: string }>()
const emit = defineEmits<{ (e: 'update:modelValue', v: boolean): void }>()
</script>

<template>
  <button
    class="toggle"
    :class="{ on: modelValue }"
    role="switch"
    :aria-checked="modelValue"
    :aria-label="label"
    @click="emit('update:modelValue', !modelValue)"
  >
    <span class="knob" />
  </button>
</template>

<style scoped>
.toggle {
  flex: none;
  width: 40px;
  height: 24px;
  border-radius: 12px;
  background: var(--panel);
  border: var(--stroke) solid var(--line-strong);
  position: relative;
  transition: background 0.2s, border-color 0.2s;
}
.toggle.on {
  background: var(--acc);
  border-color: var(--acc);
}
.knob {
  position: absolute;
  top: 2.5px;
  left: 2.5px;
  width: 18px;
  height: 18px;
  border-radius: 50%;
  background: var(--card);
  box-shadow: 0 0 0 var(--stroke) var(--line-strong);
  transition: transform 0.22s var(--ease-pop), background 0.2s;
}
.toggle.on .knob {
  transform: translateX(16px);
  background: var(--acc-fg);
  box-shadow: none;
}
</style>
