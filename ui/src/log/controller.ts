// Ties a log's rows (store.ts) to its body (body.ts): opening at the right
// row, folding, selecting rows, and keeping what's on screen in place as
// rows load, wrap or fold (docs/design/logs.md, section 8). React only
// draws the toolbar around it (LogView.tsx), from `snapshot()`.
import type { Schemas } from '~/api/client'
import { type BodyHooks, LINE_H, LogBody, type Stamps } from './body'
import { Display, type Group, groupsOf, lastOf, segments } from './display'
import { get, type LogSource, LogStore } from './store'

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
  selected: readonly [number, number] | null
}

const prefs = {
  wrap: () => localStorage.getItem('kiln.log.wrap') !== 'off',
  stamps: (): Stamps => {
    const v = localStorage.getItem('kiln.log.stamps')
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

  constructor(host: HTMLElement) {
    const hooks: BodyHooks = {
      toggle: (id) => this.toggle(id),
      line: (n, shift) => this.select(n, shift),
      scrolled: (atEnd) => {
        if (this.following !== atEnd && this.store && !this.store.complete) {
          this.following = atEnd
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
    this.resize.disconnect()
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
      selected: this.selected,
    }
  }

  protected emit() {
    this.snap = this.makeSnap()
    for (const f of this.listeners) f()
  }

  /** Opens `src`, landing where `opening` says. */
  async open(src: LogSource, opening: Opening, t0: number) {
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
        target = o.first_error ?? this.endOfStep(opening.failedStep)
      }
      this.initialFolds(target)
      this.loading = false
      this.relayout(false)
      if (target !== null) {
        store.ensure(target - 200, target + 200)
        this.goTo(target)
      } else {
        this.following = !store.complete
        this.body.scrollToLine(0, 'end')
      }
    } catch (e) {
      if (this.store !== store) return
      this.loading = false
      this.error = e
    }
    this.emit()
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
    if (target !== null)
      for (const g of groupsOf(store.groups, target, store.total)) this.folded.delete(g.id)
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
    if (store.error && !this.error) this.emit()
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
    localStorage.setItem('kiln.log.wrap', wrap ? 'on' : 'off')
    this.body.set({ wrap })
    this.refit()
    this.emit()
  }

  setStamps(stamps: Stamps) {
    this.stamps = stamps
    localStorage.setItem('kiln.log.stamps', stamps)
    this.body.set({ stamps, t0: this.t0 })
    this.refit()
    this.emit()
  }

  follow() {
    this.following = true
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
