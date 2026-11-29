import { describe, expect, it } from 'vitest'
import { readEvents, type SseEvent, SseParser } from './sse'

const all = (chunks: string[]) => {
  const p = new SseParser()
  return chunks.flatMap((c) => p.push(c))
}

describe('SseParser', () => {
  it('reads events, comments and multi-line data', () => {
    expect(
      all([': keep-alive\n\nevent: hello\ndata: {"a":1}\n\ndata: one\ndata: two\nid: 7\n\n']),
    ).toEqual([
      { event: 'hello', data: '{"a":1}' },
      { event: 'message', data: 'one\ntwo', id: '7' },
    ])
  })

  it('takes events split anywhere, and every line ending', () => {
    const text = 'event: run\r\ndata: {"id":"r"}\r\n\r\nevent: job\rdata: x\r\r'
    const whole = all([text])
    for (let i = 1; i < text.length; i++) {
      expect(all([text.slice(0, i), text.slice(i)])).toEqual(whole)
    }
    expect(whole).toEqual([
      { event: 'run', data: '{"id":"r"}' },
      { event: 'job', data: 'x' },
    ])
  })

  it('keeps the space after the first one, and drops events without data', () => {
    expect(all(['data:  two spaces\n\nevent: empty\n\ndata\n\n'])).toEqual([
      { event: 'message', data: ' two spaces' },
      { event: 'message', data: '' },
    ])
  })
})

describe('readEvents', () => {
  it('decodes UTF-8 split across chunks', async () => {
    const bytes = new TextEncoder().encode('data: héllo ✓\n\n')
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        for (const b of bytes) c.enqueue(new Uint8Array([b]))
        c.close()
      },
    })
    const out: SseEvent[] = []
    for await (const e of readEvents(body)) out.push(e)
    expect(out).toEqual([{ event: 'message', data: 'héllo ✓' }])
  })
})
