import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// Fixed port so src-tauri/tauri.conf.json can point at it.
export default defineConfig({
  plugins: [vue()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: '127.0.0.1',
    watch: { ignored: ['**/src-tauri/**'] },
  },
  envPrefix: ['VITE_'],
  build: { target: 'es2022', chunkSizeWarningLimit: 800 },
})
