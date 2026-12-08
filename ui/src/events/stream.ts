// Following the event stream (GET /orgs/{org}/events, rest-api.md section
// 6): reconnects with backoff, and after every (re)connect and every
// `resync` asks for a refetch, since nothing is replayed. Hints go to
// `onHint`; the caller drops stale ones (versions.ts). The transport is an
// interface, so WebTransport can stand in later (ui.md, section 4).

import { readEvents, type SseEvent } from './sse'

export class Unauthorized extends Error {
  constructor() {
    super('signed out')
  }
}

/** Opens a stream of events; throws `Unauthorized` on 401. */
export interface Transport {
  open(url: string, signal: AbortSignal): Promise<AsyncIterable<SseEvent>>
}

export const fetchTransport: Transport = {
  async open(url, signal) {
    const r = await fetch(url, {
      credentials: 'same-origin',
      headers: { accept: 'text/event-stream' },
      cache: 'no-store',
      signal,
    })
    if (r.status === 401) throw new Unauthorized()
    if (!r.ok || !r.body) throw new Error(`events: ${r.status}`)
    return readEvents(r.body)
  },
}

export interface StreamOptions {
  url: string
  transport?: Transport
  /** Connected (or told to resync): fetch what's shown again. `serverTime` from `hello`. */
  onSync: (serverTime?: string) => void
  /** A `run`, `job` or `project` hint. */
  onHint: (kind: 'run' | 'job' | 'project', data: unknown) => void
  onUnauthorized: () => void
  /** Whether the stream is following, for an indicator. */
  onStatus?: (live: boolean) => void
  /** Waits between attempts; tests replace it. */
  sleep?: (ms: number, signal: AbortSignal) => Promise<void>
}

const sleep = (ms: number, signal: AbortSignal) =>
  new Promise<void>((resolve) => {
    // The listener goes once the wait ends: one signal lasts every reconnect.
    const done = () => {
      clearTimeout(t)
      signal.removeEventListener('abort', done)
      resolve()
    }
    const t = setTimeout(done, ms)
    signal.addEventListener('abort', done, { once: true })
  })

/** Backoff after `failures` attempts in a row: 0.5 s doubling to 30 s, with jitter. */
export function backoff(failures: number, random = Math.random): number {
  const base = Math.min(30_000, 500 * 2 ** Math.min(failures, 10))
  return Math.round(base * (0.5 + random() / 2))
}

/** Follows the stream until the returned function is called. */
export function follow(o: StreamOptions): () => void {
  const abort = new AbortController()
  const transport = o.transport ?? fetchTransport
  const wait = o.sleep ?? sleep
  void (async () => {
    let failures = 0
    while (!abort.signal.aborted) {
      try {
        const events = await transport.open(o.url, abort.signal)
        for await (const e of events) {
          if (abort.signal.aborted) return
          switch (e.event) {
            case 'hello': {
              failures = 0
              o.onStatus?.(true)
              let serverTime: string | undefined
              try {
                serverTime = (JSON.parse(e.data) as { server_time?: string }).server_time
              } catch {}
              o.onSync(serverTime)
              break
            }
            case 'resync':
              o.onSync()
              break
            case 'run':
            case 'job':
            case 'project':
              try {
                o.onHint(e.event, JSON.parse(e.data))
              } catch {}
              break
          }
        }
      } catch (err) {
        if (abort.signal.aborted) return
        if (err instanceof Unauthorized) {
          o.onStatus?.(false)
          o.onUnauthorized()
          return
        }
      }
      if (abort.signal.aborted) return
      o.onStatus?.(false)
      await wait(backoff(failures++), abort.signal)
    }
  })()
  return () => abort.abort()
}
