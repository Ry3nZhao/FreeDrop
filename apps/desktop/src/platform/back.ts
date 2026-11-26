// Android back gesture / button.
//
// The native side sends "back" into the webview's history first and only leaves the app when
// there is nothing to go back to. So everything that should close on "back" (a sheet, a tab
// other than the first) pushes one history entry while it is open.
//
// Disabled on other platforms: nothing there navigates the history.

let enabled = false
const stack: (() => void)[] = []
/** popstate events caused by our own history.back() calls (see release below). */
let ignore = 0

export function enableBackHandling() {
  if (enabled) return
  enabled = true
  window.addEventListener('popstate', () => {
    if (ignore > 0) {
      ignore--
      return
    }
    stack.pop()?.()
  })
}

/**
 * Registers `onBack` for the next "back". Returns a function to call when the thing was closed
 * some other way (it removes the history entry again); calling it after "back" already ran is
 * harmless.
 */
export function pushBack(onBack: () => void): () => void {
  if (!enabled) return () => {}
  stack.push(onBack)
  history.pushState(null, '')
  return () => {
    const i = stack.lastIndexOf(onBack)
    if (i < 0) return
    stack.splice(i, 1)
    ignore++
    history.back()
  }
}
