<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useApp } from '../stores/app'
import { formatCountdown } from '../utils/format'
import BottomSheet from './BottomSheet.vue'
import Icon from './Icon.vue'

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ (e: 'close'): void }>()
const app = useApp()
const { t } = useI18n()

type Tab = 'show' | 'join'
const tab = ref<Tab>('show')
const joinCode = ref('')
const joinInput = ref<HTMLInputElement | null>(null)
const shake = ref(false)

const state = computed(() => app.pairing.value)
const remaining = computed(() => (state.value.expiresAt ? Math.max(0, state.value.expiresAt - app.now.value) : 0))
const digits = computed(() => (state.value.code ?? '').padEnd(6, ' ').split(''))
// How long the code was valid when it appeared, for the bar that empties as it runs out.
const lifetime = ref(1)
watch(
  () => state.value.code,
  (code) => {
    if (code && state.value.expiresAt) lifetime.value = Math.max(1, state.value.expiresAt - Date.now())
  },
  { immediate: true },
)
const left = computed(() => Math.min(1, remaining.value / lifetime.value))
const result = computed(() => ['success', 'timeout', 'cancelled', 'failed'].includes(state.value.phase))
const wrong = computed(() => state.value.phase === 'wrong_code')
const joining = computed(() => state.value.phase === 'joining')

async function begin(next: Tab) {
  tab.value = next
  joinCode.value = ''
  await app.pairingCancel()
  if (next === 'show') await app.pairingStart()
  else {
    await nextTick()
    joinInput.value?.focus()
  }
}

watch(
  () => props.open,
  (o) => {
    if (o) void begin('show')
    else void app.pairingCancel()
  },
)

watch(
  () => state.value.phase,
  (p) => {
    if (p === 'wrong_code') {
      shake.value = true
      setTimeout(() => (shake.value = false), 450)
      joinCode.value = ''
      nextTick(() => joinInput.value?.focus())
    }
  },
)

function onCodeInput(e: Event) {
  const el = e.target as HTMLInputElement
  joinCode.value = el.value.replace(/\D/g, '').slice(0, 6)
  el.value = joinCode.value
  if (wrong.value) void app.pairingCancel()
}

function submitJoin() {
  if (joinCode.value.length === 6 && !joining.value) void app.pairingJoin(joinCode.value)
}

function retry() {
  void begin(tab.value)
}
</script>

<template>
  <BottomSheet :open="open" :title="t('pairing.title')" @close="emit('close')">
    <!-- result screens -->
    <div v-if="result" class="result">
      <span class="big" :class="state.phase"><Icon :name="state.phase === 'success' ? 'check' : 'alert'" :size="30" /></span>
      <h3 v-if="state.phase === 'success'">{{ t('pairing.successTitle') }}</h3>
      <h3 v-else-if="state.phase === 'timeout'">{{ t('pairing.timeoutTitle') }}</h3>
      <h3 v-else-if="state.phase === 'failed'">{{ t('pairing.failedTitle') }}</h3>
      <h3 v-else>{{ t('pairing.cancelledTitle') }}</h3>
      <p class="muted">
        <template v-if="state.phase === 'success'">{{ t('pairing.successBody', { name: state.peer?.name ?? '' }) }}</template>
        <template v-else-if="state.phase === 'timeout'">{{ t('pairing.timeoutBody') }}</template>
        <template v-else-if="state.phase === 'failed'">{{ state.reason }}</template>
      </p>
      <button v-if="state.phase === 'success'" class="btn primary block" @click="emit('close')">{{ t('pairing.done') }}</button>
      <div v-else class="row">
        <button class="btn" @click="emit('close')">{{ t('pairing.close') }}</button>
        <button class="btn primary" @click="retry">{{ t('pairing.restart') }}</button>
      </div>
    </div>

    <template v-else>
      <div class="tabs" role="tablist">
        <span class="thumb" :style="{ transform: tab === 'join' ? 'translateX(100%)' : '' }" />
        <button role="tab" :aria-selected="tab === 'show'" :class="{ on: tab === 'show' }" @click="begin('show')">{{ t('pairing.tabShow') }}</button>
        <button role="tab" :aria-selected="tab === 'join'" :class="{ on: tab === 'join' }" @click="begin('join')">{{ t('pairing.tabJoin') }}</button>
      </div>

      <div v-if="tab === 'show'" class="pane">
        <p class="hint muted">{{ t('pairing.showHint') }}</p>
        <div class="code" aria-live="polite" :aria-label="state.code">
          <span v-for="(d, i) in digits" :key="i" class="digit" :class="{ gap: i === 3 }">{{ d }}</span>
        </div>
        <div class="life" role="timer" :aria-label="t('pairing.expiresIn', { time: formatCountdown(remaining) })">
          <div class="track"><span :style="{ width: `${left * 100}%` }" /></div>
          <span class="faint">{{ formatCountdown(remaining) }}</span>
        </div>
        <button class="btn block" @click="emit('close')">{{ t('send.cancel') }}</button>
      </div>

      <div v-else class="pane">
        <p class="hint muted">{{ t('pairing.joinHint') }}</p>
        <label class="cells" :class="{ shake, bad: wrong }">
          <span v-for="i in 6" :key="i" class="digit" :class="{ gap: i === 4, cur: joinCode.length === i - 1 && !joining }">{{ joinCode[i - 1] ?? '' }}</span>
          <input
            ref="joinInput"
            class="join-input"
            inputmode="numeric"
            autocomplete="one-time-code"
            maxlength="6"
            :aria-label="t('pairing.codeLabel')"
            :value="joinCode"
            :disabled="joining"
            @input="onCodeInput"
            @keydown.enter="submitJoin"
          />
        </label>
        <p v-if="wrong" class="err" role="alert">{{ t('pairing.wrongTitle') }}</p>
        <button class="btn primary block" :disabled="joinCode.length !== 6 || joining" @click="submitJoin">
          <span v-if="joining" class="spinner" aria-hidden="true" />
          {{ joining ? t('pairing.joining') : t('pairing.join') }}
        </button>
      </div>
    </template>
  </BottomSheet>
</template>

<style scoped>
.tabs {
  position: relative;
  display: grid;
  grid-template-columns: 1fr 1fr;
  border: var(--stroke) solid var(--line-strong);
  border-radius: var(--r-m);
  background: var(--card);
  overflow: hidden;
  margin-bottom: 16px;
}
.tabs .thumb {
  position: absolute;
  inset: 0 auto 0 0;
  width: 50%;
  background: var(--ink);
  transition: transform 0.25s var(--ease);
}
.tabs button {
  position: relative;
  height: 34px;
  font-size: 13px;
  font-weight: 500;
  color: var(--ink-2);
  transition: color 0.2s;
}
.tabs button.on {
  color: var(--bg);
}
.pane {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.hint {
  font-size: 12.5px;
}
.code,
.cells {
  position: relative;
  display: grid;
  grid-template-columns: repeat(6, 1fr);
  gap: 6px;
}
.digit {
  display: grid;
  place-items: center;
  height: 54px;
  border-radius: var(--r-m);
  border: var(--stroke) solid var(--line-strong);
  background: var(--card);
  font-size: 26px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
/* 3 + 3: easier to read out and to type. */
.digit.gap {
  margin-left: 8px;
}
.digit.cur {
  border-color: var(--acc);
  box-shadow: 0 0 0 3px var(--acc-soft);
}
.cells.bad .digit {
  border-color: var(--bad);
}
.join-input {
  position: absolute;
  inset: 0;
  opacity: 0;
  width: 100%;
  font-size: 16px;
}
.life {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
.track {
  flex: 1;
  height: 3px;
  border-radius: 2px;
  background: var(--line);
  overflow: hidden;
}
.track span {
  display: block;
  height: 100%;
  background: var(--acc);
  transition: width 0.25s linear;
}
.err {
  color: var(--bad);
  font-size: 12.5px;
  margin-top: -6px;
}
.shake {
  animation: shake 0.4s;
}
.spinner {
  width: 14px;
  height: 14px;
  border-radius: 50%;
  border: 2px solid currentColor;
  border-right-color: transparent;
  animation: spin 0.8s linear infinite;
}
.result {
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 8px;
  padding: 4px 0;
}
.result h3 {
  font-size: 16px;
  font-weight: 600;
}
.result p {
  font-size: 13px;
  margin-bottom: 10px;
}
.big {
  width: 60px;
  height: 60px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  background: var(--bad-soft);
  color: var(--bad);
  margin-bottom: 6px;
}
.big.success {
  background: var(--acc);
  color: var(--acc-fg);
  animation: pop 0.4s var(--ease-pop);
}
.big.cancelled,
.big.timeout {
  background: var(--panel);
  color: var(--ink-2);
}
.row {
  display: grid;
  grid-template-columns: 1fr 2fr;
  gap: 8px;
  width: 100%;
}
@keyframes shake {
  20%, 60% { transform: translateX(-6px); }
  40%, 80% { transform: translateX(6px); }
}
@keyframes spin {
  to { transform: rotate(360deg); }
}
@keyframes pop {
  from { transform: scale(0.4); }
}
</style>
