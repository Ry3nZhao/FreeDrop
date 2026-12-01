// Windows 11 (Fluent) theme switch. Only used when the backend reports the 'windows' platform;
// everything it changes is scoped under `html.fluent` (see styles/fluent.css), so the Linux and
// Android looks are untouched.
import type { AccentPalette, Backend } from '../backend'

const SHADES: (keyof AccentPalette)[] = ['light3', 'light2', 'light1', 'base', 'dark1', 'dark2', 'dark3']

async function apply(backend: Backend) {
  const theme = await backend.getSystemTheme().catch(() => null)
  const root = document.documentElement
  // Mica: the window's backdrop shows through, so the page background stays transparent.
  root.classList.toggle('mica', !!theme?.mica)
  for (const shade of SHADES) {
    const value = theme?.accent?.[shade]
    if (value) root.style.setProperty(`--sys-accent-${shade}`, value)
    else root.style.removeProperty(`--sys-accent-${shade}`)
  }
}

export async function enableFluent(backend: Backend) {
  document.documentElement.classList.add('fluent')
  await apply(backend)
  // The accent colour can change in Settings while we run; light/dark follows by itself
  // (prefers-color-scheme). Re-reading when the window comes back to the front is enough.
  window.addEventListener('focus', () => void apply(backend))
}
