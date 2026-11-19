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
      <span class="big" :class="state.phase"><Icon :name="state.phase === 'success' ? 'check' : 'alert'" :size="34" /></span>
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
        <button role="tab" :aria-selected="tab === 'show'" :class="{ on: tab === 'show' }" @click="begin('show')">{{ t('pairing.tabShow') }}</button>
        <button role="tab" :aria-selected="tab === 'join'" :class="{ on: tab === 'join' }" @click="begin('join')">{{ t('pairing.tabJoin') }}</button>
      </div>

      <div v-if="tab === 'show'" class="pane">
        <p class="hint muted">{{ t('pairing.showHint') }}</p>
        <div class="code" aria-live="polite" :aria-label="state.code">
          <span v-for="(d, i) in digits" :key="i" class="digit">{{ d }}</span>
        </div>
        <p class="expire" role="timer">
          <Icon name="clock" :size="15" />
          {{ t('pairing.expiresIn', { time: formatCountdown(remaining) }) }}
        </p>
        <button class="btn block" @click="emit('close')">{{ t('send.cancel') }}</button>
      </div>

      <div v-else class="pane">
        <p class="hint muted">{{ t('pairing.joinHint') }}</p>
        <input
          ref="joinInput"
          class="join-input"
          :class="{ shake, bad: wrong }"
          inputmode="numeric"
          autocomplete="one-time-code"
          maxlength="6"
          placeholder="••••••"
          :aria-label="t('pairing.codeLabel')"
          :value="joinCode"
          :disabled="joining"
          @input="onCodeInput"
          @keydown.enter="submitJoin"
        />
        <p v-if="wrong" class="err" role="alert">
          <strong>{{ t('pairing.wrongTitle') }}</strong> · {{ t('pairing.wrongBody') }}
        </p>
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
  display: grid;
  grid-template-columns: 1fr 1fr;
  background: var(--surface-2);
  border-radius: 11px;
  padding: 3px;
  margin-bottom: 14px;
}
.tabs button {
  padding: 7px;
  border-radius: 8px;
  font-weight: 600;
  color: var(--text-2);
  transition: background 0.2s, color 0.2s;
}
.tabs button.on {
  background: var(--surface);
  color: var(--text);
  box-shadow: 0 1px 4px rgba(15, 20, 40, 0.16);
}
.pane {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.hint {
  font-size: 13px;
  text-align: center;
}
.code {
  display: flex;
  justify-content: center;
  gap: 8px;
}
.digit {
  width: 42px;
  height: 56px;
  border-radius: 12px;
  background: var(--surface-2);
  display: grid;
  place-items: center;
  font-size: 28px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}
.expire {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  color: var(--text-2);
  font-size: 13px;
  font-variant-numeric: tabular-nums;
}
.join-input {
  width: 100%;
  text-align: center;
  font-size: 30px;
  letter-spacing: 0.4em;
  padding: 10px 0 10px 0.4em;
  font-weight: 700;
  border-radius: 14px;
  border: 2px solid var(--border);
  background: var(--bg);
  color: var(--text);
  font-variant-numeric: tabular-nums;
}
.join-input.bad {
  border-color: var(--danger);
}
.join-input.shake {
  animation: shake 0.4s;
}
.err {
  color: var(--danger);
  font-size: 13px;
  text-align: center;
}
.result {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  text-align: center;
  padding: 4px 0 2px;
}
.result .btn.block {
  margin-top: 10px;
}
.big {
  width: 64px;
  height: 64px;
  border-radius: 50%;
  display: grid;
  place-items: center;
  animation: bounce 0.4s cubic-bezier(0.3, 1.6, 0.5, 1);
}
.big.success {
  background: var(--success-soft);
  color: var(--success);
}
.big.timeout,
.big.failed,
.big.cancelled {
  background: var(--danger-soft);
  color: var(--danger);
}
.row {
  display: flex;
  gap: 8px;
  margin-top: 10px;
}
.spinner {
  width: 14px;
  height: 14px;
  border-radius: 50%;
  border: 2px solid rgba(255, 255, 255, 0.4);
  border-top-color: #fff;
  animation: spin 0.8s linear infinite;
}
@keyframes spin {
  to { transform: rotate(360deg); }
}
@keyframes shake {
  20% { transform: translateX(-8px); }
  40% { transform: translateX(7px); }
  60% { transform: translateX(-5px); }
  80% { transform: translateX(3px); }
}
@keyframes bounce {
  from { transform: scale(0.4); opacity: 0; }
}
</style>
