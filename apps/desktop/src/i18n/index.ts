import { createI18n } from 'vue-i18n'
import type { LanguageSetting } from '../backend'
import zhCN from './zh-CN'
import en from './en'

export type Locale = 'zh-CN' | 'en'

export function resolveLocale(setting: LanguageSetting): Locale {
  if (setting === 'zh-CN' || setting === 'en') return setting
  const nav = (navigator.language || 'en').toLowerCase()
  return nav.startsWith('zh') ? 'zh-CN' : 'en'
}

export const i18n = createI18n({
  legacy: false,
  locale: resolveLocale('auto'),
  fallbackLocale: 'en',
  messages: { 'zh-CN': zhCN, en },
})

export function applyLanguage(setting: LanguageSetting) {
  const locale = resolveLocale(setting)
  i18n.global.locale.value = locale
  document.documentElement.lang = locale
}
