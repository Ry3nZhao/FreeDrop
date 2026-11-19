import type { Backend } from './backend'
import { MockBackend } from './mock'
import { TauriBackend } from './tauri'

export type { Backend } from './backend'
export * from './types'

/**
 * The one place that picks the implementation.
 *   - default: TauriBackend inside a Tauri window, MockBackend in a plain browser (pnpm dev)
 *   - force with VITE_FREEDROP_BACKEND in .env ("mock" | "tauri") or ?backend=mock|tauri in the URL
 * TauriBackend only works inside a Tauri window, so "tauri" outside one falls back to the mock.
 */
export const isTauriRuntime = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

function chooseKind(): 'mock' | 'tauri' {
  const forced = new URLSearchParams(window.location.search).get('backend') ?? import.meta.env.VITE_FREEDROP_BACKEND
  if (forced === 'mock') return 'mock'
  return isTauriRuntime ? 'tauri' : 'mock'
}

export function createBackend(): Backend {
  return chooseKind() === 'tauri' ? new TauriBackend() : new MockBackend()
}
