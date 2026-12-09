<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { ImeConfig } from '../backend'
import { FUZZY_PAIRS } from '../backend/types'
import { useApp } from '../stores/app'
import BottomSheet from './BottomSheet.vue'
import Toggle from './Toggle.vue'

// The FreeDrop keyboard's settings (Android). The keyboard runs in its own process and reads them
// the next time it opens; nothing here talks to it directly.

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ (e: 'close'): void }>()

const app = useApp()
const { t } = useI18n()

const config = ref<ImeConfig | null>(null)
const confirmClear = ref(false)

watch(
  () => props.open,
  async (open) => {
    confirmClear.value = false
    if (!open) return
    void app.refreshAndroid()
    try {
      config.value = await app.backend.android.imeConfig()
    } catch (e) {
      app.notify(String(e))
    }
  },
  { immediate: true },
)

async function set(patch: Partial<ImeConfig>) {
  if (!config.value) return
  const before = config.value
  config.value = { ...before, ...patch }
  try {
    config.value = await app.backend.android.setImeConfig(patch)
  } catch (e) {
    config.value = before
    app.notify(String(e))
  }
}

async function clear() {
  confirmClear.value = false
  try {
    await app.backend.android.clearImeLearned()
    app.notify(t('ime.cleared'))
  } catch (e) {
    app.notify(String(e))
  }
}

const status = computed(() => app.androidStatus.value?.ime ?? 'off')

const tiers = ['lite', 'standard', 'full'] as const
const tierKey = { lite: 'tierLite', standard: 'tierStandard', full: 'tierFull' } as const
const touchModes = ['off', 'standard', 'strong'] as const
const touchKey = { off: 'touchOff', standard: 'touchStandard', strong: 'touchStrong' } as const
const splitModes = ['auto', 'on', 'off'] as const
const splitKey = { auto: 'splitAuto', on: 'splitOn', off: 'splitOff' } as const
const margins = ['auto', 'none', 'standard', 'wide'] as const

function toggleFuzzy(pair: string) {
  if (!config.value) return
  const on = config.value.fuzzy ?? []
  void set({ fuzzy: on.includes(pair) ? on.filter((p) => p !== pair) : [...on, pair] })
}

const newCode = ref('')
const newPhrase = ref('')
const canAdd = computed(() => newCode.value.trim() !== '' && newPhrase.value.trim() !== '')

function addShortcut() {
  if (!config.value || !canAdd.value) return
  const code = newCode.value.trim()
  const rest = (config.value.shortcuts ?? []).filter((s) => s.code.toLowerCase() !== code.toLowerCase())
  void set({ shortcuts: [...rest, { code, phrase: newPhrase.value.trim() }] })
  newCode.value = ''
  newPhrase.value = ''
}

function removeShortcut(code: string) {
  if (!config.value) return
  void set({ shortcuts: (config.value.shortcuts ?? []).filter((s) => s.code !== code) })
}
const marginKey = { auto: 'marginAuto', none: 'marginNone', standard: 'marginStandard', wide: 'marginWide' } as const
</script>

<template>
  <BottomSheet :open="open" :title="t('ime.title')" @close="emit('close')">
    <div class="body">
      <section class="card rows">
        <div class="item">
          <div class="grow">
            <span class="hint state" :class="status === 'default' ? 'ok' : ''">
              <i class="dot" />{{ status === 'default' ? t('ime.statusDefault') : status === 'enabled' ? t('ime.statusEnabled') : t('ime.statusOff') }}
            </span>
            <span v-if="status === 'off'" class="hint faint">{{ t('ime.enableHint') }}</span>
          </div>
          <button v-if="status === 'off'" class="btn" @click="app.androidAction('ime_enable')">{{ t('ime.enable') }}</button>
          <button v-else-if="status === 'enabled'" class="btn" @click="app.androidAction('ime_pick')">{{ t('ime.pick') }}</button>
        </div>
        <p class="item hint faint">{{ t('ime.privacy') }}</p>
      </section>

      <template v-if="config">
        <h3 class="section-title">{{ t('ime.dictionary') }}</h3>
        <section class="card rows">
          <div class="item col" role="radiogroup" :aria-label="t('ime.dictionary')">
            <button
              v-for="x in tiers"
              :key="x"
              class="choice"
              role="radio"
              :aria-checked="config.tier === x"
              :class="{ on: config.tier === x }"
              @click="set({ tier: x })"
            >
              <span class="radio" aria-hidden="true" />
              <span class="grow">
                <span class="label">{{ t(`ime.${tierKey[x]}`) }}</span>
                <span class="hint faint">{{ t(`ime.${tierKey[x]}Hint`) }}</span>
              </span>
            </button>
            <span class="hint faint">{{ t('ime.tierNote') }}</span>
          </div>
        </section>

        <h3 class="section-title">{{ t('ime.learningSection') }}</h3>
        <section class="card rows">
          <div class="item">
            <div class="grow">
              <span class="label">{{ t('ime.learning') }}</span>
              <span class="hint faint">{{ t('ime.learningHint') }}</span>
            </div>
            <Toggle :model-value="config.learning" :label="t('ime.learning')" @update:model-value="set({ learning: $event })" />
          </div>
          <div class="item">
            <span class="label grow">{{ t('ime.personal') }}</span>
            <Toggle :model-value="config.personal_touch" :label="t('ime.personal')" @update:model-value="set({ personal_touch: $event })" />
          </div>
          <div v-if="!confirmClear" class="item">
            <button class="btn danger-text" @click="confirmClear = true">{{ t('ime.clear') }}</button>
          </div>
          <div v-else class="item col">
            <span class="hint">{{ t('ime.clearConfirm') }}</span>
            <div class="confirm-row">
              <button class="btn" @click="confirmClear = false">{{ t('devices.cancel') }}</button>
              <button class="btn danger" @click="clear">{{ t('ime.clear') }}</button>
            </div>
          </div>
        </section>

        <h3 class="section-title">{{ t('settings.clipboard') }}</h3>
        <section class="card rows">
          <div class="item">
            <div class="grow">
              <span class="label">{{ t('ime.relay') }}</span>
              <span class="hint faint">{{ t('ime.relayHint') }}</span>
            </div>
            <Toggle :model-value="config.relay_clipboard" :label="t('ime.relay')" @update:model-value="set({ relay_clipboard: $event })" />
          </div>
        </section>

        <h3 class="section-title">{{ t('ime.touch') }}</h3>
        <section class="card rows">
          <div class="item col">
            <div class="seg" role="radiogroup" :aria-label="t('ime.touch')">
              <button
                v-for="m in touchModes"
                :key="m"
                role="radio"
                :aria-checked="config.touch_areas === m"
                :class="{ on: config.touch_areas === m }"
                @click="set({ touch_areas: m })"
              >
                {{ t(`ime.${touchKey[m]}`) }}
              </button>
            </div>
            <span class="hint faint">{{ t('ime.touchHint') }}</span>
          </div>
          <div class="item">
            <span class="label grow">{{ t('ime.showTouch') }}</span>
            <Toggle :model-value="config.show_touch_areas" :label="t('ime.showTouch')" @update:model-value="set({ show_touch_areas: $event })" />
          </div>
        </section>

        <h3 class="section-title">{{ t('ime.row') }}</h3>
        <section class="card rows">
          <div class="item col">
            <span class="label">{{ t('ime.split') }}</span>
            <div class="seg" role="radiogroup" :aria-label="t('ime.split')">
              <button
                v-for="m in splitModes"
                :key="m"
                role="radio"
                :aria-checked="config.split === m"
                :class="{ on: config.split === m }"
                @click="set({ split: m })"
              >
                {{ t(`ime.${splitKey[m]}`) }}
              </button>
            </div>
          </div>
          <div class="item col">
            <span class="label">{{ t('ime.margin') }}</span>
            <div class="seg four" role="radiogroup" :aria-label="t('ime.margin')">
              <button
                v-for="m in margins"
                :key="m"
                role="radio"
                :aria-checked="(config.edge_margin ?? 'auto') === m"
                :class="{ on: (config.edge_margin ?? 'auto') === m }"
                @click="set({ edge_margin: m })"
              >
                {{ t(`ime.${marginKey[m]}`) }}
              </button>
            </div>
            <span class="hint faint">{{ t('ime.marginHint') }}</span>
          </div>
          <div class="item">
            <span class="label grow">{{ t('ime.doubleSpace') }}</span>
            <Toggle :model-value="config.double_space" :label="t('ime.doubleSpace')" @update:model-value="set({ double_space: $event })" />
          </div>
          <div class="item">
            <span class="label grow">{{ t('ime.autoCap') }}</span>
            <Toggle :model-value="config.auto_cap" :label="t('ime.autoCap')" @update:model-value="set({ auto_cap: $event })" />
          </div>
        </section>

        <h3 class="section-title">{{ t('ime.feedback') }}</h3>
        <section class="card rows">
          <div class="item">
            <div class="grow">
              <span class="label">{{ t('ime.sound') }}</span>
              <span class="hint faint">{{ t('ime.soundHint') }}</span>
            </div>
            <Toggle :model-value="config.sound ?? false" :label="t('ime.sound')" @update:model-value="set({ sound: $event })" />
          </div>
          <div class="item">
            <span class="label grow">{{ t('ime.haptics') }}</span>
            <Toggle :model-value="config.haptics ?? true" :label="t('ime.haptics')" @update:model-value="set({ haptics: $event })" />
          </div>
        </section>

        <h3 class="section-title">{{ t('ime.fuzzy') }}</h3>
        <section class="card rows">
          <div class="item col">
            <div class="chips" role="group" :aria-label="t('ime.fuzzy')">
              <button
                v-for="p in FUZZY_PAIRS"
                :key="p"
                class="chip"
                :class="{ on: (config.fuzzy ?? []).includes(p) }"
                :aria-pressed="(config.fuzzy ?? []).includes(p)"
                @click="toggleFuzzy(p)"
              >
                {{ p.replace('-', ' = ') }}
              </button>
            </div>
            <span class="hint faint">{{ t('ime.fuzzyHint') }}</span>
          </div>
        </section>

        <h3 class="section-title">{{ t('ime.shortcuts') }}</h3>
        <section class="card rows">
          <div v-for="s in config.shortcuts ?? []" :key="s.code" class="item">
            <span class="grow">
              <span class="label">{{ s.phrase }}</span>
              <span class="hint faint">{{ s.code }}</span>
            </span>
            <button class="btn" :aria-label="t('ime.shortcutRemove', { code: s.code })" @click="removeShortcut(s.code)">×</button>
          </div>
          <p v-if="!(config.shortcuts ?? []).length" class="item hint faint">{{ t('ime.shortcutsEmpty') }}</p>
          <div class="item col">
            <div class="add-row">
              <input
                v-model="newCode"
                class="field code"
                maxlength="24"
                autocapitalize="off"
                autocomplete="off"
                spellcheck="false"
                :placeholder="t('ime.shortcutCode')"
                :aria-label="t('ime.shortcutCode')"
              />
              <input
                v-model="newPhrase"
                class="field"
                maxlength="500"
                :placeholder="t('ime.shortcutPhrase')"
                :aria-label="t('ime.shortcutPhrase')"
                @keydown.enter="addShortcut"
              />
              <button class="btn" :disabled="!canAdd" @click="addShortcut">{{ t('ime.shortcutAdd') }}</button>
            </div>
            <span class="hint faint">{{ t('ime.shortcutsHint') }}</span>
          </div>
        </section>
        <p class="credits faint">{{ t('ime.credits') }}</p>
      </template>
    </div>
  </BottomSheet>
</template>

<style scoped>
.body {
  display: flex;
  flex-direction: column;
}
.section-title {
  margin: 16px 0 6px;
  font-size: 13px;
  font-weight: 600;
  color: var(--ink-2);
}
.rows {
  padding: 0 14px;
}
.item {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 11px 0;
  min-height: 48px;
  margin: 0;
}
.item.col {
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
}
.grow {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
  text-align: left;
}
.label {
  font-weight: 500;
}
.hint {
  font-size: 12px;
}
.state {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--ink-2);
}
.state .dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--ink-3);
  flex: none;
}
.state.ok {
  color: var(--acc);
}
.state.ok .dot {
  background: var(--acc);
}
.choice {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 6px 0;
  color: var(--ink);
}
.radio {
  width: 16px;
  height: 16px;
  border-radius: 50%;
  border: var(--stroke) solid var(--line-strong);
  flex: none;
  transition: border 0.2s, background 0.2s;
}
.choice.on .radio {
  border: 5px solid var(--acc);
}
.seg {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  border: var(--stroke) solid var(--line-strong);
  border-radius: var(--r-m);
  overflow: hidden;
}
.seg.four {
  grid-template-columns: repeat(4, 1fr);
}
.seg button {
  height: 36px;
  font-size: 12.5px;
  font-weight: 500;
  color: var(--ink-2);
  transition: color 0.2s, background 0.2s;
}
.seg button.on {
  background: var(--acc);
  color: var(--acc-fg);
}
.confirm-row {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
.danger-text {
  color: var(--warn);
}
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.chip {
  height: 32px;
  padding: 0 12px;
  border-radius: 16px;
  border: var(--stroke) solid var(--line-strong);
  font-size: 12.5px;
  font-weight: 500;
  color: var(--ink-2);
  transition: color 0.2s, background 0.2s, border-color 0.2s;
}
.chip.on {
  background: var(--acc);
  border-color: var(--acc);
  color: var(--acc-fg);
}
.add-row {
  display: flex;
  gap: 8px;
  align-items: center;
}
.add-row .field {
  flex: 1;
  min-width: 0;
}
.add-row .field.code {
  flex: 0 0 30%;
}
.credits {
  text-align: center;
  font-size: 11.5px;
  margin: 16px 0 4px;
}
</style>
