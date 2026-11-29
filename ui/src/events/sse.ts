// A Server-Sent Events parser, read from a `fetch` body. Browsers'
// EventSource can't be stopped from retrying on its own, and Kiln wants
// the reconnect in its own hands (refetch first), so the UI parses SSE
// itself (docs/design/ui.md, section 4). It follows the HTML spec's
// event-stream rules: fields per line, events end at a blank line,
// comments start with ":".

export interface SseEvent {
  event: string
  data: string
  id?: string
}

/** Splits a stream of text chunks into events. Lines may end in \n, \r\n or \r. */
export class SseParser {
  private buffer = ''
  private event = ''
  private data: string[] = []
  private id: string | undefined
  /** A \r ended the last chunk: a \n starting the next one belongs to it. */
  private pendingCr = false

  push(chunk: string): SseEvent[] {
    const out: SseEvent[] = []
    let text = chunk
    if (this.pendingCr && text.startsWith('\n')) text = text.slice(1)
    this.pendingCr = false
    this.buffer += text
    for (;;) {
      const m = /\r\n|\r|\n/.exec(this.buffer)
      if (!m) break
      // A \r at the very end may be the first half of \r\n.
      if (m[0] === '\r' && m.index === this.buffer.length - 1) {
        this.pendingCr = true
      }
      const line = this.buffer.slice(0, m.index)
      this.buffer = this.buffer.slice(m.index + m[0].length)
      const e = this.line(line)
      if (e) out.push(e)
    }
    return out
  }

  private line(line: string): SseEvent | undefined {
    if (line === '') {
      if (this.data.length === 0) {
        this.event = ''
        return undefined
      }
      const e: SseEvent = { event: this.event || 'message', data: this.data.join('\n') }
      if (this.id !== undefined) e.id = this.id
      this.event = ''
      this.data = []
      return e
    }
    if (line.startsWith(':')) return undefined
    const colon = line.indexOf(':')
    const field = colon < 0 ? line : line.slice(0, colon)
    let value = colon < 0 ? '' : line.slice(colon + 1)
    if (value.startsWith(' ')) value = value.slice(1)
    if (field === 'event') this.event = value
    else if (field === 'data') this.data.push(value)
    else if (field === 'id' && !value.includes('\0')) this.id = value
    return undefined
  }
}

/** Events from a response body, until it ends. */
export async function* readEvents(body: ReadableStream<Uint8Array>): AsyncGenerator<SseEvent> {
  const parser = new SseParser()
  const decoder = new TextDecoder()
  const reader = body.getReader()
  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) {
        yield* parser.push(decoder.decode())
        return
      }
      yield* parser.push(decoder.decode(value, { stream: true }))
    }
  } finally {
    // Stops the request when the reader is abandoned (the stream is closed).
    await reader.cancel().catch(() => {})
  }
}
