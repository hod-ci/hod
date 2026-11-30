/** "0s", "41s", "1m 34s", "2h 05m": two units at most. */
export function duration(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms)) return ''
  const s = Math.max(0, Math.floor(ms / 1000))
  if (s < 60) return `${s}s`
  const m = Math.floor(s / 60)
  if (m < 60) return `${m}m ${String(s % 60).padStart(2, '0')}s`
  const h = Math.floor(m / 60)
  return `${h}h ${String(m % 60).padStart(2, '0')}m`
}

/** How long from `start` to `end`, or to `now` while it hasn't ended. */
export function between(
  start: string | null | undefined,
  end: string | null | undefined,
  now: number,
): number | null {
  if (!start) return null
  const a = Date.parse(start)
  const b = end ? Date.parse(end) : now
  if (Number.isNaN(a) || Number.isNaN(b)) return null
  return Math.max(0, b - a)
}
