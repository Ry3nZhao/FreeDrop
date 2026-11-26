<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Device } from '../backend'
import DeviceAvatar from '../components/DeviceAvatar.vue'
import SendSheet from '../components/SendSheet.vue'
import VisibilitySwitch from '../components/VisibilitySwitch.vue'
import Icon from '../components/Icon.vue'
import { useApp } from '../stores/app'

const app = useApp()
const { t } = useI18n()

const sendTo = ref<Device | null>(null)
const empty = computed(() => app.devices.value.length === 0)
const offMode = computed(() => app.visibility.value.mode === 'off')

/** Android: what another app shared into FreeDrop; tapping a device sends it. */
const shareSummary = computed(() => {
  const s = app.share.value
  if (!s) return null
  if (s.files.length === 1) return s.files[0]!.name
  if (s.files.length > 1) return t('share.files', { count: s.files.length })
  return s.text ? t('share.text', { text: s.text.replace(/\s+/g, ' ').slice(0, 60) }) : null
})

function activate(d: Device) {
  if (app.share.value) void app.sendShare(d.id)
  else sendTo.value = d
}
</script>

<template>
  <div class="nearby">
    <header class="top">
      <div class="self">
        <span class="pulse"><Icon name="radar" :size="20" /></span>
        <div class="self-text">
          <span class="muted small">{{ t('nearby.discoverableAs') }}</span>
          <strong class="ellipsis">{{ app.self.value?.name }}</strong>
        </div>
      </div>
    </header>

    <div v-if="shareSummary" class="share card" role="status">
      <Icon name="send" :size="18" />
      <div class="share-text">
        <strong class="ellipsis">{{ shareSummary }}</strong>
        <span class="muted small">{{ empty ? t('share.waiting') : t('share.pick') }}</span>
      </div>
      <button class="btn ghost" @click="app.share.value = null">{{ t('send.cancel') }}</button>
    </div>

    <div class="scroll">
      <div class="stage" :class="{ 'is-dragging': app.drag.active }">
        <div class="rings" aria-hidden="true"><i /><i /><i /></div>

        <Transition name="fade" mode="out-in">
          <div v-if="empty" key="empty" class="empty">
            <div class="radar" aria-hidden="true"><span /><span /><span /><Icon name="radar" :size="34" /></div>
            <h2>{{ t('nearby.emptyTitle') }}</h2>
            <p class="muted">{{ offMode ? t('nearby.emptyOffBody') : t('nearby.emptyBody') }}</p>
          </div>

          <div v-else key="list" class="groups">
            <section v-if="app.nearbyMine.value.length" class="group">
              <h3 class="section-title">{{ t('nearby.mine') }}</h3>
              <TransitionGroup name="device" tag="div" class="grid">
                <DeviceAvatar
                  v-for="d in app.nearbyMine.value"
                  :key="d.id"
                  :device="d"
                  :transfer="app.avatarStatus(d.id)"
                  :drop-target="app.drag.overId === d.id"
                  :dragging="app.drag.active"
                  @activate="activate(d)"
                  @cancel="app.cancelTransfer"
                />
              </TransitionGroup>
            </section>

            <section v-if="app.nearbyOthers.value.length" class="group">
              <h3 class="section-title">{{ t('nearby.others') }}</h3>
              <TransitionGroup name="device" tag="div" class="grid">
                <DeviceAvatar
                  v-for="d in app.nearbyOthers.value"
                  :key="d.id"
                  :device="d"
                  :transfer="app.avatarStatus(d.id)"
                  :drop-target="app.drag.overId === d.id"
                  :dragging="app.drag.active"
                  @activate="activate(d)"
                  @cancel="app.cancelTransfer"
                />
              </TransitionGroup>
            </section>
          </div>
        </Transition>
      </div>

      <p class="hint muted">{{ app.isAndroid.value ? t('nearby.tapHint') : t('nearby.dropHint') }}</p>
    </div>

    <footer class="foot"><VisibilitySwitch /></footer>

    <SendSheet :device="sendTo" @close="sendTo = null" />
  </div>
</template>

<style scoped>
.nearby {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.top {
  padding: calc(14px + var(--safe-top)) 18px 4px;
}
.self {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.self-text {
  display: flex;
  flex-direction: column;
  line-height: 1.25;
  min-width: 0;
}
.small {
  font-size: 11.5px;
}
.share {
  margin: 8px 14px 0;
  padding: 8px 6px 8px 14px;
  display: flex;
  align-items: center;
  gap: 10px;
  border-color: var(--accent);
  background: var(--accent-soft);
  color: var(--accent);
}
.share-text {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  line-height: 1.3;
  color: var(--text);
}
.pulse {
  position: relative;
  width: 36px;
  height: 36px;
  border-radius: 12px;
  display: grid;
  place-items: center;
  background: var(--accent-soft);
  color: var(--accent);
}
.scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 6px 14px 8px;
  display: flex;
  flex-direction: column;
}
.stage {
  position: relative;
  flex: 1 0 auto;
  min-height: 260px;
  display: flex;
  flex-direction: column;
  border-radius: 20px;
  transition: background 0.2s, outline-color 0.2s;
  outline: 2px dashed transparent;
  outline-offset: -4px;
}
.stage.is-dragging {
  outline-color: var(--accent);
  background: var(--accent-soft);
}
.rings {
  position: absolute;
  inset: 0;
  display: grid;
  place-items: center;
  pointer-events: none;
  overflow: hidden;
  border-radius: 20px;
}
.rings i {
  position: absolute;
  border-radius: 50%;
  border: 1px solid var(--border);
}
.rings i:nth-child(1) { width: 200px; height: 200px; }
.rings i:nth-child(2) { width: 340px; height: 340px; opacity: 0.7; }
.rings i:nth-child(3) { width: 500px; height: 500px; opacity: 0.4; }

.groups {
  position: relative;
  margin-block: auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 6px 0;
}
.grid {
  position: relative;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(104px, 1fr));
  gap: 6px 4px;
  margin-top: 6px;
}
.group > .section-title {
  padding-left: 8px;
}

.empty {
  position: relative;
  margin-block: auto;
  text-align: center;
  padding: 24px 28px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}
.empty h2 {
  font-size: 16px;
}
.empty p {
  max-width: 300px;
  font-size: 13px;
}
.radar {
  position: relative;
  width: 84px;
  height: 84px;
  display: grid;
  place-items: center;
  color: var(--accent);
  margin-bottom: 10px;
}
.radar span {
  position: absolute;
  inset: 0;
  border-radius: 50%;
  border: 2px solid var(--accent);
  opacity: 0;
  animation: ping 2.6s ease-out infinite;
}
.radar span:nth-child(2) { animation-delay: 0.85s; }
.radar span:nth-child(3) { animation-delay: 1.7s; }

.hint {
  text-align: center;
  font-size: 12px;
  padding: 8px 0 2px;
}
.foot {
  padding: 6px 12px 10px;
}

.device-enter-active,
.device-leave-active {
  transition: transform 0.35s cubic-bezier(0.3, 1.3, 0.5, 1), opacity 0.3s ease;
}
.device-leave-active {
  transition: transform 0.25s ease, opacity 0.2s ease;
}
.device-move {
  transition: transform 0.35s ease;
}
.device-enter-from {
  opacity: 0;
  transform: scale(0.4);
}
.device-leave-to {
  opacity: 0;
  transform: scale(0.5);
}
.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.25s ease;
}
.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}

@keyframes ping {
  0% { transform: scale(0.45); opacity: 0.55; }
  100% { transform: scale(1.5); opacity: 0; }
}
</style>
