<script setup lang="ts">
export type IconName =
  | 'windows' | 'linux' | 'android' | 'macos' | 'ios' | 'ipados' | 'harmonyos' | 'unknown'
  | 'radar' | 'history' | 'devices' | 'settings'
  | 'off' | 'person' | 'everyone'
  | 'arrow-up' | 'arrow-down' | 'check' | 'x' | 'alert' | 'clock'
  | 'file' | 'folder' | 'image' | 'text' | 'plus' | 'trash' | 'copy' | 'flask' | 'external' | 'send'
  | 'direct' | 'resume' | 'clipboard' | 'bluetooth' | 'chevron-right'

withDefaults(defineProps<{ name: IconName; size?: number }>(), { size: 20 })

/*
 * One geometric line set on a 24×24 grid: 1.5 strokes, round ends, built from circles, squares
 * and straight lines. `F` marks a filled shape. The platform marks are generic devices on purpose
 * (no vendor logos): monitor = Windows, laptop = macOS, terminal = Linux, phone = Android,
 * phone with a speaker slit at the top = iPhone / iPad.
 */
const F = 'fill="currentColor" stroke="none"'
const glyphs: Record<IconName, string> = {
  windows: '<rect x="3" y="4.5" width="18" height="12" rx="1.5"/><path d="M9 20h6M12 16.5V20"/>',
  macos: '<rect x="4.5" y="5" width="15" height="10.5" rx="1.5"/><path d="M2.5 19h19"/>',
  linux: '<rect x="3" y="4" width="18" height="16" rx="1.5"/><path d="m7 9.5 3 2.5-3 2.5M12.5 15H17"/>',
  android: '<rect x="6.5" y="2.5" width="11" height="19" rx="2.5"/><path d="M10.5 18.5h3"/>',
  // Phone with a notch bar at the top (iPhone), a tablet, and a phone with a round camera dot.
  ios: '<rect x="6.5" y="2.5" width="11" height="19" rx="3"/><path d="M10.5 5h3"/>',
  ipados: '<rect x="4" y="3" width="16" height="18" rx="2.5"/><path d="M11 18.5h2"/>',
  harmonyos: '<rect x="6.5" y="2.5" width="11" height="19" rx="2.5"/><circle cx="12" cy="5.5" r="0.9" ' + F + '/>',
  unknown: '<rect x="4" y="4" width="16" height="16" rx="2"/><circle cx="12" cy="12" r="1.2" ' + F + '/>',

  // Tabs. "Nearby" is a signal reaching out; "my devices" is the three shapes the app uses for
  // relationships (circle = mine, square = known, triangle = stranger).
  radar: '<circle cx="12" cy="12" r="2" ' + F + '/><circle cx="12" cy="12" r="6"/><path d="M3.5 12a8.5 8.5 0 0 1 17 0M20.5 12a8.5 8.5 0 0 1-17 0" stroke-dasharray="2 3"/>',
  history: '<path d="M4 6h16M4 12h11M4 18h6"/>',
  devices: '<circle cx="7.5" cy="7.5" r="4"/><rect x="13" y="3.5" width="8" height="8" rx="1.5"/><path d="M7.5 13.5 12 21H3z"/><path d="M14 17h6"/>',
  settings: '<path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/>',

  // Visibility: closed (a dot), half open (mine), open (everyone).
  off: '<circle cx="12" cy="12" r="6.5" ' + F + '/>',
  person: '<circle cx="12" cy="12" r="6.5"/><path d="M12 5.5a6.5 6.5 0 0 1 0 13z" ' + F + '/>',
  everyone: '<circle cx="12" cy="12" r="6.5"/>',

  'arrow-up': '<path d="M12 19V5M6 11l6-6 6 6"/>',
  'chevron-right': '<path d="M9 6l6 6-6 6"/>',
  'arrow-down': '<path d="M12 5v14M6 13l6 6 6-6"/>',
  check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
  x: '<path d="M6.5 6.5l11 11M17.5 6.5l-11 11"/>',
  alert: '<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5v5"/><circle cx="12" cy="16" r="1" ' + F + '/>',
  clock: '<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>',
  file: '<path d="M6 3h8l4 4v14H6z"/><path d="M14 3v4h4"/>',
  folder: '<path d="M3 6h6l2 2h10v11H3z"/>',
  image: '<rect x="3.5" y="4.5" width="17" height="15" rx="1.5"/><circle cx="9" cy="10" r="1.8"/><path d="m3.5 17 5-4.5 4 3.5 3-2.5 5 4"/>',
  text: '<path d="M5 6h14M5 11h14M5 16h9"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  trash: '<path d="M4.5 7h15M9.5 7V4.5h5V7M6.5 7l1 13.5h9l1-13.5"/>',
  copy: '<rect x="9" y="9" width="11" height="11" rx="1.5"/><path d="M15 9V4H4v11h5"/>',
  flask: '<path d="M9.5 3.5h5M10.5 3.5v6L5 20h14l-5.5-10.5v-6M7.5 15h9"/>',
  external: '<path d="M14 4h6v6M20 4l-9 9M18 14v6H4V6h6"/>',
  send: '<path d="M4 12 20 4l-4 16-4-7z"/><path d="m12 13 8-9"/>',
  // Two devices joined by one straight line: a direct (Wi-Fi Direct) link.
  direct: '<circle cx="5" cy="12" r="2.5" ' + F + '/><circle cx="19" cy="12" r="2.5" ' + F + '/><path d="M7.5 12h9"/>',
  resume: '<path d="M7 5.5v13l11-6.5z"/>',
  clipboard: '<rect x="5" y="4.5" width="14" height="16" rx="1.5"/><path d="M9 4.5V3h6v1.5M9 10h6M9 14h4"/>',
  bluetooth: '<path d="m7 7.5 10 9-5 4.5V3l5 4.5-10 9"/>',
}
</script>

<template>
  <svg
    class="icon"
    :width="size"
    :height="size"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="1.5"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    v-html="glyphs[name]"
  />
</template>

<style scoped>
.icon {
  flex: none;
  display: block;
}
</style>
