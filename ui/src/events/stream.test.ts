import { expect, it, vi } from 'vitest'
import type { SseEvent } from './sse'
import { backoff, follow, type Transport, Unauthorized } from './stream'

/** A transport whose connections are scripted: events, then an error or end. */
function scripted(connections: (SseEvent[] | 'unauthorized' | 'refused')[]) {
  const opened: string[] = []
  const transport: Transport = {
    async open(url) {
      opened.push(url)
      const next = connections.shift()
      if (next === undefined) return new Promise(() => {}) // stays open
      if (next === 'unauthorized') throw new Unauthorized()
      if (next === 'refused') throw new Error('refused')
      return (async function* () {
        yield* next
      })()
    },
  }
  return { transport, opened }
}

const hello = { event: 'hello', data: '{"server_time":"2026-11-29T00:00:00Z"}' }

it('refetches after every connect and resync, and passes hints on', async () => {
  const { transport, opened } = scripted([
    [hello, { event: 'run', data: '{"id":"r1","version":2}' }],
    'refused',
    [
      hello,
      { event: 'resync', data: '{}' },
      { event: 'job', data: '{"id":"j"}' },
      { event: 'project', data: '{"name":"site"}' },
      { event: 'unknown', data: '{}' },
    ],
  ])
  const onSync = vi.fn()
  const onHint = vi.fn()
  const waits: number[] = []
  const stop = follow({
    url: '/events',
    transport,
    onSync,
    onHint,
    onUnauthorized: () => {},
    sleep: async (ms) => {
      waits.push(ms)
    },
  })
  await vi.waitFor(() => expect(opened.length).toBe(4))
  stop()
  expect(onSync.mock.calls).toEqual([['2026-11-29T00:00:00Z'], ['2026-11-29T00:00:00Z'], []])
  expect(onHint.mock.calls).toEqual([
    ['run', { id: 'r1', version: 2 }],
    ['job', { id: 'j' }],
    ['project', { name: 'site' }],
  ])
  // One wait after each connection that ended.
  expect(waits.length).toBe(3)
})

it('stops at 401 and says so', async () => {
  const { transport, opened } = scripted(['unauthorized'])
  const onUnauthorized = vi.fn()
  follow({ url: '/e', transport, onSync: () => {}, onHint: () => {}, onUnauthorized })
  await vi.waitFor(() => expect(onUnauthorized).toHaveBeenCalledOnce())
  expect(opened.length).toBe(1)
})

it('backs off from half a second to 30 s, with jitter', () => {
  expect(backoff(0, () => 1)).toBe(500)
  expect(backoff(0, () => 0)).toBe(250)
  expect(backoff(3, () => 1)).toBe(4000)
  expect(backoff(50, () => 1)).toBe(30_000)
})
