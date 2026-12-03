<script setup lang="ts">
import { computed } from 'vue'

export type IconName =
  | 'windows' | 'linux' | 'android' | 'macos' | 'unknown'
  | 'radar' | 'history' | 'devices' | 'settings'
  | 'off' | 'person' | 'everyone'
  | 'arrow-up' | 'arrow-down' | 'check' | 'x' | 'alert' | 'clock'
  | 'file' | 'folder' | 'image' | 'text' | 'plus' | 'trash' | 'copy' | 'flask' | 'external' | 'send'

const props = withDefaults(defineProps<{ name: IconName; size?: number }>(), { size: 20 })

// All glyphs are drawn on a 24x24 grid. Stroke icons share one style; the three platform marks are filled.
const filled: IconName[] = ['windows']
const paths: Record<IconName, string> = {
  windows: 'M3 5.2 10.4 4.2v7H3zM11.6 4 21 2.8v8.4h-9.4zM3 12.8h7.4v7L3 18.8zM11.6 12.8H21v8.4L11.6 20z',
  linux:
    'M12 3c-2.1 0-3.4 1.9-3.4 4.4 0 1.3-.4 2.1-1.2 3.3C6.4 12.1 5.6 13.9 5.6 16c0 2.4 1.4 3.4 3 3.7.7 1 1.9 1.6 3.4 1.6s2.7-.6 3.4-1.6c1.6-.3 3-1.3 3-3.7 0-2.100-.8-3.900-1.800-5.300-.8-1.200-1.200-2-1.200-3.300C15.400 4.900 14.100 3 12 3zM10 8.200h.01M14 8.200h.01M10.500 10.600 12 11.800l1.500-1.200M8.600 19.800l-1.700 1M15.400 19.800l1.700 1',
  android:
    'M5.500 11.500a6.500 6.500 0 0 1 13 0zM8.200 5.200 6.800 3M15.800 5.200 17.200 3M9.500 8.500h.01M14.500 8.500h.01M5.500 13h13v5.200a1.800 1.800 0 0 1-1.800 1.800H7.300a1.800 1.800 0 0 1-1.800-1.800zM3 13v4M21 13v4',
  // A laptop: the platform mark for macOS (deliberately not Apple's logo).
  macos: 'M5 5.500A1.500 1.500 0 0 1 6.500 4h11A1.500 1.500 0 0 1 19 5.500V15H5zM2.500 17.500h19a1.500 1.500 0 0 1-1.500 1.500H4a1.500 1.500 0 0 1-1.500-1.500zM10.500 17.500h3',
  unknown:
    'M4 6.500A1.500 1.500 0 0 1 5.500 5h10A1.500 1.500 0 0 1 17 6.500V14H4zM2.500 17.500h16M14.500 9.500h5a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1h-5a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1z',
  radar: 'M12 12m-1.500 0a1.500 1.500 0 1 0 3 0a1.500 1.500 0 1 0-3 0M12 12m-5 0a5 5 0 1 0 10 0a5 5 0 1 0-10 0M12 12m-9 0a9 9 0 1 0 18 0a9 9 0 1 0-18 0',
  history: 'M3.500 12a8.500 8.500 0 1 0 2.600-6.100L3.500 8.500M3.500 3.800v4.700h4.700M12 7.500V12l3 2',
  devices: 'M4 6.500A1.500 1.500 0 0 1 5.500 5h10A1.500 1.500 0 0 1 17 6.500V14H4zM2.500 17.500h16M14.500 9.500h5a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1h-5a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1z',
  settings:
    'M12 15.500a3.500 3.500 0 1 0 0-7 3.500 3.500 0 0 0 0 7zM19.400 13.500l1.300 1-1.500 2.600-1.600-.5a7 7 0 0 1-1.700 1l-.3 1.700h-3l-.3-1.700a7 7 0 0 1-1.700-1l-1.600.5-1.500-2.600 1.300-1a7 7 0 0 1 0-2l-1.300-1 1.500-2.600 1.600.5a7 7 0 0 1 1.700-1l.3-1.700h3l.3 1.700a7 7 0 0 1 1.700 1l1.600-.5 1.500 2.600-1.300 1a7 7 0 0 1 0 2z',
  off: 'M12 12m-8.500 0a8.500 8.500 0 1 0 17 0a8.500 8.500 0 1 0-17 0M6 6l12 12',
  person: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4.500 20.500c0-3.600 3.400-6 7.500-6s7.500 2.400 7.500 6',
  everyone:
    'M9 11a3.200 3.200 0 1 0 0-6.400A3.200 3.200 0 0 0 9 11zM2.800 19.500c0-3 2.800-5 6.200-5s6.200 2 6.200 5M16.500 5.200a3.200 3.200 0 0 1 0 5.800M18 14.700c2 .6 3.200 2.200 3.200 4.800',
  'arrow-up': 'M12 19V5M5.500 11.500 12 5l6.500 6.500',
  'arrow-down': 'M12 5v14M5.500 12.500 12 19l6.500-6.500',
  check: 'M4.500 12.500 9.800 17.800 19.500 7',
  x: 'M6 6l12 12M18 6 6 18',
  alert: 'M12 7v6.500M12 17.200v.01',
  clock: 'M12 12m-8.500 0a8.500 8.500 0 1 0 17 0a8.500 8.500 0 1 0-17 0M12 7.500V12l3 2',
  file: 'M6.500 3h7l4.500 4.500V19a2 2 0 0 1-2 2H6.500a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM13.500 3v4.500H18',
  folder: 'M3 7a2 2 0 0 1 2-2h4l2 2.200h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z',
  image: 'M5 4h14a1.500 1.500 0 0 1 1.500 1.500v13A1.500 1.500 0 0 1 19 20H5a1.500 1.500 0 0 1-1.500-1.500v-13A1.500 1.500 0 0 1 5 4zM8.500 10a1.500 1.500 0 1 0 0-3 1.500 1.500 0 0 0 0 3zM3.500 17l5-4.500 4 3.500 3-2.500 5 4.500',
  text: 'M5 6h14M5 11h14M5 16h9',
  plus: 'M12 5v14M5 12h14',
  trash: 'M4.500 7h15M9.500 7V4.500h5V7M6.500 7l.8 12a1.500 1.500 0 0 0 1.500 1.400h6.400a1.500 1.500 0 0 0 1.500-1.400L17.500 7M10 11v6M14 11v6',
  copy: 'M9 9h10v10H9zM5 15V5h10',
  flask: 'M9.500 3.500h5M10.500 3.500v6L5 19a1.500 1.500 0 0 0 1.300 2.200h11.400A1.500 1.500 0 0 0 19 19l-5.500-9.500v-6M7.500 15h9',
  external: 'M14 4h6v6M20 4l-9 9M18 14v4.500a1.500 1.500 0 0 1-1.500 1.500h-11A1.500 1.500 0 0 1 4 18.500v-11A1.500 1.500 0 0 1 5.500 6H10',
  send: 'M20.500 3.500 10 14M20.500 3.500 14 20.500l-4-6.500-6.500-4z',
}

const isFilled = computed(() => filled.includes(props.name))
</script>

<template>
  <svg
    class="icon"
    :width="size"
    :height="size"
    viewBox="0 0 24 24"
    :fill="isFilled ? 'currentColor' : 'none'"
    :stroke="isFilled ? 'none' : 'currentColor'"
    stroke-width="1.8"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
  >
    <path :d="paths[name]" />
  </svg>
</template>

<style scoped>
.icon {
  flex: none;
  display: block;
}
</style>
