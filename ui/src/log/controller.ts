// Ties a log's rows (store.ts) to its body (body.ts): opening at the right
// row, folding, selecting rows, and keeping what's on screen in place as
// rows load, wrap or fold (docs/design/logs.md, section 8). React only
// draws the toolbar around it (LogView.tsx), from `snapshot()`.
import { ApiError, type Schemas } from '~/api/client'
import { readEvents } from '~/events/sse'
import { backoff } from '~/events/stream'
import { type BodyHooks, LINE_H, LogBody, type Stamps } from './body'
import { Display, type Group, groupsOf, lastOf, segments } from './display'
import { Minimap } from './minimap'
import { get, type LogSource, LogStore } from './store'

/**
 * `rows` and `live` events of `…/rows/stream` (kiln-api's LogRowsEvent and
 * LogLive, which the OpenAPI document doesn't list).
 */
interface RowsEvent {
  rows: Schemas['LogRow'][]
  styles?: Record<string, Schemas['LogStyle']>
}

export interface Opening {
  /** `#L12` or `#L12-L20` from the URL. */
  lines: readonly [number, number] | null
  /** The job failed: open at its first error, or the end of its failed step. */
  failedStep: number | null
  failed: boolean
}

export interface Snapshot {
  version: number
  total: number
  complete: boolean
  loading: boolean
  error: unknown
  wrap: boolean
  stamps: Stamps
  following: boolean
  /** Rows that arrived while the view wasn't following the end. */
  unseen: number
  selected: readonly [number, number] | null
  /** The attempt ended while the page was open. */
  ended: Schemas['LogEnd'] | null
  /** Rows marked as errors in the whole log. */
  errors: number
  find: FindState
}

export interface FindState {
  q: string
  hits: number
  /** More hits than were fetched. */
  more: boolean
  /** The current hit, from 0; -1 for none. */
  index: number
  busy: boolean
  error: string | null
}

const noFind: FindState = { q: '', hits: 0, more: false, index: -1, busy: false, error: null }
/** Hits fetched per search; past it, "1,000+". */
const MAX_HITS = 1000

/** localStorage, which may be blocked: then preferences aren't kept. */
const stored = {
  get: (k: string): string | null => {
    try {
      return localStorage.getItem(k)
    } catch {
      return null
    }
  },
  set: (k: string, v: string) => {
    try {
      localStorage.setItem(k, v)
    } catch {}
  },
}

const prefs = {
  wrap: () => stored.get('kiln.log.wrap') !== 'off',
  stamps: (): Stamps => {
    const v = stored.get('kiln.log.stamps')
    return v === 'time' || v === 'elapsed' ? v : 'off'
  },
}

export class LogController {
  readonly body: LogBody
  store: LogStore | null = null
  private folded = new Set<number>()
  private listeners = new Set<() => void>()
  private snap: Snapshot
  private resize: ResizeObserver
  private wrap = prefs.wrap()
  private stamps = prefs.stamps()
  private following = false
  private selected: readonly [number, number] | null = null
  private loading = false
  private error: unknown = null
  private t0 = 0
  private unseen = 0
  /** Rows (final and live) there were when the view last followed the end. */
  private seen = 0
  private ended: Schemas['LogEnd'] | null = null
  private stream: AbortController | null = null
  private frame = 0
  private groupsTimer: ReturnType<typeof setTimeout> | undefined
  private minimap: Minimap | null = null
  private overview: Schemas['LogOverview'] | null = null
  private overviewAt = 0
  private view: [number, number] | null = null
  private find: FindState = noFind
  private hitRows: number[] = []
  private findToken = 0
  /** Called when the attempt ends while streaming. */
  onEnd: ((end: Schemas['LogEnd']) => void) | null = null

  constructor(host: HTMLElement) {
    const hooks: BodyHooks = {
      toggle: (id) => this.toggle(id),
      line: (n, shift) => this.select(n, shift),
      viewed: (first, last) => {
        this.view = [first, last]
        this.minimap?.set({ view: this.view })
      },
      scrolled: (atEnd) => {
        if (this.following !== atEnd && this.store && !this.store.complete) {
          this.following = atEnd
          if (atEnd) this.markSeen()
          this.emit()
        }
      },
    }
    this.body = new LogBody(host, hooks)
    this.body.set({ wrap: this.wrap, stamps: this.stamps })
    this.snap = this.makeSnap()
    this.resize = new ResizeObserver(() => this.refit())
    this.resize.observe(this.body.scroller)
  }

  destroy() {
    this.stream?.abort()
    cancelAnimationFrame(this.frame)
    clearTimeout(this.groupsTimer)
    this.resize.disconnect()
    this.minimap?.destroy()
    this.body.destroy()
    this.listeners.clear()
  }

  subscribe = (f: () => void) => {
    this.listeners.add(f)
    return () => this.listeners.delete(f)
  }

  snapshot = () => this.snap

  private makeSnap(): Snapshot {
    return {
      version: (this.snap?.version ?? 0) + 1,
      total: this.store?.total ?? 0,
      complete: this.store?.complete ?? false,
      loading: this.loading,
      error: this.error ?? this.store?.error ?? null,
      wrap: this.wrap,
      stamps: this.stamps,
      following: this.following,
      unseen: this.unseen,
      selected: this.selected,
      ended: this.ended,
      errors: this.overview?.buckets.reduce((a, b) => a + b.errors, 0) ?? 0,
      find: this.find,
    }
  }

  protected emit() {
    this.snap = this.makeSnap()
    for (const f of this.listeners) f()
  }

  /** Opens `src`, landing where `opening` says. */
  async open(src: LogSource, opening: Opening, t0: number) {
    this.stream?.abort()
    this.stream = null
    this.unseen = 0
    this.seen = 0
    this.ended = null
    this.overview = null
    this.find = noFind
    this.hitRows = []
    this.findToken++
    this.minimap?.set({ overview: null, total: 0, hits: [], view: null })
    const store = new LogStore(src, () => this.relayout())
    this.store = store
    this.t0 = t0
    this.folded = new Set()
    this.selected = opening.lines
    this.loading = true
    this.error = null
    this.body.set({
      store,
      display: null,
      selected: this.selected,
      t0,
      hits: new Map(),
      current: null,
    })
    this.emit()
    try {
      // About a screen and a half: opening at the end needs nothing more.
      await store.open(Math.ceil((this.body.scroller.clientHeight / LINE_H) * 1.5) + 20)
      if (this.store !== store) return
      let target: number | null = opening.lines?.[0] ?? null
      if (target === null && opening.failed) {
        const o = await get<Schemas['LogOverview']>(src, '/rows/overview', { buckets: 1 })
        // Another log was opened while this one waited.
        if (this.store !== store) return
        target = o.first_error ?? this.endOfStep(opening.failedStep)
        // The first error is where reading starts: selected, so `e` goes
        // on from it. The URL keeps no #L for it.
        if (o.first_error != null) this.selected = [o.first_error, o.first_error]
      }
      this.initialFolds(target)
      this.body.set({ selected: this.selected })
      this.loading = false
      this.relayout(false)
      if (target !== null) {
        store.ensure(target - 200, target + 200)
        this.goTo(target)
      } else {
        this.following = !store.complete
        this.body.scrollToLine(0, 'end')
      }
      this.markSeen()
      if (!store.complete) this.follow$(store)
      void this.loadOverview(store)
    } catch (e) {
      if (this.store !== store) return
      this.loading = false
      this.error = e
    }
    this.emit()
  }

  /**
   * Streams rows as they become final, and the live area, until the
   * attempt ends; reconnects from the last row held.
   */
  private follow$(store: LogStore) {
    const abort = new AbortController()
    this.stream = abort
    void (async () => {
      let failures = 0
      while (!abort.signal.aborted && !store.complete) {
        try {
          const q = new URLSearchParams({ after: String(store.total) })
          if (store.src.attempt) q.set('attempt', String(store.src.attempt))
          const r = await fetch(`${store.src.base}/rows/stream?${q}`, {
            credentials: 'same-origin',
            headers: { accept: 'text/event-stream' },
            cache: 'no-store',
            signal: abort.signal,
          })
          // A refusal that won't change by asking again (no such log, no
          // access, signed out) stops the stream and says so; the page's
          // own requests take a signed-out browser to sign in.
          if (r.status >= 400 && r.status < 500 && r.status !== 408 && r.status !== 429) {
            let problem: Schemas['Problem'] | undefined
            try {
              problem = (await r.json()) as Schemas['Problem']
            } catch {}
            if (this.store !== store) return
            this.error = new ApiError(r.status, problem)
            this.emit()
            return
          }
          if (!r.ok || !r.body) throw new Error(`rows stream: ${r.status}`)
          for await (const e of readEvents(r.body)) {
            if (abort.signal.aborted || this.store !== store) return
            failures = 0
            this.onStreamEvent(store, e.event, e.data)
            if (store.complete) return
          }
        } catch {
          if (abort.signal.aborted) return
        }
        await new Promise((ok) => setTimeout(ok, backoff(failures++)))
      }
    })()
  }

  private onStreamEvent(store: LogStore, kind: string, data: string) {
    let body: unknown
    try {
      body = JSON.parse(data)
    } catch {
      return
    }
    if (kind === 'rows') {
      const ev = body as RowsEvent
      store.addStyles(ev.styles)
      const last = ev.rows.at(-1)?.n ?? 0
      store.grow(last)
      store.put(ev.rows)
      if (Date.now() - this.overviewAt > 5000) void this.loadOverview(store)
      // A row in a group the page hasn't seen: the groups changed.
      const known = new Set(store.groups.map((g) => g.id))
      if (ev.rows.some((r) => r.group != null && !known.has(r.group))) this.refreshGroups(store)
    } else if (kind === 'live') {
      const ev = body as RowsEvent
      store.addStyles(ev.styles)
      store.setLive(ev.rows)
    } else if (kind === 'end') {
      store.complete = true
      store.setLive([])
      this.ended = body as Schemas['LogEnd']
      this.following = false
      this.refreshGroups(store, 0)
      void this.loadOverview(store)
      this.onEnd?.(this.ended)
    } else {
      return
    }
    // Lines printed while scrolled up: final rows and the live area's. A
    // live row turning final counts once.
    if (kind !== 'end') {
      if (this.following) this.markSeen()
      else this.unseen = Math.max(this.unseen, store.total + store.live.length - this.seen)
    }
    // Many events in one frame: one layout.
    if (!this.frame) {
      this.frame = requestAnimationFrame(() => {
        this.frame = 0
        this.relayout()
        this.emit()
      })
    }
  }

  private refreshGroups(store: LogStore, wait = 300) {
    clearTimeout(this.groupsTimer)
    this.groupsTimer = setTimeout(() => {
      get<Schemas['LogGroups']>(store.src, '/groups')
        .then((g) => {
          if (this.store !== store) return
          const known = new Set(store.groups.map((x) => x.id))
          store.groups = g.groups
          // New `::group::`s start folded, as on opening.
          for (const x of g.groups)
            if (!known.has(x.id) && x.kind === 'group') this.folded.add(x.id)
          this.relayout()
        })
        .catch(() => {})
    }, wait)
  }

  /** The minimap, drawn in `host`. */
  attachMinimap(host: HTMLElement) {
    this.minimap = new Minimap(host, (n) => this.scrollToRow(n))
  }

  private async loadOverview(store: LogStore): Promise<Schemas['LogOverview'] | null> {
    this.overviewAt = Date.now()
    try {
      const o = await get<Schemas['LogOverview']>(store.src, '/rows/overview', {
        buckets: this.minimap?.buckets() ?? 200,
      })
      if (this.store !== store) return null
      this.overview = o
      this.minimap?.set({ overview: o, total: Math.max(o.total, store.total) })
      this.emit()
      return o
    } catch {
      return null
    }
  }

  /** The row the user is at: the selection, else the top of the view. */
  private cursor(): number {
    if (this.selected) return this.selected[0]
    return this.view?.[0] ?? 0
  }

  /** Goes to the next (`1`) or previous (`-1`) row marked as an error. */
  async nextError(dir: 1 | -1) {
    const store = this.store
    if (!store) return
    // Pressed before the overview arrived: fetch it now.
    const o = this.overview ?? (await this.loadOverview(store))
    if (!o || this.store !== store) return
    const from = this.cursor()
    const buckets =
      dir > 0
        ? o.buckets.filter((b) => b.errors > 0 && b.last > from)
        : o.buckets.filter((b) => b.errors > 0 && b.first < from).reverse()
    for (const b of buckets) {
      const r = await get<Schemas['LogRows']>(store.src, '/rows', { from: b.first, to: b.last })
      if (this.store !== store) return
      store.addStyles(r.styles)
      store.put(r.rows)
      const marks = r.rows.filter(
        (x) => x.mark?.level === 'error' && (dir > 0 ? x.n > from : x.n < from),
      )
      const pick = dir > 0 ? marks[0] : marks.at(-1)
      if (pick) {
        this.select(pick.n, false)
        this.goTo(pick.n)
        return
      }
    }
  }

  /** Searches the whole log on the server; `q` empty clears. */
  async search(q: string, regex: boolean, matchCase: boolean) {
    const store = this.store
    const token = ++this.findToken
    if (!store || !q) {
      this.find = { ...noFind, q }
      this.hitRows = []
      this.body.set({ hits: new Map(), current: null })
      this.minimap?.set({ hits: [] })
      this.emit()
      return
    }
    this.find = { ...this.find, q, busy: true, error: null }
    this.emit()
    try {
      const r = await get<Schemas['LogSearch']>(store.src, '/rows/search', {
        q,
        regex: String(regex),
        case: String(matchCase),
        limit: MAX_HITS,
      })
      if (token !== this.findToken || this.store !== store) return
      const hits = new Map<number, [number, number][]>()
      for (const h of r.hits) hits.set(h.n, h.ranges as [number, number][])
      this.hitRows = r.hits.map((h) => h.n)
      const at = this.cursor()
      const first = this.hitRows.findIndex((n) => n >= at)
      const index = this.hitRows.length ? Math.max(0, first) : -1
      this.find = {
        q,
        hits: this.hitRows.length,
        more: r.next != null,
        index,
        busy: false,
        error: null,
      }
      this.body.set({ hits })
      this.minimap?.set({ hits: this.hitRows })
      this.showHit()
    } catch (e) {
      if (token !== this.findToken) return
      const detail = (e as { problem?: { detail?: string } }).problem?.detail
      this.find = { ...noFind, q, error: detail ?? 'The search failed' }
      this.hitRows = []
      this.body.set({ hits: new Map(), current: null })
      this.minimap?.set({ hits: [] })
    }
    this.emit()
  }

  /** The next (`1`) or previous (`-1`) hit. */
  nextHit(dir: 1 | -1) {
    const n = this.hitRows.length
    if (!n) return
    this.find = { ...this.find, index: (this.find.index + dir + n) % n }
    this.showHit()
    this.emit()
  }

  private showHit() {
    const n = this.hitRows[this.find.index]
    this.body.set({ current: n ?? null })
    if (n !== undefined) this.goTo(n)
  }

  private endOfStep(step: number | null): number | null {
    if (step === null || !this.store) return null
    const g = this.store.groups.find((x) => x.kind === 'step' && x.step === step)
    return g ? lastOf(g, this.store.total) : null
  }

  /** The setup and `::group::`s start folded, but never around `target`. */
  private initialFolds(target: number | null) {
    const store = this.store
    if (!store) return
    for (const g of store.groups) {
      if (g.kind === 'setup' || g.kind === 'group' || g.collapsed) this.folded.add(g.id)
    }
    // Opening at the end: the groups the last row is in stay open.
    const at = target ?? store.total
    for (const g of groupsOf(store.groups, at, store.total)) this.folded.delete(g.id)
  }

  /** Rebuilds what's shown, keeping the row at the top of the view in place. */
  relayout(keep = true) {
    const store = this.store
    if (!store) return
    const anchor = keep ? this.body.anchor() : null
    const heads = new Map<number, Group>()
    for (const g of store.groups) if (g.kind === 'group') heads.set(g.first, g)
    const display = new Display(
      segments(store.groups, this.folded, store.total, store.live.length),
      store.heights,
      store.liveLines(),
    )
    const atEnd = this.following || (keep && this.body.atEnd() && !store.complete)
    this.body.set({ display, folded: new Set(this.folded), heads })
    this.minimap?.set({ total: store.total })
    if (atEnd) {
      this.body.scrollToLine(0, 'end')
    } else if (anchor) {
      const e = anchor.entry
      const top =
        e.kind === 'row'
          ? display.topOf(e.n)
          : e.kind === 'head'
            ? display.topOfHead(e.group.id)
            : null
      if (top !== null) this.body.scroller.scrollTop = (top + anchor.offset) * LINE_H
    }
    // A block that failed, or read again since: the error panel follows.
    if (!this.error && this.snap.error !== (store.error ?? null)) this.emit()
  }

  private refit() {
    const fit = this.body.measure()
    if (this.store?.setFit(fit, this.wrap)) this.relayout()
    else this.body.schedule()
  }

  toggle(id: number) {
    if (this.folded.has(id)) this.folded.delete(id)
    else this.folded.add(id)
    this.relayout()
  }

  /** Shows row `n`: unfolds its groups and scrolls it a third down. */
  goTo(n: number) {
    const store = this.store
    if (!store) return
    let unfolded = false
    for (const g of groupsOf(store.groups, n, store.total)) {
      if (this.folded.delete(g.id)) unfolded = true
      // A `::group::`'s first row is its header: it shows while folded.
    }
    if (unfolded) this.relayout(false)
    const top = this.body.s.display?.topOf(n)
    if (top != null) this.body.scrollToLine(top, 'third')
    this.following = false
    this.emit()
  }

  /**
   * Scrolls so row `n` is at the top, as a scrollbar would: folds stay as
   * they are, and a folded row's place is estimated from its share of the
   * log.
   */
  scrollToRow(n: number) {
    const d = this.body.s.display
    const total = this.store?.total ?? 0
    if (!d || !total) return
    const top = d.topOf(n) ?? (n / total) * d.height
    this.body.scrollToLine(top, 'top')
  }

  /** Scrolls to a step's header (`null`: the setup), unfolding it. */
  goToStep(step: number | null) {
    const store = this.store
    if (!store) return
    const g = store.groups.find((x) =>
      step === null ? x.kind === 'setup' : x.kind === 'step' && x.step === step,
    )
    if (!g) return
    this.folded.delete(g.id)
    this.relayout(false)
    const top = this.body.s.display?.topOfHead(g.id)
    if (top != null) this.body.scrollToLine(top, 'top')
    this.following = false
    this.emit()
  }

  select(n: number, shift: boolean) {
    const a = this.selected
    this.selected = shift && a ? [Math.min(a[0], n), Math.max(a[1], n)] : [n, n]
    const [x, y] = this.selected
    history.replaceState(history.state, '', `#L${x}${y !== x ? `-L${y}` : ''}`)
    this.body.set({ selected: this.selected })
    this.emit()
  }

  setWrap(wrap: boolean) {
    this.wrap = wrap
    stored.set('kiln.log.wrap', wrap ? 'on' : 'off')
    this.body.set({ wrap })
    this.refit()
    this.emit()
  }

  setStamps(stamps: Stamps) {
    this.stamps = stamps
    stored.set('kiln.log.stamps', stamps)
    this.body.set({ stamps, t0: this.t0 })
    this.refit()
    this.emit()
  }

  private markSeen() {
    this.unseen = 0
    this.seen = (this.store?.total ?? 0) + (this.store?.live.length ?? 0)
  }

  follow() {
    this.following = true
    this.markSeen()
    this.body.scrollToLine(0, 'end')
    this.emit()
  }

  /** The plain text of rows `from`..`to`, for copying. */
  async text(from: number, to: number): Promise<string> {
    if (!this.store) return ''
    const out: string[] = []
    for (let a = from; a <= to; a += 5000) {
      const r = await get<Schemas['LogRows']>(this.store.src, '/rows', {
        from: a,
        to: Math.min(to, a + 4999),
        fields: 'plain',
      })
      for (const row of r.rows) out.push(row.plain ?? '')
    }
    return out.join('\n')
  }

  /** The rows of the step at the top of the view, or the whole log. */
  rangeOfView(): [number, number] | null {
    const store = this.store
    const a = this.body.anchor()
    if (!store || !a) return null
    const n =
      a.entry.kind === 'row'
        ? a.entry.n
        : a.entry.kind === 'head'
          ? a.entry.group.first
          : store.total
    const step = groupsOf(store.groups, n, store.total).find((g) => g.kind !== 'group')
    return step ? [step.first, lastOf(step, store.total)] : store.total ? [1, store.total] : null
  }
}

/** `#L12` or `#L12-L20`. */
export function parseLines(hash: string): [number, number] | null {
  const m = /^#L(\d+)(?:-L(\d+))?$/.exec(hash)
  if (!m) return null
  const a = Number(m[1])
  const b = m[2] ? Number(m[2]) : a
  if (!a || !b) return null
  return [Math.min(a, b), Math.max(a, b)]
}
