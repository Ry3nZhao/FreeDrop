import { createApp } from 'vue'
import App from './App.vue'
import { createBackend } from './backend'
import { i18n } from './i18n'
import { initApp } from './stores/app'
import './styles/global.css'
import './styles/fluent.css'

// The only place that knows which Backend implementation is in use.
const backend = createBackend()
const store = initApp(backend)

createApp(App).use(i18n).mount('#app')
void store.init()
