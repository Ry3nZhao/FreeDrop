export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—'
  if (bytes < 1024) return `${Math.round(bytes)} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let value = bytes / 1024
  let i = 0
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024
    i++
  }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(1)} ${units[i]}`
}

/**
 * The part of a device ID people compare to make sure they reach the right device
 * (docs/SECURITY-TRANSPORT.md): its first 10 characters (50 bits), as "ABCDE-FGHIJ".
 * The ID is the hash of the key the connection is authenticated with, so a device in
 * the middle cannot show the same fingerprint.
 */
export function fingerprint(id: string): string {
  const head = id.replace(/[^a-z0-9]/gi, '').slice(0, 10).toUpperCase()
  return head.length > 5 ? `${head.slice(0, 5)}-${head.slice(5)}` : head
}

/** mm:ss */
export function formatCountdown(ms: number): string {
  const total = Math.max(0, Math.ceil(ms / 1000))
  const m = Math.floor(total / 60)
  const s = total % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

export function relativeTime(ts: number, locale: string, now = Date.now()): string {
  const diff = ts - now
  const abs = Math.abs(diff)
  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: 'auto' })
  if (abs < 45_000) return rtf.format(0, 'second')
  if (abs < 3_600_000) return rtf.format(Math.round(diff / 60_000), 'minute')
  if (abs < 86_400_000) return rtf.format(Math.round(diff / 3_600_000), 'hour')
  return rtf.format(Math.round(diff / 86_400_000), 'day')
}

/** Stable hue (0-359) from a string, used for avatar colours. */
export function hueFor(s: string): number {
  let h = 0
  for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) >>> 0
  return h % 360
}
