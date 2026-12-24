<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { EVERYONE_DURATION_MS, type Device } from '../backend'
import DeviceAvatar from '../components/DeviceAvatar.vue'
import SendSheet from '../components/SendSheet.vue'
import VisibilitySwitch from '../components/VisibilitySwitch.vue'
import Icon from '../components/Icon.vue'
import { useApp } from '../stores/app'
import { formatCountdown } from '../utils/format'

const app = useApp()
const { t } = useI18n()

const sendTo = ref<Device | null>(null)
const empty = computed(() => app.devices.value.length === 0)
const mode = computed(() => app.visibility.value.mode)

// "Everyone" is on for a while: a bar that empties as the window closes.
const remaining = computed(() => {
  const exp = app.visibility.value.expiresAt
  return exp ? Math.max(0, exp - app.now.value) : 0
})
const fraction = computed(() => Math.min(1, remaining.value / EVERYONE_DURATION_MS))

/** Android: what another app shared into FreeDrop; tapping a device sends it. */
const shareSummary = computed(() => {
  const s = app.share.value
  if (!s) return null
  if (s.files.length === 1) return s.files[0]!.name
  if (s.files.length > 1) return t('share.files', { count: s.files.length })
  return s.text ? t('share.text', { text: s.text.replace(/\s+/g, ' ').slice(0, 60) }) : null
})

// Protocols that only look for devices while someone is choosing one (LocalSend announces itself,
// AirDrop browses) do so while this page is on screen and the window is visible.
function syncBrowsing() {
  app.setBrowsing(document.visibilityState === 'visible')
}
onMounted(() => {
  syncBrowsing()
  document.addEventListener('visibilitychange', syncBrowsing)
})
onBeforeUnmount(() => {
  document.removeEventListener('visibilitychange', syncBrowsing)
  app.setBrowsing(false)
})

function activate(d: Device) {
  if (app.share.value) void app.sendShare(d.id)
  else sendTo.value = d
}

const askLocalNetwork = computed(() => app.platform.value === 'macos' || app.platform.value === 'ios')
</script>

<template>
  <div class="nearby">
    <header class="top">
      <div class="me">
        <span class="faint small">{{ t('nearby.discoverableAs') }}</span>
        <strong class="ellipsis">{{ app.self.value?.name }}</strong>
      </div>
      <VisibilitySwitch />
    </header>

    <Transition name="slide">
      <div v-if="mode === 'everyone'" class="window" role="timer">
        <div class="track"><span :style="{ width: `${fraction * 100}%` }" /></div>
        <span class="small">{{ t('vis.everyoneLeft', { time: formatCountdown(remaining) }) }}</span>
      </div>
    </Transition>

    <div v-if="shareSummary" class="share" role="status">
      <Icon name="send" :size="16" />
      <div class="share-text">
        <strong class="ellipsis">{{ shareSummary }}</strong>
        <span class="small">{{ empty ? t('share.waiting') : t('share.pick') }}</span>
      </div>
      <button class="btn ghost" @click="app.share.value = null">{{ t('send.cancel') }}</button>
    </div>

    <div class="scroll">
      <div class="stage" :class="{ dragging: app.drag.active }">
        <Transition name="fade" mode="out-in">
          <div v-if="empty" key="empty" class="empty">
            <div class="radar" aria-hidden="true"><span /><span /><span /><i /></div>
            <h2>{{ t('nearby.emptyTitle') }}</h2>
            <p class="muted">{{ mode === 'off' ? t('nearby.emptyOffBody') : t('nearby.emptyBody') }}</p>
            <!-- macOS 15 and iOS find nothing on the network until FreeDrop may use it. -->
            <template v-if="askLocalNetwork">
              <p class="small faint net-hint">{{ t('nearby.localNetworkHint') }}</p>
              <button class="btn" @click="app.backend.openNetworkSettings().catch(() => {})">{{ t('nearby.localNetworkOpen') }}</button>
            </template>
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
    </div>

    <p class="hint faint">{{ app.isMobile.value ? t('nearby.tapHint') : t('nearby.dropHint') }}</p>

    <SendSheet :device="sendTo" @close="sendTo = null" />
  </div>
</template>

<style scoped>
.net-hint {
  max-width: 300px;
  margin: 10px auto;
}
.nearby {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 16px 16px 10px;
}
.me {
  display: flex;
  flex-direction: column;
  line-height: 1.25;
  min-width: 0;
}
.me strong {
  font-size: 15px;
  font-weight: 600;
}
.small {
  font-size: 11px;
}
.window {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 0 16px 6px;
  color: var(--warn);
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
  background: var(--warn);
  transition: width 0.25s linear;
}
.share {
  margin: 4px 16px 0;
  padding: 8px 6px 8px 12px;
  display: flex;
  align-items: center;
  gap: 10px;
  border-radius: var(--r-l);
  background: var(--acc-soft);
  color: var(--acc);
}
.share-text {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  line-height: 1.3;
  color: var(--ink);
}
.scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 4px 12px 8px;
  display: flex;
  flex-direction: column;
}
.stage {
  position: relative;
  flex: 1 0 auto;
  min-height: 260px;
  display: flex;
  flex-direction: column;
  border-radius: var(--r-l);
  outline: 1px dashed transparent;
  outline-offset: -2px;
  transition: outline-color 0.2s, background 0.2s;
}
.stage.dragging {
  outline-color: var(--line-strong);
}
.groups {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 4px 0;
}
.group > .section-title {
  padding: 8px 6px 0;
}
.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(100px, 1fr));
  gap: 8px 4px;
  margin-top: 6px;
}

.empty {
  margin-block: auto;
  text-align: center;
  padding: 24px 28px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}
.empty h2 {
  font-size: 15px;
  font-weight: 600;
}
.empty p {
  max-width: 280px;
  font-size: 12.5px;
}
/* Nothing found yet: a dot sending out rings. */
.radar {
  position: relative;
  width: 96px;
  height: 96px;
  display: grid;
  place-items: center;
  margin-bottom: 12px;
}
.radar i {
  width: 12px;
  height: 12px;
  border-radius: 50%;
  background: var(--acc);
}
.radar span {
  position: absolute;
  inset: 0;
  border-radius: 50%;
  border: 1px solid var(--acc);
  opacity: 0;
  animation: ping 3s var(--ease) infinite;
}
.radar span:nth-child(2) { animation-delay: 1s; }
.radar span:nth-child(3) { animation-delay: 2s; }

.hint {
  text-align: center;
  font-size: 11.5px;
  padding: 4px 16px 10px;
}

.device-enter-active {
  transition: transform 0.4s var(--ease-pop), opacity 0.3s ease;
}
.device-leave-active {
  transition: transform 0.25s ease, opacity 0.2s ease;
}
.device-move {
  transition: transform 0.35s var(--ease);
}
.device-enter-from {
  opacity: 0;
  transform: scale(0.4);
}
.device-leave-to {
  opacity: 0;
  transform: scale(0.6);
}
.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.25s ease;
}
.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}
.slide-enter-active,
.slide-leave-active {
  transition: opacity 0.2s, transform 0.2s var(--ease);
}
.slide-enter-from,
.slide-leave-to {
  opacity: 0;
  transform: translateY(-4px);
}

@keyframes ping {
  0% { transform: scale(0.15); opacity: 0.7; }
  100% { transform: scale(1); opacity: 0; }
}
</style>
