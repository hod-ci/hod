// The log body: plain DOM, not React per row (docs/design/logs.md,
// section 8). A pool of row elements is reused as the log scrolls; text
// is set with textContent and never parsed as HTML; links are http and
// https only. Heights are exact: the font is monospace and every row
// knows its width in columns.
import type { Display, Entry, Group } from './display'
import { brighten, cssColor } from './palette'
import { LogStore, type Row, type Style } from './store'

export const LINE_H = 20
const OVERSCAN = 20

export type Stamps = 'off' | 'time' | 'elapsed'

export interface BodyHooks {
  /** A step's header or a group's first row was clicked: fold or unfold it. */
  toggle: (group: number) => void
  /** A line number was clicked; `shift` extends the selection. */
  line: (n: number, shift: boolean) => void
  /** The view scrolled: whether it's at the end now. */
  scrolled: (atEnd: boolean) => void
  /** The rows on screen, after each render. */
  viewed: (first: number, last: number) => void
}

export interface BodyState {
  store: LogStore | null
  display: Display | null
  folded: ReadonlySet<number>
  /** Groups by their first row, for `::group::` headers. */
  heads: ReadonlyMap<number, Group>
  wrap: boolean
  stamps: Stamps
  /** Unix ms the elapsed times count from. */
  t0: number
  selected: readonly [number, number] | null
  /** Search hits: ranges in characters of `plain`, by row. */
  hits: ReadonlyMap<number, readonly (readonly [number, number])[]>
  /** The current hit's row. */
  current: number | null
}

const URL_RE = /\bhttps?:\/\/[^\s<>"'`]+[^\s<>"'`.,;:!?)\]}]/g

export class LogBody {
  readonly scroller: HTMLDivElement
  private spacer: HTMLDivElement
  private pool: HTMLDivElement[] = []
  private hooks: BodyHooks
  private frame = 0
  private charW = 7.5
  s: BodyState = {
    store: null,
    display: null,
    folded: new Set(),
    heads: new Map(),
    wrap: true,
    stamps: 'off',
    t0: 0,
    selected: null,
    hits: new Map(),
    current: null,
  }

  constructor(host: HTMLElement, hooks: BodyHooks) {
    this.hooks = hooks
    this.scroller = document.createElement('div')
    this.scroller.className = 'log-scroll'
    this.scroller.tabIndex = 0
    this.scroller.setAttribute('role', 'log')
    this.scroller.setAttribute('aria-label', 'Log')
    this.spacer = document.createElement('div')
    this.spacer.className = 'log-spacer'
    this.scroller.append(this.spacer)
    host.append(this.scroller)
    this.scroller.addEventListener('scroll', this.onScroll, { passive: true })
    this.scroller.addEventListener('click', this.onClick)
    this.measure()
  }

  destroy() {
    cancelAnimationFrame(this.frame)
    this.scroller.removeEventListener('scroll', this.onScroll)
    this.scroller.removeEventListener('click', this.onClick)
    this.scroller.remove()
  }

  /** Measures the monospace width; returns how many columns fit. */
  measure(): number {
    const probe = document.createElement('span')
    probe.className = 'log-text'
    probe.style.position = 'absolute'
    probe.style.visibility = 'hidden'
    probe.style.whiteSpace = 'pre'
    probe.textContent = 'M'.repeat(100)
    this.scroller.append(probe)
    const w = probe.getBoundingClientRect().width / 100
    probe.remove()
    if (w > 0) this.charW = w
    return this.fit()
  }

  /** Columns that fit beside the gutter. */
  fit(): number {
    const text = this.scroller.clientWidth - this.gutter() - 24
    return Math.max(20, Math.floor(text / this.charW))
  }

  private gutter(): number {
    const digits = String(Math.max(999, this.s.store?.total ?? 0)).length
    const stamps = this.s.stamps === 'off' ? 0 : this.s.stamps === 'time' ? 10 : 9
    return (digits + 2 + stamps) * this.charW + 20
  }

  set(next: Partial<BodyState>) {
    // Another log: lines drawn for the last one (same row numbers, same
    // group IDs) are drawn again.
    if (next.store !== undefined && next.store !== this.s.store) {
      for (const el of this.pool) delete el.dataset.k
    }
    Object.assign(this.s, next)
    this.schedule()
  }

  schedule() {
    if (this.frame) return
    this.frame = requestAnimationFrame(() => {
      this.frame = 0
      this.render()
    })
  }

  /** The first entry on screen and how far into it the view starts, in lines. */
  anchor(): { entry: Entry; offset: number } | null {
    const d = this.s.display
    if (!d) return null
    const y = this.scroller.scrollTop / LINE_H
    const entry = d.at(y)
    return entry ? { entry, offset: y - entry.top } : null
  }

  atEnd(): boolean {
    const el = this.scroller
    return el.scrollHeight - el.scrollTop - el.clientHeight < LINE_H
  }

  scrollToLine(line: number, where: 'top' | 'third' | 'end' = 'third') {
    const el = this.scroller
    this.sizeSpacer()
    if (where === 'end') el.scrollTop = el.scrollHeight
    else if (where === 'top') el.scrollTop = line * LINE_H
    else el.scrollTop = Math.max(0, line * LINE_H - el.clientHeight / 3)
    this.render()
  }

  private onScroll = () => {
    this.schedule()
    this.hooks.scrolled(this.atEnd())
  }

  private onClick = (e: MouseEvent) => {
    const t = e.target as HTMLElement
    const toggle = t.closest<HTMLElement>('[data-toggle]')
    if (toggle) {
      e.preventDefault()
      this.hooks.toggle(Number(toggle.dataset.toggle))
      return
    }
    const num = t.closest<HTMLElement>('.log-num')
    if (num?.dataset.n) {
      e.preventDefault()
      this.hooks.line(Number(num.dataset.n), e.shiftKey)
    }
  }

  private sizeSpacer() {
    const d = this.s.display
    this.spacer.style.height = `${(d?.height ?? 0) * LINE_H}px`
    const wide = this.s.wrap ? 0 : this.gutter() + (this.s.store?.widest ?? 0) * this.charW + 32
    this.spacer.style.width = wide ? `${wide}px` : '100%'
  }

  render() {
    const { display: d, store } = this.s
    this.sizeSpacer()
    this.scroller.classList.toggle('log-nowrap', !this.s.wrap)
    this.scroller.style.setProperty('--log-gutter', `${this.gutter()}px`)
    // Exactly the columns heights were computed for, so wrapping matches.
    this.scroller.style.setProperty('--log-text-w', `${this.fit() * this.charW}px`)
    if (!d || !store) {
      for (const el of this.pool) el.hidden = true
      return
    }
    const top = this.scroller.scrollTop / LINE_H
    const bottom = top + this.scroller.clientHeight / LINE_H
    let e = d.at(Math.max(0, top - OVERSCAN))
    let i = 0
    let lo = Number.POSITIVE_INFINITY
    let hi = 0
    // Only the blocks of rows shown, and their neighbours: folded rows
    // between them aren't fetched.
    const blocks = new Set<number>()
    while (e && e.top < bottom + OVERSCAN) {
      let el = this.pool[i]
      if (!el) {
        el = makeLine()
        this.pool.push(el)
        this.scroller.append(el)
      }
      el.hidden = false
      el.style.transform = `translateY(${e.top * LINE_H}px)`
      el.style.height = `${e.h * LINE_H}px`
      this.fill(el, e, store)
      if (e.kind === 'row') {
        lo = Math.min(lo, e.n)
        hi = Math.max(hi, e.n)
        const b = LogStore.blockOf(e.n)
        if (!blocks.has(b)) {
          blocks.add(b)
          blocks.add(b - 1)
          blocks.add(b + 1)
        }
      }
      i++
      e = d.next(e)
    }
    for (; i < this.pool.length; i++) (this.pool[i] as HTMLDivElement).hidden = true
    if (hi > 0) {
      store.ensureBlocks(blocks)
      const first = d.at(top)
      const last = d.at(bottom - 1)
      this.hooks.viewed(first?.kind === 'row' ? first.n : lo, last?.kind === 'row' ? last.n : hi)
    }
  }

  private fill(el: HTMLDivElement, e: Entry, store: LogStore) {
    const [num, stamp, text] = el.children as unknown as [
      HTMLAnchorElement,
      HTMLSpanElement,
      HTMLSpanElement,
    ]
    const s = this.s
    if (e.kind === 'head') {
      const key = `h${e.group.id}:${s.folded.has(e.group.id)}`
      el.className = 'log-line log-head'
      if (el.dataset.k === key) return
      el.dataset.k = key
      num.textContent = ''
      delete num.dataset.n
      num.removeAttribute('href')
      stamp.textContent = ''
      text.replaceChildren(caret(e.group.id, s.folded.has(e.group.id)), title(e.group))
      return
    }
    const row = e.kind === 'row' ? store.row(e.n) : store.live[e.i]
    const n = e.kind === 'row' ? e.n : 0
    const sel = s.selected && n >= s.selected[0] && n <= s.selected[1]
    const hits = n ? s.hits.get(n) : undefined
    el.className = [
      'log-line',
      e.kind === 'live' && 'log-live',
      row?.kiln && 'log-kiln',
      row?.mark && `log-${row.mark.level}`,
      sel && 'log-sel',
      n && n === s.current && 'log-current',
    ]
      .filter(Boolean)
      .join(' ')
    const key = `${e.kind}${n || (e.kind === 'live' ? e.i : 0)}:${row ? row.plain.length : -1}:${row?.ts}:${s.stamps}:${hits ? hits.map((h) => h.join('-')).join(',') : ''}:${n === s.current}:${s.heads.get(n) ? s.folded.has(s.heads.get(n)?.id ?? 0) : ''}:${e.kind === 'live' ? row?.plain : ''}`
    if (el.dataset.k === key) return
    el.dataset.k = key
    if (n) {
      num.textContent = String(n)
      num.dataset.n = String(n)
      num.href = `#L${n}`
    } else {
      num.textContent = ''
      delete num.dataset.n
      num.removeAttribute('href')
    }
    stamp.textContent = row && s.stamps !== 'off' ? stampOf(row.ts, s.stamps, s.t0) : ''
    if (!row) {
      text.replaceChildren()
      return
    }
    const head = s.heads.get(n)
    const parts: Node[] = []
    if (head) parts.push(caret(head.id, s.folded.has(head.id)))
    if (row.mark) parts.push(markIcon(row.mark.level))
    for (const node of spans(row, store.styles, hits, head ? (head.title ?? '') : null))
      parts.push(node)
    if (row.mark) parts.push(markNote(row.mark))
    if (row.cut) parts.push(note(' … cut: the raw log has the rest', 'log-note'))
    if (row.rewritten)
      parts.push(
        note(
          ` ↻${row.rewritten}`,
          'log-note',
          'Redrawn this many times; the raw log has every version',
        ),
      )
    if (row.kiln) parts.unshift(note('kiln', 'log-kiln-tag'))
    text.replaceChildren(...parts)
  }
}

function makeLine(): HTMLDivElement {
  const el = document.createElement('div')
  el.className = 'log-line'
  const num = document.createElement('a')
  num.className = 'log-num'
  const stamp = document.createElement('span')
  stamp.className = 'log-ts'
  const text = document.createElement('span')
  text.className = 'log-text'
  el.append(num, stamp, text)
  return el
}

function caret(id: number, folded: boolean): HTMLElement {
  const b = document.createElement('span')
  b.className = 'log-caret'
  b.dataset.toggle = String(id)
  b.setAttribute('role', 'button')
  b.setAttribute('aria-expanded', String(!folded))
  b.setAttribute('aria-label', folded ? 'Unfold' : 'Fold')
  b.textContent = folded ? '▸' : '▾'
  return b
}

function title(g: Group): HTMLElement {
  const t = document.createElement('span')
  t.className = 'log-head-title'
  t.dataset.toggle = String(g.id)
  t.textContent = g.kind === 'setup' ? 'Setup' : g.title || `Step ${(g.step ?? 0) + 1}`
  return t
}

function note(text: string, cls: string, tip?: string): HTMLElement {
  const s = document.createElement('span')
  s.className = cls
  s.textContent = text
  if (tip) s.title = tip
  return s
}

function markIcon(level: string): HTMLElement {
  const s = document.createElement('span')
  s.className = `log-mark log-mark-${level}`
  s.setAttribute('role', 'img')
  s.setAttribute('aria-label', level)
  s.textContent = level === 'error' ? '✕' : level === 'warning' ? '!' : 'i'
  return s
}

function markNote(m: NonNullable<Row['mark']>): HTMLElement {
  const where = m.file ? `${m.file}${m.line ? `:${m.line}` : ''}${m.col ? `:${m.col}` : ''}` : ''
  const bits = [m.title, where].filter(Boolean).join(' · ')
  return note(bits ? `  ${bits}` : '', 'log-note')
}

export function stampOf(ts: number, mode: Stamps, t0: number): string {
  if (mode === 'time') {
    const d = new Date(ts)
    const p = (x: number) => String(x).padStart(2, '0')
    return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`
  }
  const s = Math.max(0, Math.floor((ts - t0) / 1000))
  return `+${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`
}

/** A row's spans as nodes, with search hits marked and URLs linked. */
function spans(
  row: Row,
  styles: ReadonlyMap<number, Style>,
  hits: readonly (readonly [number, number])[] | undefined,
  header: string | null,
): Node[] {
  // A `::group::` row shows its name.
  const list =
    header !== null ? [{ text: header || row.plain }] : (row.spans ?? [{ text: row.plain }])
  const out: Node[] = []
  let at = 0
  for (const sp of list) {
    const st = sp.style !== undefined ? styles.get(sp.style) : undefined
    const chars = [...sp.text]
    const end = at + chars.length
    const link = st?.link && /^https?:\/\//i.test(st.link) ? st.link : null
    for (const piece of split(chars, at, hits)) {
      const nodes = link ? [anchor(link, piece.text)] : linkify(piece.text)
      for (const node of nodes) {
        const el = node instanceof HTMLElement ? node : wrapText(node as Text)
        if (st) applyStyle(el, st)
        if (piece.hit) el.classList.add('log-hit')
        out.push(el)
      }
    }
    at = end
  }
  return out
}

function wrapText(t: Text): HTMLElement {
  const s = document.createElement('span')
  s.append(t)
  return s
}

/** Cuts characters [at, at+len) at hit boundaries. */
function split(
  chars: string[],
  at: number,
  hits: readonly (readonly [number, number])[] | undefined,
) {
  if (!hits?.length) return [{ text: chars.join(''), hit: false }]
  const out: { text: string; hit: boolean }[] = []
  let i = 0
  const end = at + chars.length
  for (const [a, b] of hits) {
    const s = Math.max(a, at)
    const e = Math.min(b, end)
    if (e <= s) continue
    if (s - at > i) out.push({ text: chars.slice(i, s - at).join(''), hit: false })
    out.push({ text: chars.slice(s - at, e - at).join(''), hit: true })
    i = e - at
  }
  if (i < chars.length) out.push({ text: chars.slice(i).join(''), hit: false })
  return out
}

function anchor(href: string, text: string): HTMLAnchorElement {
  const a = document.createElement('a')
  a.href = href
  a.target = '_blank'
  a.rel = 'noopener noreferrer'
  a.title = href
  a.className = 'log-link'
  a.textContent = text
  return a
}

function linkify(text: string): Node[] {
  const out: Node[] = []
  let last = 0
  for (const m of text.matchAll(URL_RE)) {
    const i = m.index ?? 0
    if (i > last) out.push(document.createTextNode(text.slice(last, i)))
    out.push(anchor(m[0], m[0]))
    last = i + m[0].length
  }
  if (last < text.length || out.length === 0) out.push(document.createTextNode(text.slice(last)))
  return out
}

function applyStyle(el: HTMLElement, st: Style) {
  let fg = cssColor(brighten(st.fg, st.bold))
  let bg = cssColor(st.bg)
  if (st.inverse) {
    ;[fg, bg] = [bg ?? 'var(--log-bg)', fg ?? 'var(--color-primary)']
  }
  if (fg) el.style.color = fg
  if (bg) el.style.backgroundColor = bg
  if (st.bold) el.style.fontWeight = '600'
  if (st.dim) el.style.opacity = '0.65'
  if (st.italic) el.style.fontStyle = 'italic'
  const deco = [st.underline && 'underline', st.strike && 'line-through'].filter(Boolean).join(' ')
  if (deco) el.style.textDecoration = deco
}
