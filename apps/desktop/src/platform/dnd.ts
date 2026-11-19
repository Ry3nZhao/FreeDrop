import { isTauriRuntime } from '../backend'

export interface FileDropHandlers {
  /** `overId` is the data-device-id under the pointer, or null. `active` is false when the drag ended or left. */
  onHover(active: boolean, overId: string | null): void
  onDrop(deviceId: string, paths: string[]): void
}

const DEVICE_ATTR = '[data-device-id]'

function deviceAt(x: number, y: number): string | null {
  const el = document.elementFromPoint(x, y)
  const host = el?.closest<HTMLElement>(DEVICE_ATTR)
  return host?.dataset.deviceId ?? null
}

/**
 * Wires OS file drag & drop to device avatars (elements carrying data-device-id).
 * Inside a Tauri window the webview swallows HTML5 file drops and reports native paths
 * instead, so that path is used there; in a plain browser the HTML5 events are used
 * (only names are available, which is enough for the mock).
 */
export function installFileDrop(h: FileDropHandlers): () => void {
  return isTauriRuntime ? installTauri(h) : installHtml5(h)
}

function installTauri(h: FileDropHandlers): () => void {
  let unlisten: (() => void) | null = null
  let disposed = false
  import('@tauri-apps/api/webview').then(({ getCurrentWebview }) =>
    getCurrentWebview()
      .onDragDropEvent((event) => {
        const p = event.payload
        const toCss = (pos: { x: number; y: number }) => deviceAt(pos.x / devicePixelRatio, pos.y / devicePixelRatio)
        if (p.type === 'enter' || p.type === 'over') h.onHover(true, toCss(p.position))
        else if (p.type === 'leave') h.onHover(false, null)
        else if (p.type === 'drop') {
          const id = toCss(p.position)
          h.onHover(false, null)
          if (id && p.paths.length) h.onDrop(id, p.paths)
        }
      })
      .then((fn) => {
        if (disposed) fn()
        else unlisten = fn
      }),
  )
  return () => {
    disposed = true
    unlisten?.()
  }
}

function hasFiles(e: DragEvent): boolean {
  return Array.from(e.dataTransfer?.types ?? []).includes('Files')
}

function installHtml5(h: FileDropHandlers): () => void {
  const over = (e: DragEvent) => {
    if (!hasFiles(e)) return
    e.preventDefault() // also stops the browser from navigating to the dropped file
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy'
    h.onHover(true, deviceAt(e.clientX, e.clientY))
  }
  const leave = (e: DragEvent) => {
    if (e.relatedTarget === null) h.onHover(false, null)
  }
  const drop = (e: DragEvent) => {
    if (!hasFiles(e)) return
    e.preventDefault()
    const id = deviceAt(e.clientX, e.clientY)
    const paths: string[] = []
    // getAsEntry must be called synchronously inside the event handler.
    for (const item of Array.from(e.dataTransfer?.items ?? [])) {
      if (item.kind !== 'file') continue
      const entry = item.webkitGetAsEntry?.()
      const file = item.getAsFile()
      if (entry?.isDirectory) paths.push(`${entry.name}/`)
      else if (file) paths.push(file.name)
    }
    h.onHover(false, null)
    if (id && paths.length) h.onDrop(id, paths)
  }
  window.addEventListener('dragenter', over)
  window.addEventListener('dragover', over)
  window.addEventListener('dragleave', leave)
  window.addEventListener('drop', drop)
  return () => {
    window.removeEventListener('dragenter', over)
    window.removeEventListener('dragover', over)
    window.removeEventListener('dragleave', leave)
    window.removeEventListener('drop', drop)
  }
}
