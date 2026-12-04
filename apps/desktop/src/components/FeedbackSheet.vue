<script setup lang="ts">
// "Report a problem" (docs/UPDATER-DESIGN.md, section 10): shows what will be prefilled on GitHub's
// new-issue page, then opens it in the browser. The user submits it there; nothing is sent from here.
import { ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { FeedbackDraft } from '../backend'
import BottomSheet from './BottomSheet.vue'
import { describeError, useApp } from '../stores/app'

const props = defineProps<{ open: boolean }>()
const emit = defineEmits<{ (e: 'close'): void }>()

const app = useApp()
const { t } = useI18n()
const draft = ref<FeedbackDraft | null>(null)
const error = ref<string | null>(null)

watch(
  () => props.open,
  async (open) => {
    if (!open) return
    draft.value = null
    error.value = null
    try {
      draft.value = await app.backend.feedbackDraft()
    } catch (e) {
      error.value = describeError(e)
    }
  },
)

async function openIssue() {
  if (!draft.value) return
  try {
    await app.backend.openLink(draft.value.url)
    emit('close')
  } catch (e) {
    error.value = describeError(e)
  }
}
</script>

<template>
  <BottomSheet :open="open" :title="t('update.feedbackTitle')" @close="emit('close')">
    <p class="intro muted">{{ t('update.feedbackIntro') }}</p>
    <p v-if="error" class="error">{{ error }}</p>
    <template v-if="draft">
      <dl class="card fields">
        <dt>{{ t('update.feedbackVersion') }}</dt>
        <dd>{{ draft.version }}</dd>
        <dt>{{ t('update.feedbackSystem') }}</dt>
        <dd>{{ draft.system }}</dd>
        <dt>{{ t('update.feedbackLogs') }}</dt>
        <dd><pre>{{ draft.logs }}</pre></dd>
      </dl>
      <button class="btn primary block" @click="openIssue">{{ t('update.feedbackOpen') }}</button>
    </template>
    <p v-else-if="!error" class="faint">…</p>
  </BottomSheet>
</template>

<style scoped>
.intro {
  margin: 0 0 12px;
  font-size: 13px;
}
.error {
  color: var(--warn);
  font-size: 13px;
}
.fields {
  margin: 0 0 14px;
  padding: 10px 14px;
  font-size: 12.5px;
  max-height: 40vh;
  overflow: auto;
}
.fields dt {
  font-weight: 500;
  margin-top: 6px;
}
.fields dt:first-child {
  margin-top: 0;
}
.fields dd {
  margin: 2px 0 0;
  overflow-wrap: anywhere;
}
.fields pre {
  margin: 0;
  white-space: pre-wrap;
  font-size: 11.5px;
  font-family: ui-monospace, Consolas, monospace;
}
</style>
