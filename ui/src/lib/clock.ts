// The server's time, as the event stream's `hello` gave it: "running for
// 3m 12s" counts from the server's clock, not the browser's, which may be
// off (docs/design/ui.md, section 5).
import { useEffect, useState } from 'react'

let offset = 0

/** Remembers the server's time, from `hello`. */
export function setServerTime(iso: string | undefined, at = Date.now()) {
  if (!iso) return
  const t = Date.parse(iso)
  if (!Number.isNaN(t)) offset = t - at
}

/** Now on the server's clock, in milliseconds. */
export function serverNow(): number {
  return Date.now() + offset
}

/** The server's time now, again every `ms` while `on`. */
export function useNow(on: boolean, ms = 1000): number {
  const [now, set] = useState(serverNow)
  useEffect(() => {
    if (!on) return
    set(serverNow())
    const t = setInterval(() => set(serverNow()), ms)
    return () => clearInterval(t)
  }, [on, ms])
  return now
}
